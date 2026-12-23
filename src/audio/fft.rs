use std::sync::Arc;

use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

use crate::spectrum::{BAND_N, BANDS_PER_DECADE, band_freq_bounds};

/// Ring buffer holds 65536 mono samples (~1.48 s @ 44.1 kHz, ~682 ms @ 96 kHz, ~341 ms @ 192 kHz),
/// providing ample past + future lookahead headroom for exact zero-phase symmetric windows AND
/// up to +200 ms Bluetooth A/V sync offset even at 192 kHz Hi-Res.
pub const RING_SIZE: usize = 65536;

/// Standard-rate (<= 64 kHz) & Hi-Res (> 64 kHz) 3-tier symmetric Hann multi-resolution pyramid:
/// - Low  (8192 / 16384): razor-sharp 20–450 Hz bass separation (ENBW 8.08 Hz @ 44.1k, 2× zero-padded)
/// - Mid  (4096 /  8192): clean midrange detail (ENBW 16.16 Hz @ 44.1k, ±23 ms Hann FWHM)
/// - High (1024 /  2048): ultra-snappy transients above ~1.6 kHz (±5.8 ms Hann FWHM — zero pre-ring!)
///
/// All three tiers are centered on the EXACT playback frame `t_play + visual_lead` via the
/// lookahead ring buffer (0 ms audio-visual phase lag) and unified via Parseval fractional-bin
/// band integration so both pure sine waves (0 dBFS -> 0.0 dB) and broadband noise/music have
/// ZERO amplitude step across crossover boundaries.
struct FftTier {
    win_size: usize,
    fft_size: usize,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    peak_scale: f64,
    int_scale: f64,
}

impl FftTier {
    fn new(planner: &mut FftPlanner<f32>, win_size: usize, fft_size: usize) -> Self {
        let fft = planner.plan_fft_forward(fft_size);
        // Periodic symmetric Hann window: exact sum(w) = N/2, sum(w^2) = 3N/8, optimal -31.5 dB sidelobes
        let mut window = Vec::with_capacity(win_size);
        let mut sum_w = 0.0_f64;
        let mut sum_w2 = 0.0_f64;
        let n_f = win_size as f64;
        for i in 0..win_size {
            let w = 0.5 * (1.0 - (2.0 * std::f64::consts::PI * (i as f64) / n_f).cos());
            sum_w += w;
            sum_w2 += w * w;
            window.push(w as f32);
        }
        // Single-sided 0 dBFS sine (A = 1) has bin magnitude 0.5 * sum_w -> |X|^2 * peak_scale = 1.0 (0 dB)
        let peak_scale = 4.0 / (sum_w * sum_w);
        // By Parseval, single-sided integrated sum(|X[k]|^2) for A = 1 sine is 0.25 * fft_size * sum_w2
        // -> sum * int_scale = 1.0 (0 dB), and for broadband PSD S0 gives exact 2 * S0 * band_width (N-invariant!)
        let int_scale = 4.0 / ((fft_size as f64) * sum_w2);

        Self {
            win_size,
            fft_size,
            fft,
            window,
            peak_scale,
            int_scale,
        }
    }

    #[inline]
    fn enbw_hz(&self, sample_rate: u32) -> f32 {
        1.5 * (sample_rate as f32) / (self.win_size as f32)
    }

    fn compute_bin_pow(
        &self,
        ring: &[f32],
        total_written: u64,
        center: i64,
        buf: &mut [Complex<f32>],
        scratch: &mut [Complex<f32>],
        bin_pow: &mut [f64],
    ) {
        let mask = RING_SIZE - 1;
        let oldest = (total_written as i64 - RING_SIZE as i64).max(0);
        let newest_excl = total_written as i64;
        let start = center - (self.win_size as i64) / 2;

        for i in 0..self.win_size {
            let idx = start + i as i64;
            let s = if idx >= oldest && idx < newest_excl {
                ring[(idx as usize) & mask]
            } else {
                0.0
            };
            buf[i] = Complex::new(s * self.window[i], 0.0);
        }
        for c in &mut buf[self.win_size..self.fft_size] {
            *c = Complex::new(0.0, 0.0);
        }

        let sc_len = self.fft.get_inplace_scratch_len();
        self.fft
            .process_with_scratch(&mut buf[..self.fft_size], &mut scratch[..sc_len]);

        let half = self.fft_size / 2;
        for k in 0..half {
            let c = buf[k];
            bin_pow[k] = (c.re as f64) * (c.re as f64) + (c.im as f64) * (c.im as f64);
        }
    }

    /// Evaluates exact calibrated band power (`1.0` == 0 dBFS sine) over `[lo_hz, hi_hz]`
    /// using the seamless maximum of parabolic peak-bin power and exact fractional-overlap
    /// Parseval band integration.
    fn sample_band_pow(
        &self,
        bin_pow: &[f64],
        lo_hz: f32,
        hi_hz: f32,
        sample_rate: u32,
    ) -> f64 {
        let half = self.fft_size / 2;
        let max_bin = (half - 1) as f64;
        let bin_hz = (sample_rate as f64) / (self.fft_size as f64);
        let lo_f = (lo_hz as f64) / bin_hz;
        let hi_f = (hi_hz as f64) / bin_hz;
        if lo_f >= max_bin {
            return 1e-16;
        }
        let hi_clamped = hi_f.min(max_bin);

        // 1. Interpolated peak-bin power (guarantees exact 0 dB for pure sine even when band < ENBW)
        let interp_pow = |b: f64| -> f64 {
            let bc = b.clamp(1.0, max_bin - 1.0);
            let i = bc.floor() as usize;
            let frac = bc - i as f64;
            bin_pow[i] * (1.0 - frac) + bin_pow[i + 1] * frac
        };

        let mid_f = 0.5 * (lo_f + hi_clamped);
        let mut peak_raw = interp_pow(mid_f);
        if hi_clamped >= lo_f.ceil() {
            let s = (lo_f.ceil() as usize).clamp(1, half - 1);
            let e = (hi_clamped.floor() as usize).clamp(s, half - 1);
            for k in s..=e {
                if bin_pow[k] > peak_raw {
                    peak_raw = bin_pow[k];
                }
            }
        }
        // Log-domain parabolic peak refinement ONLY on true local maxima whose refined
        // frequency `k + p` actually falls inside this band `[lo_f, hi_clamped]`.
        // Prevents neighboring bands on a Hann lobe's shoulder from extrapolating a
        // tone's peak out of its true reference bar.
        if half >= 3 {
            let k_lo = (lo_f.floor() as usize).clamp(1, half - 2);
            let k_hi = (hi_clamped.ceil() as usize).clamp(k_lo, half - 2);
            for k in k_lo..=k_hi {
                let b = bin_pow[k];
                if b > 1e-24 && b >= bin_pow[k - 1] && b >= bin_pow[k + 1] {
                    let la = (bin_pow[k - 1] + 1e-30).ln();
                    let lb = (b + 1e-30).ln();
                    let lc = (bin_pow[k + 1] + 1e-30).ln();
                    let den = la - 2.0 * lb + lc;
                    if den < -1e-12 {
                        let p = (0.5 * (la - lc) / den).clamp(-0.5, 0.5);
                        let peak_f = k as f64 + p;
                        if peak_f >= lo_f && peak_f <= hi_clamped {
                            let est = (lb - 0.25 * (la - lc) * p).exp();
                            if est > peak_raw {
                                peak_raw = est;
                            }
                        }
                    }
                }
            }
        }
        let peak_p = peak_raw * self.peak_scale;

        // 2. Exact fractional-bin Parseval band integral (100% window-length invariant for broadband & sines)
        let k_start = ((lo_f - 0.5).floor().max(1.0) as usize).min(half - 1);
        let k_end = ((hi_clamped + 0.5).ceil().min(max_bin) as usize).max(k_start);
        let mut acc = 0.0_f64;
        for k in k_start..=k_end {
            let kf = k as f64;
            let ov = (hi_clamped.min(kf + 0.5) - lo_f.max(kf - 0.5)).max(0.0);
            if ov > 0.0 {
                acc += ov * bin_pow[k];
            }
        }
        let int_p = acc * self.int_scale;

        int_p.max(peak_p).max(1e-16)
    }
}

#[inline]
fn pow_to_db(p: f64) -> f32 {
    (10.0 * (p + 1e-24).log10()) as f32
}

#[inline]
fn smooth_crossfade(f: f32, f0: f32, f1: f32) -> f64 {
    if f <= f0 {
        0.0
    } else if f >= f1 {
        1.0
    } else {
        let u = ((f - f0) / (f1 - f0)) as f64;
        0.5 * (1.0 - (std::f64::consts::PI * u).cos())
    }
}

/// True source digital flat-top clipping threshold (`>= 0.999` / `-0.0087 dBFS`) sustained for
/// at least 3 consecutive samples on the SAME channel. Catches real hard-clipped masters while
/// avoiding false red alarms on clean `-0.1 dBFS` brickwall-limited tracks or isolated 1-sample kisses.
const SOURCE_CLIP_THRESH: f32 = 0.999;
const SOURCE_CLIP_CONSEC: u8 = 3;

pub struct FftAnalyzer {
    // Standard-rate tiers (<= 64 kHz: 8192 / 4096 / 1024)
    tier_1024: FftTier,
    tier_2048: FftTier,
    tier_4096: FftTier,
    tier_8192: FftTier,
    tier_16384: FftTier,

    ring: Vec<f32>,
    /// Zero-phase stereo L/R ring aligned 1:1 with `ring` so the L/R level meter stays locked
    /// to the exact audio frame emerging from the DAC.
    lr_ring: Vec<[f32; 2]>,
    /// Per-frame clip state:
    /// - `0`: clean
    /// - `1`: sustained flat-top continuation
    /// - `2`: rising edge of a new flat-top run (`>= SOURCE_CLIP_CONSEC` consecutive samples
    ///        `>= SOURCE_CLIP_THRESH` on the same channel)
    clip_ring: Vec<u8>,
    ch_consec_over: [u8; 16],
    in_source_clip_run: bool,
    total_written: u64,
    last_scan_center: i64,
    last_event_scan_end: i64,
    last_clip_pos: Option<i64>,
    pending_output_clip: bool,

    // Reusable work buffers (sized for max 32768-pt hi-res FFT)
    buf: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    pow_lo: Vec<f64>,
    pow_mid: Vec<f64>,
    pow_hi: Vec<f64>,

    lo_hz: [f32; BAND_N],
    hi_hz: [f32; BAND_N],
    mid_hz: [f32; BAND_N],
    pub bands_db: [f32; BAND_N],
    pub rms: f32,
    pub rms_l: f32,
    pub rms_r: f32,
    pub clipped: bool,
    pub source_clip_events: u64,
    pub output_clip_events: u64,
}

impl FftAnalyzer {
    pub fn new() -> Self {
        let mut planner = FftPlanner::<f32>::new();
        let tier_1024 = FftTier::new(&mut planner, 1024, 2048);
        let tier_2048 = FftTier::new(&mut planner, 2048, 4096);
        let tier_4096 = FftTier::new(&mut planner, 4096, 8192);
        let tier_8192 = FftTier::new(&mut planner, 8192, 16384);
        let tier_16384 = FftTier::new(&mut planner, 16384, 32768);

        let max_scratch = [
            tier_1024.fft.get_inplace_scratch_len(),
            tier_2048.fft.get_inplace_scratch_len(),
            tier_4096.fft.get_inplace_scratch_len(),
            tier_8192.fft.get_inplace_scratch_len(),
            tier_16384.fft.get_inplace_scratch_len(),
        ]
        .into_iter()
        .max()
        .unwrap_or(32768);

        let mut lo_hz = [0.0_f32; BAND_N];
        let mut hi_hz = [0.0_f32; BAND_N];
        let mut mid_hz = [0.0_f32; BAND_N];
        for i in 0..BAND_N {
            let (lo, mid, hi) = band_freq_bounds(i);
            lo_hz[i] = lo;
            mid_hz[i] = mid;
            hi_hz[i] = hi;
        }

        Self {
            tier_1024,
            tier_2048,
            tier_4096,
            tier_8192,
            tier_16384,
            ring: vec![0.0; RING_SIZE],
            lr_ring: vec![[0.0; 2]; RING_SIZE],
            clip_ring: vec![0; RING_SIZE],
            ch_consec_over: [0; 16],
            in_source_clip_run: false,
            total_written: 0,
            last_scan_center: 0,
            last_event_scan_end: 0,
            last_clip_pos: None,
            pending_output_clip: false,
            buf: vec![Complex::new(0.0, 0.0); 32768],
            scratch: vec![Complex::new(0.0, 0.0); max_scratch],
            pow_lo: vec![0.0; 16384],
            pow_mid: vec![0.0; 8192],
            pow_hi: vec![0.0; 2048],
            lo_hz,
            hi_hz,
            mid_hz,
            bands_db: [-120.0; BAND_N],
            rms: 0.0,
            rms_l: 0.0,
            rms_r: 0.0,
            clipped: false,
            source_clip_events: 0,
            output_clip_events: 0,
        }
    }

    pub fn clear(&mut self) {
        self.ring.fill(0.0);
        self.lr_ring.fill([0.0; 2]);
        self.clip_ring.fill(0);
        self.ch_consec_over.fill(0);
        self.in_source_clip_run = false;
        self.total_written = 0;
        self.last_scan_center = 0;
        self.last_event_scan_end = 0;
        self.last_clip_pos = None;
        self.pending_output_clip = false;
        self.bands_db.fill(-120.0);
        self.rms = 0.0;
        self.rms_l = 0.0;
        self.rms_r = 0.0;
        self.clipped = false;
    }

    pub fn reset_clip_counts(&mut self) {
        self.source_clip_events = 0;
        self.output_clip_events = 0;
    }

    /// Latches the clip flag when post-gain output genuinely overflows digital full scale (`> 1.0`).
    pub fn mark_output_clip(&mut self) {
        self.pending_output_clip = true;
        self.clipped = true;
        self.output_clip_events = self.output_clip_events.saturating_add(1);
    }

    pub fn push_interleaved(&mut self, samples: &[f32], channels: usize) {
        let ch = channels.max(1);
        let n_frames = samples.len() / ch;
        let inv_ch = 1.0 / ch as f32;
        let mask = RING_SIZE - 1;

        for f in 0..n_frames {
            let base = f * ch;
            let mut sum = 0.0_f32;
            let mut frame_clipped = false;
            for c in 0..ch {
                let s = samples[base + c];
                sum += s;
                if c < self.ch_consec_over.len() {
                    if s.abs() >= SOURCE_CLIP_THRESH {
                        let cnt = self.ch_consec_over[c].saturating_add(1);
                        self.ch_consec_over[c] = cnt;
                        if cnt >= SOURCE_CLIP_CONSEC {
                            frame_clipped = true;
                        }
                    } else {
                        self.ch_consec_over[c] = 0;
                    }
                }
            }
            let clip_code = if frame_clipped {
                if !self.in_source_clip_run {
                    self.in_source_clip_run = true;
                    2u8
                } else {
                    1u8
                }
            } else {
                self.in_source_clip_run = false;
                0u8
            };
            let pos = (self.total_written as usize) & mask;
            self.ring[pos] = sum * inv_ch;
            let l = samples[base];
            let r = if ch >= 2 { samples[base + 1] } else { l };
            self.lr_ring[pos] = [l, r];
            self.clip_ring[pos] = clip_code;
            self.total_written += 1;
        }
    }

    /// Computes zero-phase multi-resolution spectrum & tight-window stereo/mono RMS centered at
    /// `center = total_written - lag_from_newest` (the exact sample currently hitting the DAC,
    /// optionally led by a few ms to cancel display pipeline latency).
    pub fn compute(&mut self, sample_rate: u32, lag_from_newest: isize, full_fft: bool) {
        if sample_rate == 0 || self.total_written == 0 {
            self.rms = 0.0;
            self.rms_l = 0.0;
            self.rms_r = 0.0;
            self.clipped = false;
            if full_fft {
                self.bands_db.fill(-120.0);
            }
            return;
        }

        let mask = RING_SIZE - 1;
        let oldest = (self.total_written as i64 - RING_SIZE as i64).max(0);
        let newest_excl = self.total_written as i64;
        let center = (self.total_written as i64 - lag_from_newest as i64).clamp(oldest, newest_excl);

        // Tight ~28 ms RMS window centered right on `center` so LEVEL meter locks to beat
        let rms_len = ((sample_rate as usize) / 36).clamp(512, 4096);
        let rms_half = (rms_len as i64) / 2;
        let rms_start = center - rms_half;
        let step = if rms_len > 1536 { 2 } else { 1 };
        let mut sq = 0.0_f64;
        let mut sq_l = 0.0_f64;
        let mut sq_r = 0.0_f64;
        let mut count = 0_usize;
        let mut i = 0_usize;
        while i < rms_len {
            let idx = rms_start + i as i64;
            if idx >= oldest && idx < newest_excl {
                let p = (idx as usize) & mask;
                let v = self.ring[p] as f64;
                let [vl, vr] = self.lr_ring[p];
                sq += v * v;
                sq_l += (vl as f64) * (vl as f64);
                sq_r += (vr as f64) * (vr as f64);
            }
            count += 1;
            i += step;
        }
        let inv_cnt = 1.0 / count.max(1) as f64;
        self.rms = (sq * inv_cnt).sqrt() as f32;
        self.rms_l = (sq_l * inv_cnt).sqrt() as f32;
        self.rms_r = (sq_r * inv_cnt).sqrt() as f32;

        // Zero-skip per-channel true flat-top clip detection across every sample played since last
        // compute hop (>= 3 consecutive samples >= 0.999 on the same channel, plus instant latch
        // for any post-gain > 1.0 output overload).
        let max_scan_back = (RING_SIZE as i64 / 4).min((sample_rate as i64).max(8192));
        let continuous =
            center >= self.last_scan_center && (center - self.last_scan_center) <= max_scan_back;
        let clip_start = if continuous {
            self.last_scan_center.min(center - rms_half).max(oldest)
        } else {
            // Playback jumped/seeked backwards or reset
            self.last_clip_pos = None;
            (center - rms_half).max(oldest)
        };
        let clip_end = (center + rms_half).min(newest_excl);

        // Non-overlapping forward event count so each flat-top run increments `source_clip_events` once
        let ev_start = if continuous && self.last_event_scan_end >= oldest {
            self.last_event_scan_end.max(clip_start)
        } else {
            clip_start
        };
        for idx in ev_start..clip_end {
            if self.clip_ring[(idx as usize) & mask] == 2 {
                self.source_clip_events = self.source_clip_events.saturating_add(1);
            }
        }
        self.last_event_scan_end = clip_end;

        if self.pending_output_clip {
            self.pending_output_clip = false;
            self.last_clip_pos = Some(center);
        } else {
            for idx in clip_start..clip_end {
                if self.clip_ring[(idx as usize) & mask] != 0 {
                    self.last_clip_pos = Some(center);
                    break;
                }
            }
        }
        self.last_scan_center = center;
        // Brief ~62 ms latch so 30/60 FPS UI snapshots never miss a transient over
        // while still turning off crisply right after the hit.
        let latch_samples = (sample_rate as i64 / 16).max(2048);
        self.clipped = self
            .last_clip_pos
            .is_some_and(|p| center >= p && (center - p) <= latch_samples);

        if !full_fft {
            return;
        }

        let hi_res = sample_rate > 64_000;
        let (t_lo, t_mid, t_hi) = if hi_res {
            (&self.tier_16384, &self.tier_8192, &self.tier_2048)
        } else {
            (&self.tier_8192, &self.tier_4096, &self.tier_1024)
        };

        t_lo.compute_bin_pow(
            &self.ring,
            self.total_written,
            center,
            &mut self.buf,
            &mut self.scratch,
            &mut self.pow_lo,
        );
        t_mid.compute_bin_pow(
            &self.ring,
            self.total_written,
            center,
            &mut self.buf,
            &mut self.scratch,
            &mut self.pow_mid,
        );
        t_hi.compute_bin_pow(
            &self.ring,
            self.total_written,
            center,
            &mut self.buf,
            &mut self.scratch,
            &mut self.pow_hi,
        );

        // Adaptive crossover frequencies: start crossfade only once band_width >= 1.10 * tier ENBW,
        // guaranteeing exact Parseval continuity across all sample rates (44.1 kHz .. 384 kHz).
        // Per-band fractional width on 50 bands/decade (IEC 61260 1/15-octave): 10^(1/50) - 1 ≈ 0.04713.
        let band_rel_w = (10.0_f64.powf(1.0 / BANDS_PER_DECADE) - 1.0) as f32;
        let x1_lo = (1.10 * t_mid.enbw_hz(sample_rate) / band_rel_w).clamp(360.0, 2000.0);
        let x1_hi = x1_lo * 1.45;
        let x2_lo = (1.10 * t_hi.enbw_hz(sample_rate) / band_rel_w).clamp(1450.0, 6000.0);
        let x2_hi = x2_lo * 1.45;

        for i in 0..BAND_N {
            let f = self.mid_hz[i];
            let lo = self.lo_hz[i];
            let hi = self.hi_hz[i];

            let p = if f <= x1_lo {
                t_lo.sample_band_pow(&self.pow_lo, lo, hi, sample_rate)
            } else if f < x1_hi {
                let w = smooth_crossfade(f, x1_lo, x1_hi);
                let p0 = t_lo.sample_band_pow(&self.pow_lo, lo, hi, sample_rate);
                let p1 = t_mid.sample_band_pow(&self.pow_mid, lo, hi, sample_rate);
                p0 * (1.0 - w) + p1 * w
            } else if f <= x2_lo {
                t_mid.sample_band_pow(&self.pow_mid, lo, hi, sample_rate)
            } else if f < x2_hi {
                let w = smooth_crossfade(f, x2_lo, x2_hi);
                let p1 = t_mid.sample_band_pow(&self.pow_mid, lo, hi, sample_rate);
                let p2 = t_hi.sample_band_pow(&self.pow_hi, lo, hi, sample_rate);
                p1 * (1.0 - w) + p2 * w
            } else {
                t_hi.sample_band_pow(&self.pow_hi, lo, hi, sample_rate)
            };

            self.bands_db[i] = pow_to_db(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labeled_reference_sines_peak_on_exact_reference_bars() {
        let sr = 48_000_u32;
        let mut fft = FftAnalyzer::new();
        for mark in crate::spectrum::freq_grid() {
            let Some(lbl) = mark.label else { continue };
            fft.clear();
            let total = 16384_usize;
            let mut sig = Vec::with_capacity(total);
            for n in 0..total {
                let phase = 2.0 * std::f32::consts::PI * mark.freq_hz * (n as f32) / (sr as f32);
                sig.push(phase.sin());
            }
            fft.push_interleaved(&sig, 1);
            fft.compute(sr, 8192, true);

            let best = fft
                .bands_db
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .unwrap();
            assert_eq!(
                best.0, mark.band_idx,
                "reference sine {lbl} ({:.0} Hz) peaked on bar {} instead of reference bar {}",
                mark.freq_hz, best.0, mark.band_idx
            );
            assert!(
                (*best.1 - 0.0).abs() < 0.75,
                "reference sine {lbl} peak = {:.2} dB (expected ~0.0 dB)",
                *best.1
            );
        }
    }

    #[test]
    fn pure_sines_calibrate_to_0db_across_all_three_tiers() {
        let sr = 44_100_u32;
        let test_freqs = [55.0_f32, 220.0, 460.0, 1000.0, 1850.0, 6000.0, 14_000.0];
        let mut fft = FftAnalyzer::new();

        for &f0 in &test_freqs {
            fft.clear();
            let total = 16384_usize;
            let mut sig = Vec::with_capacity(total);
            for n in 0..total {
                let phase = 2.0 * std::f32::consts::PI * f0 * (n as f32) / (sr as f32);
                sig.push(phase.sin());
            }
            fft.push_interleaved(&sig, 1);
            // Center at sample 8192 (exact middle of 16384 buffer -> lag = 8192)
            fft.compute(sr, 8192, true);

            let best = fft
                .bands_db
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .unwrap();
            let peak_db = *best.1;
            let band_lo = fft.lo_hz[best.0];
            let band_hi = fft.hi_hz[best.0];
            assert!(
                (peak_db - 0.0).abs() < 0.75,
                "sine {f0} Hz peak = {peak_db:.2} dB (expected ~0.0 dB)"
            );
            assert!(
                f0 >= band_lo * 0.94 && f0 <= band_hi * 1.06,
                "sine {f0} Hz landed in wrong band [{band_lo:.1}, {band_hi:.1}]"
            );
        }
    }

    #[test]
    fn broadband_white_noise_has_no_step_at_tier_crossovers() {
        let sr = 44_100_u32;
        let mut fft = FftAnalyzer::new();
        // Deterministic pseudo-white noise averaged over 32 independent frames
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut avg_pow = [0.0_f64; BAND_N];
        let trials = 32_usize;

        for _ in 0..trials {
            fft.clear();
            let mut sig = Vec::with_capacity(16384);
            for _ in 0..16384 {
                seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut z = seed;
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                z ^= z >> 31;
                let u = ((z >> 40) as f32) * (1.0 / (1u32 << 24) as f32) * 2.0 - 1.0;
                sig.push(u);
            }
            fft.push_interleaved(&sig, 1);
            fft.compute(sr, 8192, true);
            for i in 0..BAND_N {
                avg_pow[i] += 10.0_f64.powf(fft.bands_db[i] as f64 / 10.0);
            }
        }

        // White noise band energy scales linearly with band_width (f), so subtracting 10*log10(bw)
        // must be flat across LOW->MID (380..560 Hz) and MID->HIGH (1500..2200 Hz) crossovers!
        let flat_db = |f_target: f32| -> f64 {
            let idx = (0..BAND_N)
                .min_by(|&a, &b| {
                    (fft.mid_hz[a] - f_target)
                        .abs()
                        .total_cmp(&(fft.mid_hz[b] - f_target).abs())
                })
                .unwrap();
            let bw = (fft.hi_hz[idx] - fft.lo_hz[idx]) as f64;
            10.0 * (avg_pow[idx] / trials as f64).log10() - 10.0 * bw.log10()
        };

        let d_lo = flat_db(320.0);
        let d_mid1 = flat_db(680.0);
        let d_mid2 = flat_db(1300.0);
        let d_hi = flat_db(2800.0);

        assert!(
            (d_mid1 - d_lo).abs() < 1.2,
            "LOW->MID crossover step too large: lo={d_lo:.2}, mid={d_mid1:.2}"
        );
        assert!(
            (d_hi - d_mid2).abs() < 1.2,
            "MID->HIGH crossover step too large: mid={d_mid2:.2}, hi={d_hi:.2}"
        );
    }

    #[test]
    fn zero_phase_impulse_peaks_at_exact_beat_with_snappy_highs() {
        let sr = 44_100_u32;
        let mut fft = FftAnalyzer::new();
        let total = 20_000_usize;
        let beat_pos = 10_000_usize;
        let mut sig = vec![0.0_f32; total];
        sig[beat_pos] = 1.0; // Sharp drum transient at exact sample 10,000
        fft.push_interleaved(&sig, 1);

        let hi_band = (0..BAND_N)
            .min_by(|&a, &b| {
                (fft.mid_hz[a] - 6000.0)
                    .abs()
                    .total_cmp(&(fft.mid_hz[b] - 6000.0).abs())
            })
            .unwrap();

        // Evaluate at beat_pos (lag = total - beat_pos = 10_000) vs 18 ms early / 18 ms late
        let offset_18ms = (sr as f32 * 0.018) as isize;
        fft.compute(sr, (total - beat_pos) as isize, true);
        let at_beat = fft.bands_db[hi_band];

        fft.compute(sr, (total - beat_pos) as isize + offset_18ms, true);
        let early_18ms = fft.bands_db[hi_band];

        fft.compute(sr, (total - beat_pos) as isize - offset_18ms, true);
        let late_18ms = fft.bands_db[hi_band];

        assert!(
            at_beat > early_18ms + 25.0 && at_beat > late_18ms + 25.0,
            "high-freq impulse should peak sharply at exact beat: beat={at_beat:.1}, -18ms={early_18ms:.1}, +18ms={late_18ms:.1}"
        );
    }

    #[test]
    fn clip_detects_sustained_flattop_and_ignores_clean_loud_masters() {
        let sr = 96_000_u32;
        let mut fft = FftAnalyzer::new();
        let total = 48_000_usize; // 0.5 s at 96 kHz

        // 1. Clean -0.1 dBFS master (0.9885) + isolated 2-sample 0 dBFS touches must NOT clip
        let mut clean = vec![0.9885_f32; total * 2];
        clean[4_000 * 2] = 0.9999;
        clean[4_001 * 2] = 0.9999; // only 2 consecutive samples on Left
        clean[4_002 * 2 + 1] = 0.9999; // 3rd sample is on Right, not Left!
        fft.push_interleaved(&clean, 2);
        fft.compute(sr, (total - 6_000) as isize, false);
        assert!(
            !fft.clipped,
            "clean -0.1 dBFS master and 2-sample isolated kiss must not false-trigger CLIP"
        );

        // 2. True >= 3-sample flat-top clip on Left channel only (Right = 0.0 -> mono 0.50)
        fft.clear();
        let mut interleaved = vec![0.0_f32; total * 2];
        let clip_idx = 10_001_usize;
        for k in 0..3 {
            interleaved[(clip_idx + k) * 2] = 0.9995;
        }
        fft.push_interleaved(&interleaved, 2);

        // Before reaching clip_idx
        fft.compute(sr, (total - 5_000) as isize, false);
        assert!(!fft.clipped, "should not clip before flat-top transient");

        // Jump past clip_idx by 25 ms (2400 samples): zero-skip scan must catch clip_idx & latch!
        fft.compute(sr, (total - (clip_idx + 2_400)) as isize, false);
        assert!(
            fft.clipped,
            "must catch 3-sample single-channel flat-top clip even between hops"
        );

        // Still latched 45 ms later so 30/60 FPS UI cannot miss it
        fft.compute(sr, (total - (clip_idx + 4_320)) as isize, false);
        assert!(fft.clipped, "clip must stay latched across UI frame intervals");

        // Clears crisply after > 80 ms without further overs
        fft.compute(sr, (total - (clip_idx + 12_000)) as isize, false);
        assert!(!fft.clipped, "clip latch must clear crisply after clean audio");

        // 3. Post-gain > 1.0 output overload latches immediately on next compute & clears cleanly
        assert_eq!(fft.source_clip_events, 1, "single flat-top run should count exactly once");
        assert_eq!(fft.output_clip_events, 0);
        fft.mark_output_clip();
        assert_eq!(fft.output_clip_events, 1);
        fft.compute(sr, (total - (clip_idx + 14_000)) as isize, false);
        assert!(fft.clipped, "post-gain output overload must latch immediately");
        fft.compute(sr, (total - (clip_idx + 24_000)) as isize, false);
        assert!(!fft.clipped, "output overload latch must expire cleanly");
        assert_eq!(fft.source_clip_events, 1, "subsequent clean hops must not recount source clip");

        // 4. Stereo L/R RMS tracks left and right channels independently
        fft.clear();
        let mut lr = vec![0.0_f32; 8192 * 2];
        for n in 0..8192 {
            lr[n * 2] = 0.8; // Left loud
            lr[n * 2 + 1] = 0.1; // Right quiet
        }
        fft.push_interleaved(&lr, 2);
        fft.compute(48_000, 4096, false);
        assert!((fft.rms_l - 0.8).abs() < 0.02, "rms_l={}", fft.rms_l);
        assert!((fft.rms_r - 0.1).abs() < 0.02, "rms_r={}", fft.rms_r);
    }
}

//! High-precision 64-tap Kaiser-windowed polyphase Sinc resampler.
//!
//! Features:
//! - 64-tap windowed Sinc kernel (`β = 10.5`, > 100 dB stopband attenuation)
//! - 256 polyphase sub-phases with linear phase interpolation (< -120 dB phase error)
//! - Automatic anti-aliasing low-pass cutoff scaling on downsampling (e.g. 96/192 kHz → 44.1/48 kHz)
//! - Zero heap allocation in the steady-state audio processing loop

const HALF_TAPS: usize = 32;
const TAPS: usize = HALF_TAPS * 2;
const PHASES: usize = 256;
const KAISER_BETA: f64 = 10.5;

/// Zero-order modified Bessel function of the first kind $I_0(x)$ via convergent power series.
fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0_f64;
    let mut term = 1.0_f64;
    let half_x = 0.5 * x;
    let hx2 = half_x * half_x;
    for k in 1..=32 {
        let kf = k as f64;
        term *= hx2 / (kf * kf);
        sum += term;
        if term < sum * 1e-16 {
            break;
        }
    }
    sum
}

/// Normalized $\operatorname{sinc}(x) = \sin(\pi x) / (\pi x)$.
#[inline]
fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-12 {
        1.0
    } else {
        let px = std::f64::consts::PI * x;
        px.sin() / px
    }
}

pub struct SincResampler {
    src_rate: u32,
    dst_rate: u32,
    channels: usize,
    step: f64,
    /// Flattened `(PHASES + 1) * TAPS` polyphase FIR coefficient table.
    /// Phase `p` corresponds to fractional offset `p / PHASES` in `[0, 1]`.
    table: Vec<f32>,
    /// Pre-allocated interleaved input sliding buffer (zero allocations in hot path).
    buf: Vec<f32>,
    frames_avail: usize,
    /// Fractional frame cursor pointing to the sample just before the filter center (`HALF_TAPS - 1`
    /// samples of history lie to the left of `read_pos.floor()`).
    read_pos: f64,
    flushed_tail: bool,
}

impl SincResampler {
    pub fn new(src_rate: u32, dst_rate: u32, channels: usize) -> Self {
        let src_rate = src_rate.max(1);
        let dst_rate = dst_rate.max(1);
        let channels = channels.max(1);
        let step = src_rate as f64 / dst_rate as f64;

        // Anti-aliasing cutoff relative to source Nyquist:
        // - Downsampling: place transition band strictly below destination Nyquist (`0.915 * dst/src`).
        // - Upsampling: preserve full passband up to `0.955 * src_nyquist`.
        let cutoff = if dst_rate < src_rate {
            0.915 * (dst_rate as f64 / src_rate as f64)
        } else {
            0.955
        };

        let i0_beta = bessel_i0(KAISER_BETA);
        let mut table = vec![0.0_f32; (PHASES + 1) * TAPS];
        let mut row = [0.0_f64; TAPS];

        for p in 0..=PHASES {
            let frac = p as f64 / PHASES as f64;
            let mut sum = 0.0_f64;
            for t in 0..TAPS {
                // Sample tap offset `k` relative to integer anchor `idx`:
                // taps cover `idx - (HALF_TAPS - 1) ..= idx + HALF_TAPS`,
                // so distance from fractional instant `idx + frac` is:
                let rel = (t as isize - (HALF_TAPS as isize - 1)) as f64 - frac;
                let norm_pos = rel / (HALF_TAPS as f64);
                let w = if norm_pos.abs() >= 1.0 {
                    0.0
                } else {
                    let arg = KAISER_BETA * (1.0 - norm_pos * norm_pos).max(0.0).sqrt();
                    bessel_i0(arg) / i0_beta
                };
                let h = cutoff * sinc(cutoff * rel) * w;
                row[t] = h;
                sum += h;
            }
            let inv_sum = if sum.abs() > 1e-12 { 1.0 / sum } else { 1.0 };
            let off = p * TAPS;
            for t in 0..TAPS {
                table[off + t] = (row[t] * inv_sum) as f32;
            }
        }

        let mut r = Self {
            src_rate,
            dst_rate,
            channels,
            step,
            table,
            buf: Vec::with_capacity(16_384 * channels),
            frames_avail: 0,
            read_pos: 0.0,
            flushed_tail: false,
        };
        r.reset();
        r
    }

    #[inline]
    pub fn matches(&self, src_rate: u32, dst_rate: u32, channels: usize) -> bool {
        self.src_rate == src_rate && self.dst_rate == dst_rate && self.channels == channels
    }

    pub fn reset(&mut self) {
        self.buf.clear();
        // Seed `HALF_TAPS - 1` zero history frames so output frame 0 aligns cleanly with input frame 0.
        let lead = HALF_TAPS - 1;
        self.buf.resize(lead * self.channels, 0.0);
        self.frames_avail = lead;
        self.read_pos = lead as f64;
        self.flushed_tail = false;
    }

    /// Appends `frames` interleaved input samples into the sliding buffer (zero heap alloc after warm-up).
    pub fn push_input(&mut self, interleaved: &[f32], frames: usize) {
        if frames == 0 {
            return;
        }
        let samples = frames * self.channels;
        debug_assert!(samples <= interleaved.len());
        self.buf.extend_from_slice(&interleaved[..samples]);
        self.frames_avail += frames;
    }

    /// Appends `HALF_TAPS` zero frames once at source EOF so remaining audio flushes completely.
    pub fn mark_eof(&mut self) {
        if !self.flushed_tail {
            self.flushed_tail = true;
            self.buf.resize((self.frames_avail + HALF_TAPS) * self.channels, 0.0);
            self.frames_avail += HALF_TAPS;
        }
    }

    /// Number of input frames still buffered ahead of the resampler's read cursor (excluding zero padding).
    #[inline]
    pub fn buffered_src_frames(&self) -> f64 {
        let tail_pad = if self.flushed_tail { HALF_TAPS as f64 } else { 0.0 };
        (self.frames_avail as f64 - self.read_pos - tail_pad).max(0.0)
    }

    /// Produces up to `max_out_frames` resampled interleaved frames into `out`.
    /// Returns the number of frames written. Zero heap allocations.
    pub fn produce(&mut self, out: &mut [f32], max_out_frames: usize, out_channels: usize) -> usize {
        let src_ch = self.channels;
        let out_ch = out_channels.max(1);
        let mut produced = 0_usize;
        let phase_scale = PHASES as f64;

        while produced < max_out_frames {
            let idx = self.read_pos.floor() as usize;
            // Need `[idx - (HALF_TAPS - 1) ..= idx + HALF_TAPS]` in `self.buf`.
            if idx + HALF_TAPS >= self.frames_avail {
                break;
            }
            let frac = self.read_pos - idx as f64;
            let p_f = frac * phase_scale;
            let p0 = (p_f as usize).min(PHASES - 1);
            let alpha = (p_f - p0 as f64) as f32;
            let one_minus_a = 1.0 - alpha;

            let c0 = &self.table[p0 * TAPS..(p0 + 1) * TAPS];
            let c1 = &self.table[(p0 + 1) * TAPS..(p0 + 2) * TAPS];

            let start_frame = idx - (HALF_TAPS - 1);
            let out_base = produced * out_ch;

            if src_ch == 2 && out_ch == 2 {
                // Fast specialized stereo path (unrolled L/R in lockstep — single coefficient load)
                let mut acc_l = 0.0_f32;
                let mut acc_r = 0.0_f32;
                let mut s_off = start_frame * 2;
                for t in 0..TAPS {
                    let w = c0[t] * one_minus_a + c1[t] * alpha;
                    acc_l += self.buf[s_off] * w;
                    acc_r += self.buf[s_off + 1] * w;
                    s_off += 2;
                }
                out[out_base] = acc_l;
                out[out_base + 1] = acc_r;
            } else {
                for oc in 0..out_ch {
                    let sc = oc.min(src_ch - 1);
                    let mut acc = 0.0_f32;
                    let mut s_off = start_frame * src_ch + sc;
                    for t in 0..TAPS {
                        let w = c0[t] * one_minus_a + c1[t] * alpha;
                        acc += self.buf[s_off] * w;
                        s_off += src_ch;
                    }
                    out[out_base + oc] = acc;
                }
            }

            self.read_pos += self.step;
            produced += 1;
        }

        // Compact already-consumed history in-place (keeps `HALF_TAPS - 1` frames behind `read_pos`)
        let cur_idx = self.read_pos.floor() as usize;
        let drop_frames = cur_idx.saturating_sub(HALF_TAPS - 1);
        if drop_frames >= 1024 && drop_frames <= self.frames_avail {
            let keep_frames = self.frames_avail - drop_frames;
            self.buf
                .copy_within(drop_frames * src_ch..self.frames_avail * src_ch, 0);
            self.buf.truncate(keep_frames * src_ch);
            self.frames_avail = keep_frames;
            self.read_pos -= drop_frames as f64;
        }

        produced
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    fn goertzel_mag(signal: &[f32], stride: usize, offset: usize, freq: f64, sr: f64) -> f64 {
        let n = signal.len() / stride;
        let mut re = 0.0_f64;
        let mut im = 0.0_f64;
        let mut w_sum = 0.0_f64;
        for i in 0..n {
            // Hann window for clean spectral measurement
            let w = 0.5 * (1.0 - (TAU * i as f64 / n as f64).cos());
            let x = signal[i * stride + offset] as f64 * w;
            let ang = TAU * freq * i as f64 / sr;
            re += x * ang.cos();
            im -= x * ang.sin();
            w_sum += w;
        }
        2.0 * (re * re + im * im).sqrt() / w_sum.max(1e-12)
    }

    #[test]
    fn passband_flatness_44100_to_48000() {
        let src_sr = 44_100_u32;
        let dst_sr = 48_000_u32;
        let n_in = 8192_usize;
        let mut input = vec![0.0_f32; n_in * 2];
        for i in 0..n_in {
            let t = i as f64 / src_sr as f64;
            let l = (TAU * 1000.0 * t).sin() as f32;
            let r = (TAU * 10_000.0 * t).sin() as f32;
            input[i * 2] = l;
            input[i * 2 + 1] = r;
        }

        let mut rs = SincResampler::new(src_sr, dst_sr, 2);
        rs.push_input(&input, n_in);
        rs.mark_eof();

        let max_out = ((n_in as f64 * dst_sr as f64 / src_sr as f64).ceil() as usize) + 64;
        let mut out = vec![0.0_f32; max_out * 2];
        let got = rs.produce(&mut out, max_out, 2);
        let expected = (n_in as f64 * dst_sr as f64 / src_sr as f64).round() as usize;
        assert!(
            (got as isize - expected as isize).abs() <= 4,
            "unexpected frame count: got={got}, expected≈{expected}"
        );

        // Trim edges (256 frames each side) to measure steady-state amplitude
        let steady = &out[256 * 2..(got - 256) * 2];
        let mag_1k = goertzel_mag(steady, 2, 0, 1000.0, dst_sr as f64);
        let mag_10k = goertzel_mag(steady, 2, 1, 10_000.0, dst_sr as f64);
        let db_1k = 20.0 * mag_1k.log10();
        let db_10k = 20.0 * mag_10k.log10();
        assert!(
            db_1k.abs() < 0.05,
            "1 kHz passband gain error too high: {db_1k:+.4} dB"
        );
        assert!(
            db_10k.abs() < 0.05,
            "10 kHz passband gain error too high: {db_10k:+.4} dB"
        );
    }

    #[test]
    fn antialiasing_stopband_rejection_96000_to_44100() {
        let src_sr = 96_000_u32;
        let dst_sr = 44_100_u32;
        // 30 kHz ultrasonic tone at 96 kHz would alias to 44.1 - 30 = 14.1 kHz without proper LPF!
        let n_in = 16_384_usize;
        let mut input = vec![0.0_f32; n_in * 2];
        for i in 0..n_in {
            let t = i as f64 / src_sr as f64;
            let s = (TAU * 30_000.0 * t).sin() as f32;
            input[i * 2] = s;
            input[i * 2 + 1] = s;
        }

        let mut rs = SincResampler::new(src_sr, dst_sr, 2);
        rs.push_input(&input, n_in);
        rs.mark_eof();

        let max_out = ((n_in as f64 * dst_sr as f64 / src_sr as f64).ceil() as usize) + 64;
        let mut out = vec![0.0_f32; max_out * 2];
        let got = rs.produce(&mut out, max_out, 2);

        let steady = &out[256 * 2..(got - 256) * 2];
        let mut peak = 0.0_f32;
        for &s in steady {
            if s.abs() > peak {
                peak = s.abs();
            }
        }
        let atten_db = 20.0 * (peak as f64).max(1e-12).log10();
        assert!(
            atten_db < -90.0,
            "30 kHz ultrasonic tone aliased into 44.1 kHz band at {atten_db:.1} dB (need < -90 dB)"
        );
    }
}

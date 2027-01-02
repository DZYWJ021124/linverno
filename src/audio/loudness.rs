use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::storage::{atomic_write, data_dir, file_sig};

/// ReplayGain 2.0 / EBU R128 reference loudness target (-18.0 LUFS ≈ 89 dB SPL).
pub const DEFAULT_TARGET_LUFS: f64 = -18.0;

const GATE_ABSOLUTE: f64 = -70.0;
const REL_GATE_OFFSET: f64 = -10.0;
const METER_OFFSET: f64 = -0.691;

/// Origin of the active loudness normalization gain for the current track.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum NormSource {
    #[default]
    Off,
    /// Derived from embedded ReplayGain tag (`REPLAYGAIN_TRACK_GAIN`).
    Tag,
    /// Instant hit from persisted EBU R128 loudness cache.
    Cache,
    /// Freshly measured via ITU-R BS.1770-4 / EBU R128 scan.
    Scan,
    /// Background EBU R128 scan currently running.
    Scanning,
    /// Bit-perfect DSD passthrough (DoP / Native): gain cannot alter 1-bit bitstream.
    BitstreamNa,
}

impl NormSource {
    #[inline]
    pub fn has_gain(self) -> bool {
        matches!(self, Self::Tag | Self::Cache | Self::Scan)
    }

    #[inline]
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Off => "OFF",
            Self::Tag => "RG",
            Self::Cache | Self::Scan => "R128",
            Self::Scanning => "SCAN…",
            Self::BitstreamNa => "N/A",
        }
    }
}

/// Formats signed gain/attenuation cleanly (e.g. `"-6.2 dB"`, `"+2.4 dB"`, `"0.0 dB"`).
pub fn format_gain_db(db: f32) -> String {
    if db.abs() < 0.05 {
        "0.0 dB".to_string()
    } else {
        format!("{db:+.1} dB")
    }
}

#[derive(Clone, Copy, Default)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Biquad {
    fn from_coeffs(c: [f64; 5]) -> Self {
        Self {
            b0: c[0],
            b1: c[1],
            b2: c[2],
            a1: c[3],
            a2: c[4],
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    fn step(&mut self, x: f64) -> f64 {
        let x = if x.is_finite() { x } else { 0.0 };
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        if y.is_finite() {
            y
        } else {
            self.z1 = 0.0;
            self.z2 = 0.0;
            0.0
        }
    }
}

/// ITU-R BS.1770-4 Stage 1 K-weighting pre-filter (high shelf: f0 = 1681.97 Hz, G = +4.0 dB, Q = 0.7072).
pub(crate) fn k_pre_coeffs(fs: u32) -> [f64; 5] {
    const F0: f64 = 1681.974450955533;
    const G: f64 = 3.999843853973347;
    const Q: f64 = 0.7071752369554196;
    let k = (std::f64::consts::PI * F0 / (fs as f64)).tan();
    let vh = 10.0_f64.powf(G / 20.0);
    let vb = vh.powf(0.4996667741545416);
    let a0 = 1.0 + k / Q + k * k;
    [
        (vh + vb * k / Q + k * k) / a0,
        2.0 * (k * k - vh) / a0,
        (vh - vb * k / Q + k * k) / a0,
        2.0 * (k * k - 1.0) / a0,
        (1.0 - k / Q + k * k) / a0,
    ]
}

/// ITU-R BS.1770-4 Stage 2 RLB high-pass weighting (f0 = 38.135 Hz, Q = 0.5003).
pub(crate) fn k_rlb_coeffs(fs: u32) -> [f64; 5] {
    const F0: f64 = 38.13547087602444;
    const Q: f64 = 0.5003270373238773;
    let k = (std::f64::consts::PI * F0 / (fs as f64)).tan();
    let a0 = 1.0 + k / Q + k * k;
    [
        1.0,
        -2.0,
        1.0,
        2.0 * (k * k - 1.0) / a0,
        (1.0 - k / Q + k * k) / a0,
    ]
}

/// Streaming EBU R128 / ITU-R BS.1770-4 integrated loudness & 4× oversampled True Peak meter.
pub struct LoudnessMeter {
    ch: usize,
    step_samples: usize,
    sh: Vec<Biquad>,
    hp: Vec<Biquad>,
    step_sum: Vec<f64>,
    step_fill: usize,
    step_pow: Vec<f64>,
    peak_lin: f64,
    tp_hist: Vec<[f32; 8]>,
    tp_kernels: [[f32; 8]; 3],
    use_oversample_tp: bool,
    finished: bool,
}

impl LoudnessMeter {
    pub fn new(sample_rate: u32, channels: usize) -> Self {
        let sr = sample_rate.max(8_000);
        let ch = channels.max(1);
        let step_samples = (sr as usize / 10).max(1); // 100 ms step
        let pre = k_pre_coeffs(sr);
        let rlb = k_rlb_coeffs(sr);
        Self {
            ch,
            step_samples,
            sh: (0..ch).map(|_| Biquad::from_coeffs(pre)).collect(),
            hp: (0..ch).map(|_| Biquad::from_coeffs(rlb)).collect(),
            step_sum: vec![0.0; ch],
            step_fill: 0,
            step_pow: Vec::new(),
            peak_lin: 0.0,
            tp_hist: vec![[0.0_f32; 8]; ch],
            tp_kernels: *true_peak_4x_kernels(),
            // Rates >= 176.4 kHz are already >= 4× oversampled relative to 44.1 kHz
            use_oversample_tp: sr < 176_400,
            finished: false,
        }
    }

    pub fn process_interleaved(&mut self, samples: &[f32], frames: usize) {
        let ch = self.ch;
        let use_tp = self.use_oversample_tp;
        for f in 0..frames {
            let base = f * ch;
            for c in 0..ch {
                let raw = samples[base + c] as f64;
                let x = if raw.is_finite() { raw } else { 0.0 };
                let a = x.abs();
                if a > self.peak_lin {
                    self.peak_lin = a;
                }
                if use_tp {
                    let h = &mut self.tp_hist[c];
                    h.copy_within(1..8, 0);
                    h[7] = x as f32;
                    // Fast threshold-gated 4× True Peak: skips >95% of quiet samples while
                    // guaranteeing zero missed inter-sample overs (L1 kernel norm <= 1.48).
                    let gate = (self.peak_lin as f32) * 0.48;
                    if h[2].abs().max(h[3].abs()).max(h[4].abs()).max(h[5].abs()) > gate {
                        let tp = true_peak_4x_sinc(h, &self.tp_kernels) as f64;
                        if tp > self.peak_lin {
                            self.peak_lin = tp;
                        }
                    }
                }
                let y = self.hp[c].step(self.sh[c].step(x));
                self.step_sum[c] += y * y;
            }
            self.step_fill += 1;
            if self.step_fill >= self.step_samples {
                self.close_step();
            }
        }
    }

    /// ITU-R BS.1770-4 channel weight (SMPTE/WAVE order: L, R, C, LFE=0.0, Ls/Rs/Lrs/Rrs=+1.5 dB).
    #[inline]
    fn bs1770_channel_weight(total_ch: usize, ch_idx: usize) -> f64 {
        if total_ch <= 3 {
            1.0
        } else if ch_idx == 3 && total_ch >= 6 {
            0.0 // LFE excluded per ITU-R BS.1770-4
        } else if ch_idx >= 4 || (total_ch == 4 && ch_idx >= 2) {
            1.4125375446227544 // 10^(+1.5 / 10) surround weight
        } else {
            1.0
        }
    }

    fn close_step(&mut self) {
        let mut pow = 0.0_f64;
        let denom = self.step_fill.max(1) as f64;
        for c in 0..self.ch {
            let g = Self::bs1770_channel_weight(self.ch, c);
            if g > 0.0 {
                pow += g * (self.step_sum[c] / denom);
            }
            self.step_sum[c] = 0.0;
        }
        self.step_pow.push(pow);
        self.step_fill = 0;
    }

    pub fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        if self.use_oversample_tp {
            // Flush final 4 samples through the 8-tap True Peak window at EOF
            for _ in 0..4 {
                for c in 0..self.ch {
                    let h = &mut self.tp_hist[c];
                    h.copy_within(1..8, 0);
                    h[7] = 0.0;
                    let tp = true_peak_4x_sinc(h, &self.tp_kernels) as f64;
                    if tp > self.peak_lin {
                        self.peak_lin = tp;
                    }
                }
            }
        }
        if self.step_fill > 0 && self.step_pow.len() < 4 {
            self.close_step();
        }
    }

    #[inline]
    fn pow_to_loudness(pow: f64) -> f64 {
        if pow > 0.0 {
            METER_OFFSET + 10.0 * pow.log10()
        } else {
            f64::NEG_INFINITY
        }
    }

    /// Dual-gated integrated loudness in LUFS.
    pub fn integrated_lufs(&self) -> f64 {
        let n = self.step_pow.len();
        if n == 0 {
            return -120.0;
        }
        let mut wins = Vec::with_capacity(n);
        if n >= 4 {
            for i in 0..=(n - 4) {
                let p = (self.step_pow[i]
                    + self.step_pow[i + 1]
                    + self.step_pow[i + 2]
                    + self.step_pow[i + 3])
                    * 0.25;
                wins.push(p);
            }
        } else {
            let sum: f64 = self.step_pow.iter().sum();
            wins.push(sum / n as f64);
        }

        let pass: Vec<f64> = wins
            .into_iter()
            .filter(|&p| Self::pow_to_loudness(p) > GATE_ABSOLUTE)
            .collect();
        if pass.is_empty() {
            return GATE_ABSOLUTE;
        }

        let mean_pow = pass.iter().sum::<f64>() / pass.len() as f64;
        let rel_gate = Self::pow_to_loudness(mean_pow) + REL_GATE_OFFSET;
        let mut sum = 0.0_f64;
        let mut cnt = 0_usize;
        for p in pass {
            if Self::pow_to_loudness(p) > rel_gate {
                sum += p;
                cnt += 1;
            }
        }
        if cnt == 0 {
            GATE_ABSOLUTE
        } else {
            Self::pow_to_loudness(sum / cnt as f64)
        }
    }

    /// Sample peak in dBFS.
    pub fn peak_db(&self) -> f64 {
        if self.peak_lin > 0.0 {
            20.0 * self.peak_lin.log10()
        } else {
            -120.0
        }
    }
}

/// Lightweight real-time K-weighted lookahead loudness guard used ONLY while `NormSource::Scanning`
/// (before the full-track EBU R128 scan finishes) so loudly mastered uncached tracks (e.g. -3 LUFS)
/// never blast at 0.0 dB at track start.
///
/// Fed from `pcm_lookahead` (~115 ms ahead of DAC output) in 50 ms sub-blocks / 100 ms sliding
/// windows; tracks the loudest momentary window & sample peak seen so far and produces a
/// monotonically non-increasing attenuation gain (`<= 0.0 dB`).
pub struct ProvisionalLoudnessGuard {
    ch: usize,
    block_frames: usize,
    min_partial_frames: usize,
    pre: [f64; 5],
    rlb: [f64; 5],
    sh: Vec<Biquad>,
    hp: Vec<Biquad>,
    block_sum: Vec<f64>,
    block_fill: usize,
    prev_block_pow: Option<f64>,
    max_lufs: f64,
    peak_lin: f64,
}

impl ProvisionalLoudnessGuard {
    pub fn new(sample_rate: u32, channels: usize) -> Self {
        let sr = sample_rate.max(8_000);
        let ch = channels.max(1);
        let block_frames = (sr as usize / 20).max(1); // 50 ms sub-blocks
        let min_partial_frames = (sr as usize / 50).max(1); // 20 ms partial evaluation
        let pre = k_pre_coeffs(sr);
        let rlb = k_rlb_coeffs(sr);
        Self {
            ch,
            block_frames,
            min_partial_frames,
            pre,
            rlb,
            sh: (0..ch).map(|_| Biquad::from_coeffs(pre)).collect(),
            hp: (0..ch).map(|_| Biquad::from_coeffs(rlb)).collect(),
            block_sum: vec![0.0; ch],
            block_fill: 0,
            prev_block_pow: None,
            max_lufs: -120.0,
            peak_lin: 0.0,
        }
    }

    /// Resets filter memory & partial block on mid-scan seek while keeping peak/max loudness floor.
    pub fn reset_filters(&mut self) {
        for c in 0..self.ch {
            self.sh[c] = Biquad::from_coeffs(self.pre);
            self.hp[c] = Biquad::from_coeffs(self.rlb);
            self.block_sum[c] = 0.0;
        }
        self.block_fill = 0;
        self.prev_block_pow = None;
    }

    pub fn process_interleaved(&mut self, samples: &[f32], frames: usize) {
        let ch = self.ch;
        for f in 0..frames {
            let base = f * ch;
            for c in 0..ch {
                let x = samples[base + c] as f64;
                let a = x.abs();
                if a > self.peak_lin {
                    self.peak_lin = a;
                }
                let y = self.hp[c].step(self.sh[c].step(x));
                self.block_sum[c] += y * y;
            }
            self.block_fill += 1;
            if self.block_fill >= self.block_frames {
                self.close_block();
            }
        }
    }

    fn close_block(&mut self) {
        let mut pow = 0.0_f64;
        let denom = self.block_fill.max(1) as f64;
        for c in 0..self.ch {
            pow += self.block_sum[c] / denom;
            self.block_sum[c] = 0.0;
        }
        self.block_fill = 0;
        // 100 ms sliding average on continuous audio, or instant 50 ms block when emerging from silence
        let win_pow = match self.prev_block_pow {
            Some(prev) if prev > pow * 0.25 => (prev + pow) * 0.5,
            _ => pow,
        };
        let lufs = LoudnessMeter::pow_to_loudness(win_pow);
        if lufs.is_finite() && lufs > self.max_lufs {
            self.max_lufs = lufs;
        }
        self.prev_block_pow = Some(pow);
    }

    pub fn effective_lufs(&self) -> f64 {
        let mut lufs = self.max_lufs;
        if self.block_fill >= self.min_partial_frames {
            let mut pow = 0.0_f64;
            let denom = self.block_fill as f64;
            for c in 0..self.ch {
                pow += self.block_sum[c] / denom;
            }
            let partial_lufs = LoudnessMeter::pow_to_loudness(pow);
            if partial_lufs.is_finite() && partial_lufs > lufs {
                lufs = partial_lufs;
            }
        }
        lufs
    }

    /// Returns a conservative provisional attenuation in dB (`<= 0.0 dB`) against `target_lufs`.
    /// Never boosts while scanning; also clamps peaks exceeding 0 dBFS (e.g. hot MP3 decodes).
    pub fn provisional_gain_db(&self, target_lufs: f64) -> f32 {
        let peak_db = if self.peak_lin > 0.0 {
            Some(20.0 * self.peak_lin.log10())
        } else {
            None
        };
        let lufs = self.effective_lufs();
        let mut g = if lufs.is_finite() && lufs > target_lufs {
            normalize_gain_db(lufs, peak_db, target_lufs).min(0.0)
        } else {
            0.0
        };
        if let Some(pk) = peak_db {
            if pk.is_finite() && pk > 0.0 {
                let max_g = (-pk - 0.1) as f32;
                if g > max_g {
                    g = max_g;
                }
            }
        }
        g.clamp(-18.0, 0.0)
    }

    /// Linear gain multiplier (`<= 1.0`) corresponding to `provisional_gain_db`.
    #[inline]
    pub fn provisional_gain_lin(&self, target_lufs: f64) -> f32 {
        let db = self.provisional_gain_db(target_lufs);
        if db >= -0.001 {
            1.0
        } else {
            10.0_f32.powf(db / 20.0).clamp(0.05, 1.0)
        }
    }
}

/// Computes True-Peak-clamped normalization gain in dB (`target_lufs - lufs`), reserving
/// `-1.0 dBTP` headroom when boosting quiet tracks (EBU R128 / ReplayGain 2.0 practice) and
/// pulling any inter-sample overs above `0 dBTP` safely below clipping.
pub fn normalize_gain_db(lufs: f64, peak_db: Option<f64>, target_lufs: f64) -> f32 {
    if !lufs.is_finite() || lufs <= -69.5 {
        return 0.0;
    }
    let mut g = target_lufs - lufs;
    if let Some(pk) = peak_db {
        if pk.is_finite() {
            if g > 0.0 {
                // Positive boost must never push True Peak above -1.0 dBTP; if the track already
                // peaks between -1.0 and 0 dBTP, hold at 0.0 dB (or attenuate if > 0 dBTP).
                let safe_boost = (-pk - 1.0).max((-pk - 0.1).min(0.0));
                if g > safe_boost {
                    g = safe_boost;
                }
            } else {
                let max_g = -pk - 0.1;
                if g > max_g {
                    g = max_g;
                }
            }
        }
    }
    g.clamp(-18.0, 12.0) as f32
}

/// Computes peak-clamped normalization gain in dB from embedded ReplayGain tag fields,
/// adapting cleanly from ReplayGain 2.0's -18.0 LUFS reference to any custom `target_lufs`.
pub fn normalize_gain_db_from_tag(
    rg_gain_db: f32,
    rg_peak_lin: Option<f32>,
    target_lufs: f64,
) -> f32 {
    let lufs = DEFAULT_TARGET_LUFS - (rg_gain_db as f64);
    let peak_db = rg_peak_lin
        .filter(|&p| p > 0.0 && p.is_finite())
        .map(|p| 20.0 * (p as f64).log10());
    normalize_gain_db(lufs, peak_db, target_lufs)
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct CacheEntry {
    mtime_secs: u64,
    size: u64,
    lufs: f64,
    peak_db: f64,
}

struct CacheState {
    loaded: bool,
    map: HashMap<String, CacheEntry>,
}

static CACHE: OnceLock<Mutex<CacheState>> = OnceLock::new();
static CACHE_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn cache_lock() -> &'static Mutex<CacheState> {
    CACHE.get_or_init(|| {
        Mutex::new(CacheState {
            loaded: false,
            map: HashMap::new(),
        })
    })
}

const MAX_LOUDNESS_CACHE_ENTRIES: usize = 8192;

fn cache_file_path() -> PathBuf {
    data_dir().join("loudness.json")
}

fn prune_loudness_cache(map: &mut HashMap<String, CacheEntry>, max_entries: usize) {
    if map.len() <= max_entries {
        return;
    }
    let mut keys: Vec<(String, u64)> = map
        .iter()
        .map(|(k, v)| (k.clone(), v.mtime_secs))
        .collect();
    keys.sort_by_key(|(_, m)| *m);
    let drop_n = map.len().saturating_sub(max_entries);
    for (k, _) in keys.into_iter().take(drop_n) {
        map.remove(&k);
    }
}

fn ensure_loaded(state: &mut CacheState) {
    if state.loaded {
        return;
    }
    state.loaded = true;
    let p = cache_file_path();
    if let Ok(txt) = fs::read_to_string(&p) {
        if let Ok(m) = serde_json::from_str::<HashMap<String, CacheEntry>>(&txt) {
            state.map = m;
        }
    }
}

pub fn cache_key_for(path: &Path, start_secs: f64, end_secs: Option<f64>) -> String {
    if start_secs > 0.0 || end_secs.is_some() {
        format!(
            "{}#cue:{:.3}-{:.3}",
            path.to_string_lossy(),
            start_secs,
            end_secs.unwrap_or(-1.0)
        )
    } else {
        path.to_string_lossy().to_string()
    }
}

pub fn cache_get_key(backing_path: &Path, cache_key: &str) -> Option<(f64, f64)> {
    let (mtime, size) = file_sig(backing_path)?;
    let key = cache_key.to_ascii_lowercase();
    let mut g = cache_lock().lock().ok()?;
    ensure_loaded(&mut g);
    let e = g.map.get(&key)?;
    if e.mtime_secs == mtime && e.size == size {
        Some((e.lufs, e.peak_db))
    } else {
        None
    }
}

pub fn cache_put_key(backing_path: &Path, cache_key: &str, lufs: f64, peak_db: f64) {
    if !lufs.is_finite() || !peak_db.is_finite() {
        return;
    }
    let Some((mtime_secs, size)) = file_sig(backing_path) else {
        return;
    };
    let key = cache_key.to_ascii_lowercase();
    if let Ok(mut g) = cache_lock().lock() {
        ensure_loaded(&mut g);
        g.map.insert(
            key,
            CacheEntry {
                mtime_secs,
                size,
                lufs,
                peak_db,
            },
        );
        prune_loudness_cache(&mut g.map, MAX_LOUDNESS_CACHE_ENTRIES);
    } else {
        return;
    }

    // Snapshot the map under the lock and serialize JSON outside `CACHE` so the real-time audio
    // thread never stalls behind JSON serialization, disk I/O, or Defender rename retries.
    let wlock = CACHE_WRITE_LOCK.get_or_init(|| Mutex::new(()));
    if let Ok(_wg) = wlock.lock() {
        let map_snapshot = cache_lock().lock().ok().map(|g| g.map.clone());
        if let Some(json) = map_snapshot.and_then(|m| serde_json::to_string(&m).ok()) {
            let p = cache_file_path();
            let _ = atomic_write(&p, json.as_bytes());
        }
    }
}

// ── Real-Time EBU R128 Loudness & Dynamics Meter (for the `LUFS` Analyzer View) ──

/// Rolling Loudness & Dynamics history cadence: 50 ms per committed point (720 pts = 36.0 seconds).
pub const LUFS_POINT_SECS: f32 = 0.05;
pub const LUFS_HISTORY_LEN: usize = 720;

/// 30 sub-blocks per 100 ms EBU R128 hop -> 3.333 ms (300 Hz) live Momentary / Short-Term / 4× True Peak
/// updates. `300` divides EVERY standard audio sample rate (44.1 / 48 / 88.2 / 96 / 176.4 / 192 / 384 kHz)
/// cleanly with zero remainder, keeping live LUFS data ahead of 120 / 144 / 165 / 240 Hz displays.
const LUFS_SUBS_PER_POINT: usize = 15; // 15 * 3.333 ms = 50.000 ms curve history spacing
const LUFS_SUBS_PER_HOP: usize = 30; // 30 * 3.333 ms = 100.000 ms exact EBU R128 gating hop
const LUFS_MOM_SUBS: usize = 4 * LUFS_SUBS_PER_HOP; // 120 * 3.333 ms = 400.000 ms
const LUFS_ST_SUBS: usize = 30 * LUFS_SUBS_PER_HOP; // 900 * 3.333 ms = 3000.000 ms
const LUFS_FAST_TP_SUBS: usize = 10; // 10 * 3.333 ms = 33.3 ms fast live True Peak crest

const LUFS_HIST_MIN: f64 = -70.0;
const LUFS_HIST_BINS: usize = 800; // -70.0 .. +9.9 LUFS at 0.1 LU resolution

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoudnessPoint {
    pub st_lufs: f32,
    pub mom_lufs: f32,
    pub tp_dbtp: f32,
    pub psr_lu: f32,
}

#[derive(Clone, Debug)]
pub struct LiveLoudnessSnapshot {
    pub st_lufs: f32,
    pub mom_lufs: f32,
    pub int_lufs: f32,
    pub lra_lu: f32,
    pub cur_tp_dbtp: f32,
    pub max_tp_dbtp: f32,
    pub psr_lu: f32,
    /// Continuous fractional progress (`0.0..1.0`) within the current 50 ms history slot.
    pub sub_phase: f32,
    /// Monotonically bumped on every 50 ms history commit AND on meter reset.
    pub history_ver: u64,
    pub has_signal: bool,
    pub has_integrated: bool,
    pub has_lra: bool,
    pub history: Arc<Vec<LoudnessPoint>>,
}

impl Default for LiveLoudnessSnapshot {
    fn default() -> Self {
        Self {
            st_lufs: -70.0,
            mom_lufs: -70.0,
            int_lufs: -70.0,
            lra_lu: 0.0,
            cur_tp_dbtp: -96.0,
            max_tp_dbtp: -96.0,
            psr_lu: 0.0,
            sub_phase: 0.0,
            history_ver: 0,
            has_signal: false,
            has_integrated: false,
            has_lra: false,
            history: Arc::new(Vec::new()),
        }
    }
}

#[inline]
fn pow_to_lufs(p: f64) -> f64 {
    if p <= 1e-12 {
        -70.0
    } else {
        (METER_OFFSET + 10.0 * p.log10()).clamp(-70.0, 9.9)
    }
}

#[inline]
fn lufs_to_hist_bin(lufs: f64) -> Option<usize> {
    if lufs < GATE_ABSOLUTE || !lufs.is_finite() {
        return None;
    }
    let idx = ((lufs - LUFS_HIST_MIN) * 10.0).round() as isize;
    Some(idx.clamp(0, (LUFS_HIST_BINS - 1) as isize) as usize)
}

#[inline]
fn hist_bin_lufs(bin: usize) -> f64 {
    LUFS_HIST_MIN + (bin as f64) * 0.1
}

#[inline]
fn hist_bin_pow(bin: usize) -> f64 {
    10.0_f64.powf((hist_bin_lufs(bin) - METER_OFFSET) / 10.0)
}

#[inline]
fn lin_to_dbtp(lin: f32) -> f32 {
    if lin <= 1e-5 {
        -96.0
    } else {
        (20.0 * lin.log10()).clamp(-96.0, 6.0)
    }
}

/// Precomputed 8-tap Hann-windowed-sinc 4× oversampling polyphase FIR kernels for exact
/// ITU-R BS.1770-4 inter-sample True Peak reconstruction (`t = 0.25, 0.50, 0.75` between taps 3 & 4).
fn true_peak_4x_kernels() -> &'static [[f32; 8]; 3] {
    static KERNELS: OnceLock<[[f32; 8]; 3]> = OnceLock::new();
    KERNELS.get_or_init(|| {
        let mut out = [[0.0_f32; 8]; 3];
        for (p, &t) in [0.25_f64, 0.50, 0.75].iter().enumerate() {
            let mut sum = 0.0_f64;
            let mut tmp = [0.0_f64; 8];
            for m in 0..8 {
                let d = (m as f64) - 3.0 - t;
                let sinc = if d.abs() < 1e-12 {
                    1.0
                } else {
                    let x = std::f64::consts::PI * d;
                    x.sin() / x
                };
                let win = 0.5 * (1.0 + (std::f64::consts::PI * d / 4.0).cos());
                tmp[m] = sinc * win;
                sum += tmp[m];
            }
            for m in 0..8 {
                out[p][m] = (tmp[m] / sum) as f32;
            }
        }
        out
    })
}

/// 4× oversampled windowed-sinc True Peak estimator between `h[3]` and `h[4]` (< 0.1 dB error at Fs/4).
#[inline]
fn true_peak_4x_sinc(h: &[f32; 8], kernels: &[[f32; 8]; 3]) -> f32 {
    let mut pk = h[3].abs().max(h[4].abs());
    for k in kernels {
        let v = h[0] * k[0]
            + h[1] * k[1]
            + h[2] * k[2]
            + h[3] * k[3]
            + h[4] * k[4]
            + h[5] * k[5]
            + h[6] * k[6]
            + h[7] * k[7];
        let av = v.abs();
        if av > pk {
            pk = av;
        }
    }
    pk
}

/// Real-time stereo ITU-R BS.1770-4 / EBU R128 Loudness & Dynamics analyzer:
/// - 300 Hz (`3.333 ms` sub-block) O(1) live Momentary (400 ms), Short-Term (3 s), 4× Sinc True Peak & PSR
/// - 20 Hz (`50 ms` point) 36 s rolling curve history + exact 100 ms hop EBU R128 Integrated & LRA histograms
/// - Zero per-frame heap allocation; matches every display refresh rate cleanly up to 240+ FPS.
pub struct LiveLoudnessMeter {
    sample_rate: u32,
    sub_samples: usize,
    sh: [Biquad; 2],
    hp: [Biquad; 2],
    tp_hist: [[f32; 8]; 2],
    tp_kernels: [[f32; 8]; 3],
    sub_sum_l: f64,
    sub_sum_r: f64,
    sub_fill: usize,
    sub_tp_lin: f32,
    point_tp_lin: f32,
    max_tp_lin: f32,
    sub_in_point: usize,
    sub_in_hop: usize,
    ring_900: Vec<f64>,
    ring_head: usize,
    ring_len: usize,
    mom_sum: f64,
    st_sum: f64,
    tp_ring_120: [f32; LUFS_MOM_SUBS],
    tp_ring_head: usize,
    tp_ring_len: usize,
    psr_smooth: f32,
    int_hist: [u32; LUFS_HIST_BINS],
    int_count: u64,
    lra_hist: [u32; LUFS_HIST_BINS],
    lra_count: u64,
    history_ver: u64,
    history_dirty: bool,
    publish_history: bool,
    history: VecDeque<LoudnessPoint>,
    pub snapshot: LiveLoudnessSnapshot,
}

impl LiveLoudnessMeter {
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(8_000);
        let pre = k_pre_coeffs(sr);
        let rlb = k_rlb_coeffs(sr);
        Self {
            sample_rate: sr,
            sub_samples: (sr as usize / (10 * LUFS_SUBS_PER_HOP)).max(1),
            sh: [Biquad::from_coeffs(pre), Biquad::from_coeffs(pre)],
            hp: [Biquad::from_coeffs(rlb), Biquad::from_coeffs(rlb)],
            tp_hist: [[0.0; 8]; 2],
            tp_kernels: *true_peak_4x_kernels(),
            sub_sum_l: 0.0,
            sub_sum_r: 0.0,
            sub_fill: 0,
            sub_tp_lin: 0.0,
            point_tp_lin: 0.0,
            max_tp_lin: 0.0,
            sub_in_point: 0,
            sub_in_hop: 0,
            ring_900: vec![0.0; LUFS_ST_SUBS],
            ring_head: 0,
            ring_len: 0,
            mom_sum: 0.0,
            st_sum: 0.0,
            tp_ring_120: [-96.0; LUFS_MOM_SUBS],
            tp_ring_head: 0,
            tp_ring_len: 0,
            psr_smooth: 0.0,
            int_hist: [0; LUFS_HIST_BINS],
            int_count: 0,
            lra_hist: [0; LUFS_HIST_BINS],
            lra_count: 0,
            history_ver: 0,
            history_dirty: false,
            publish_history: true,
            history: VecDeque::with_capacity(LUFS_HISTORY_LEN),
            snapshot: LiveLoudnessSnapshot::default(),
        }
    }

    /// Enables or disables 20 Hz `Arc<Vec<LoudnessPoint>>` history snapshot publication.
    /// Scalar metrics & ring history keep tracking either way; when re-enabled, flushes any
    /// accumulated history immediately so switching to the `LUFS` view shows the full 36 s curve.
    pub fn set_publish_history(&mut self, active: bool) {
        self.publish_history = active;
        if active && self.history_dirty {
            self.flush_history_snapshot();
        }
    }

    fn flush_history_snapshot(&mut self) {
        self.history_dirty = false;
        let mut vec_copy = Vec::with_capacity(self.history.len());
        vec_copy.extend(self.history.iter().copied());
        self.snapshot.history_ver = self.history_ver;
        self.snapshot.history = Arc::new(vec_copy);
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate.max(8_000);
        if sr == self.sample_rate {
            return;
        }
        let pre = k_pre_coeffs(sr);
        let rlb = k_rlb_coeffs(sr);
        self.sample_rate = sr;
        self.sub_samples = (sr as usize / (10 * LUFS_SUBS_PER_HOP)).max(1);
        self.sh = [Biquad::from_coeffs(pre), Biquad::from_coeffs(pre)];
        self.hp = [Biquad::from_coeffs(rlb), Biquad::from_coeffs(rlb)];
        self.sub_sum_l = 0.0;
        self.sub_sum_r = 0.0;
        self.sub_fill = 0;
        self.tp_hist = [[0.0; 8]; 2];
    }

    pub fn reset(&mut self) {
        let pre = k_pre_coeffs(self.sample_rate);
        let rlb = k_rlb_coeffs(self.sample_rate);
        self.sh = [Biquad::from_coeffs(pre), Biquad::from_coeffs(pre)];
        self.hp = [Biquad::from_coeffs(rlb), Biquad::from_coeffs(rlb)];
        self.tp_hist = [[0.0; 8]; 2];
        self.sub_sum_l = 0.0;
        self.sub_sum_r = 0.0;
        self.sub_fill = 0;
        self.sub_tp_lin = 0.0;
        self.point_tp_lin = 0.0;
        self.max_tp_lin = 0.0;
        self.sub_in_point = 0;
        self.sub_in_hop = 0;
        self.ring_900.fill(0.0);
        self.ring_head = 0;
        self.ring_len = 0;
        self.mom_sum = 0.0;
        self.st_sum = 0.0;
        self.tp_ring_120 = [-96.0; LUFS_MOM_SUBS];
        self.tp_ring_head = 0;
        self.tp_ring_len = 0;
        self.psr_smooth = 0.0;
        self.int_hist = [0; LUFS_HIST_BINS];
        self.int_count = 0;
        self.lra_hist = [0; LUFS_HIST_BINS];
        self.lra_count = 0;
        self.history_ver = self.history_ver.wrapping_add(1);
        self.history_dirty = false;
        self.history.clear();
        self.snapshot = LiveLoudnessSnapshot {
            history_ver: self.history_ver,
            ..LiveLoudnessSnapshot::default()
        };
    }

    /// Updates continuous sub-point phase (`0.0..1.0`) between 50 ms commits so the scrolling LUFS
    /// timeline locks smoothly to any display refresh rate (30 / 60 / 90 / 120 / 144 / 240+ FPS).
    #[inline]
    pub fn refresh_phase(&mut self) {
        let point_samples = (self.sub_samples * LUFS_SUBS_PER_POINT).max(1) as f32;
        let cur = (self.sub_in_point * self.sub_samples + self.sub_fill) as f32;
        self.snapshot.sub_phase = (cur / point_samples).clamp(0.0, 0.999);
    }

    #[inline]
    pub fn push_stereo(&mut self, l: f32, r: f32) {
        let l = if l.is_finite() { l } else { 0.0 };
        let r = if r.is_finite() { r } else { 0.0 };
        // 4× oversampled windowed-sinc True Peak per channel
        for (ch, s) in [l, r].into_iter().enumerate() {
            let h = &mut self.tp_hist[ch];
            h.copy_within(1..8, 0);
            h[7] = s;
            let pk = true_peak_4x_sinc(h, &self.tp_kernels);
            if pk > self.sub_tp_lin {
                self.sub_tp_lin = pk;
            }
        }
        // ITU-R BS.1770-4 K-weighting
        let yl = self.hp[0].step(self.sh[0].step(l as f64));
        let yr = self.hp[1].step(self.sh[1].step(r as f64));
        self.sub_sum_l += yl * yl;
        self.sub_sum_r += yr * yr;
        self.sub_fill += 1;
        if self.sub_fill >= self.sub_samples {
            self.close_sub_block();
        }
    }

    fn compute_integrated(&self) -> Option<f32> {
        if self.int_count == 0 {
            return None;
        }
        let mut pow_sum = 0.0_f64;
        for b in 0..LUFS_HIST_BINS {
            let cnt = self.int_hist[b];
            if cnt > 0 {
                pow_sum += (cnt as f64) * hist_bin_pow(b);
            }
        }
        let mean1 = pow_sum / (self.int_count as f64);
        let rel_thresh = pow_to_lufs(mean1) + REL_GATE_OFFSET;
        let start_bin = lufs_to_hist_bin(rel_thresh).unwrap_or(0);

        let mut pow_sum2 = 0.0_f64;
        let mut cnt2 = 0_u64;
        for b in start_bin..LUFS_HIST_BINS {
            let cnt = self.int_hist[b];
            if cnt > 0 {
                pow_sum2 += (cnt as f64) * hist_bin_pow(b);
                cnt2 += cnt as u64;
            }
        }
        if cnt2 == 0 {
            Some(pow_to_lufs(mean1) as f32)
        } else {
            Some(pow_to_lufs(pow_sum2 / (cnt2 as f64)) as f32)
        }
    }

    fn compute_lra(&self) -> Option<f32> {
        if self.lra_count < 2 {
            return None;
        }
        let mut pow_sum = 0.0_f64;
        for b in 0..LUFS_HIST_BINS {
            let cnt = self.lra_hist[b];
            if cnt > 0 {
                pow_sum += (cnt as f64) * hist_bin_pow(b);
            }
        }
        let mean1 = pow_sum / (self.lra_count as f64);
        let rel_thresh = pow_to_lufs(mean1) - 20.0;
        let start_bin = lufs_to_hist_bin(rel_thresh).unwrap_or(0);

        let mut total = 0_u64;
        for b in start_bin..LUFS_HIST_BINS {
            total += self.lra_hist[b] as u64;
        }
        if total < 2 {
            return None;
        }

        let target_lo = ((total as f64) * 0.10).ceil().max(1.0) as u64;
        let target_hi = ((total as f64) * 0.95).ceil().max(1.0) as u64;
        let mut acc = 0_u64;
        let mut l10 = hist_bin_lufs(start_bin);
        let mut l95 = l10;
        let mut got_lo = false;
        for b in start_bin..LUFS_HIST_BINS {
            let c = self.lra_hist[b] as u64;
            if c == 0 {
                continue;
            }
            acc += c;
            if !got_lo && acc >= target_lo {
                l10 = hist_bin_lufs(b);
                got_lo = true;
            }
            if acc >= target_hi {
                l95 = hist_bin_lufs(b);
                break;
            }
        }
        Some((l95 - l10).max(0.0) as f32)
    }

    /// Closes one 3.333 ms (300 Hz) sub-block in O(1) time, refreshing live Short-Term / Momentary /
    /// 4× True Peak / PSR readouts with zero heap allocation, committing a 36 s curve point every
    /// 50 ms (15 subs) and gating into EBU R128 Integrated / LRA histograms every 100 ms (30 subs).
    fn close_sub_block(&mut self) {
        let denom = self.sub_fill.max(1) as f64;
        let pow = (self.sub_sum_l + self.sub_sum_r) / denom;
        self.sub_sum_l = 0.0;
        self.sub_sum_r = 0.0;
        self.sub_fill = 0;

        // O(1) sliding sums for Short-Term (3.0 s = 900 subs) and Momentary (400 ms = 120 subs)
        if self.ring_len >= LUFS_ST_SUBS {
            self.st_sum = (self.st_sum - self.ring_900[self.ring_head]).max(0.0);
        }
        if self.ring_len >= LUFS_MOM_SUBS {
            let drop_m = (self.ring_head + LUFS_ST_SUBS - LUFS_MOM_SUBS) % LUFS_ST_SUBS;
            self.mom_sum = (self.mom_sum - self.ring_900[drop_m]).max(0.0);
        }
        self.ring_900[self.ring_head] = pow;
        self.st_sum += pow;
        self.mom_sum += pow;
        self.ring_head = (self.ring_head + 1) % LUFS_ST_SUBS;
        if self.ring_len < LUFS_ST_SUBS {
            self.ring_len += 1;
        }

        let m_cnt = self.ring_len.min(LUFS_MOM_SUBS);
        let mom_lufs = pow_to_lufs(self.mom_sum / (m_cnt as f64));
        let st_lufs = pow_to_lufs(self.st_sum / (self.ring_len as f64));

        // 4× True Peak: 3.333 ms sub-block, 50 ms history point peak, and session max peak
        let sub_tp = self.sub_tp_lin;
        self.sub_tp_lin = 0.0;
        if sub_tp > self.point_tp_lin {
            self.point_tp_lin = sub_tp;
        }
        if sub_tp > self.max_tp_lin {
            self.max_tp_lin = sub_tp;
        }
        let sub_tp_dbtp = lin_to_dbtp(sub_tp);
        let max_tp_dbtp = lin_to_dbtp(self.max_tp_lin);

        // Rolling 400 ms True Peak ring (120 * 3.333 ms) for PSR + fast 33.3 ms crest for live readout
        self.tp_ring_120[self.tp_ring_head] = sub_tp_dbtp;
        self.tp_ring_head = (self.tp_ring_head + 1) % LUFS_MOM_SUBS;
        if self.tp_ring_len < LUFS_MOM_SUBS {
            self.tp_ring_len += 1;
        }
        let fast_n = self.tp_ring_len.min(LUFS_FAST_TP_SUBS);
        let mut fast_tp = -96.0_f32;
        for k in 0..fast_n {
            let idx = (self.tp_ring_head + LUFS_MOM_SUBS - 1 - k) % LUFS_MOM_SUBS;
            if self.tp_ring_120[idx] > fast_tp {
                fast_tp = self.tp_ring_120[idx];
            }
        }
        let mut recent_tp = fast_tp;
        for k in fast_n..self.tp_ring_len {
            let idx = (self.tp_ring_head + LUFS_MOM_SUBS - 1 - k) % LUFS_MOM_SUBS;
            if self.tp_ring_120[idx] > recent_tp {
                recent_tp = self.tp_ring_120[idx];
            }
        }

        let has_signal = st_lufs > -65.0 || mom_lufs > -65.0 || fast_tp > -65.0;
        let raw_psr = if st_lufs > -60.0 && recent_tp > -60.0 {
            (recent_tp - st_lufs as f32).clamp(0.0, 32.0)
        } else {
            0.0
        };
        if self.psr_smooth <= 0.01 {
            self.psr_smooth = raw_psr;
        } else {
            // Rate-equivalent ~110 ms exponential smoothing at 300 Hz
            self.psr_smooth += (raw_psr - self.psr_smooth) * 0.030;
        }

        // Update 300 Hz live scalar fields immediately (zero heap allocation!)
        self.snapshot.st_lufs = st_lufs as f32;
        self.snapshot.mom_lufs = mom_lufs as f32;
        self.snapshot.cur_tp_dbtp = fast_tp;
        self.snapshot.max_tp_dbtp = max_tp_dbtp;
        self.snapshot.psr_lu = self.psr_smooth;
        self.snapshot.has_signal = has_signal;

        self.sub_in_point += 1;
        self.sub_in_hop += 1;

        // Exact 100 ms EBU R128 hop boundary: gate into histograms + resync O(1) sums against drift
        if self.sub_in_hop >= LUFS_SUBS_PER_HOP {
            self.sub_in_hop = 0;
            let mut exact_st = 0.0_f64;
            for k in 0..self.ring_len {
                let idx = (self.ring_head + LUFS_ST_SUBS - 1 - k) % LUFS_ST_SUBS;
                exact_st += self.ring_900[idx];
            }
            let mut exact_mom = 0.0_f64;
            for k in 0..m_cnt {
                let idx = (self.ring_head + LUFS_ST_SUBS - 1 - k) % LUFS_ST_SUBS;
                exact_mom += self.ring_900[idx];
            }
            self.st_sum = exact_st;
            self.mom_sum = exact_mom;

            if self.ring_len >= LUFS_MOM_SUBS {
                if let Some(bin) = lufs_to_hist_bin(mom_lufs) {
                    self.int_hist[bin] = self.int_hist[bin].saturating_add(1);
                    self.int_count += 1;
                }
            }
            if self.ring_len >= LUFS_ST_SUBS {
                if let Some(bin) = lufs_to_hist_bin(st_lufs) {
                    self.lra_hist[bin] = self.lra_hist[bin].saturating_add(1);
                    self.lra_count += 1;
                }
            }

            let int_opt = self.compute_integrated();
            let lra_opt = self.compute_lra();
            self.snapshot.int_lufs = int_opt.unwrap_or(-70.0);
            self.snapshot.lra_lu = lra_opt.unwrap_or(0.0);
            self.snapshot.has_integrated = int_opt.is_some();
            self.snapshot.has_lra = lra_opt.is_some();
        }

        if self.sub_in_point < LUFS_SUBS_PER_POINT {
            self.snapshot.sub_phase = (self.sub_in_point as f32) / (LUFS_SUBS_PER_POINT as f32);
            return;
        }

        // Exact 50 ms history commit (720 pts = 36.0 s rolling curve)
        self.sub_in_point = 0;
        let point_tp_dbtp = lin_to_dbtp(self.point_tp_lin);
        self.point_tp_lin = 0.0;

        let pt = LoudnessPoint {
            st_lufs: st_lufs as f32,
            mom_lufs: mom_lufs as f32,
            tp_dbtp: point_tp_dbtp,
            psr_lu: self.psr_smooth,
        };
        if self.history.len() >= LUFS_HISTORY_LEN {
            self.history.pop_front();
        }
        self.history.push_back(pt);

        self.history_ver = self.history_ver.wrapping_add(1);
        self.snapshot.sub_phase = 0.0;
        if self.publish_history {
            self.flush_history_snapshot();
        } else {
            self.history_dirty = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r128_meter_measures_1khz_sine_and_clamps_peaks() {
        let sr = 48_000_u32;
        let mut meter = LoudnessMeter::new(sr, 2);
        // Stereo 1 kHz sine at -20 dBFS peak (amp = 0.1 -> mono -23.01 dB RMS, stereo sum = -20.0 dB -> ~-20.0 LUFS)
        let amp = 0.1_f32;
        let frames = sr as usize * 2;
        let mut buf = Vec::with_capacity(frames * 2);
        for n in 0..frames {
            let s = amp * (2.0 * std::f32::consts::PI * 1000.0 * n as f32 / sr as f32).sin();
            buf.push(s);
            buf.push(s);
        }
        meter.process_interleaved(&buf, frames);
        meter.finish();

        let lufs = meter.integrated_lufs();
        let pk = meter.peak_db();
        assert!(
            (lufs - (-20.0)).abs() < 0.8,
            "1 kHz -20 dBFS stereo sine LUFS = {lufs:.2} (expected ~-20.0)"
        );
        assert!(
            (pk - (-20.0)).abs() < 0.1,
            "1 kHz -20 dBFS peak = {pk:.2} dBFS"
        );

        let boost = normalize_gain_db(lufs, Some(pk), DEFAULT_TARGET_LUFS);
        assert!(
            boost > 1.2 && boost < 2.8,
            "expected ~+2.0 dB boost for -20 LUFS signal, got {boost:.2}"
        );

        // Loud mastered track (-8 LUFS, -0.2 dBFS peak) -> -10.0 dB attenuation
        let atten = normalize_gain_db(-8.0, Some(-0.2), DEFAULT_TARGET_LUFS);
        assert!((atten - (-10.0)).abs() < 0.01);

        // Quiet dynamic track (-24 LUFS, -1.0 dBTP peak) -> clamped to 0.0 dB (preserves -1.0 dBTP ceiling)
        let clamped_zero = normalize_gain_db(-24.0, Some(-1.0), DEFAULT_TARGET_LUFS);
        assert!((clamped_zero - 0.0).abs() < 0.01);

        // Quiet dynamic track (-24 LUFS, -3.5 dBTP peak) -> clamped to +2.5 dB (-1.0 dBTP ceiling)
        let clamped_boost = normalize_gain_db(-24.0, Some(-3.5), DEFAULT_TARGET_LUFS);
        assert!((clamped_boost - 2.5).abs() < 0.01);

        // Offline LoudnessMeter must catch >+2.6 dBTP inter-sample over on brickwall Fs/4 wave
        let mut tp_meter = LoudnessMeter::new(48_000, 1);
        let clipped_wave: Vec<f32> = (0..1024)
            .map(|i| if (i / 2) % 2 == 0 { 1.0 } else { -1.0 })
            .collect();
        tp_meter.process_interleaved(&clipped_wave, clipped_wave.len());
        tp_meter.finish();
        assert!(
            tp_meter.peak_db() > 2.5,
            "offline LoudnessMeter should catch >+2.5 dBTP inter-sample over, got {:.2} dBTP",
            tp_meter.peak_db()
        );

        // CUE virtual slice cache keys are distinct from whole-file keys and from each other
        let p = Path::new(r"E:\Music\Album.flac");
        let k_full = cache_key_for(p, 0.0, None);
        let k_t1 = cache_key_for(p, 0.0, Some(185.25));
        let k_t2 = cache_key_for(p, 185.25, Some(412.0));
        assert_ne!(k_full, k_t1);
        assert_ne!(k_t1, k_t2);
    }

    #[test]
    fn provisional_loudness_guard_attenuates_hot_tracks_from_lookahead_and_leaves_quiet_untouched() {
        let sr = 48_000_u32;
        let lookahead_frames = (sr as f64 * 0.115) as usize; // 115 ms

        // 1. Hot mastered track (~-3 dBFS stereo 1 kHz sine -> ~-3 LUFS): must attenuate ~-15 dB immediately
        let mut guard_hot = ProvisionalLoudnessGuard::new(sr, 2);
        let amp_hot = 0.707_f32; // -3 dBFS peak
        let mut buf_hot = Vec::with_capacity(lookahead_frames * 2);
        for n in 0..lookahead_frames {
            let s = amp_hot * (2.0 * std::f32::consts::PI * 1000.0 * n as f32 / sr as f32).sin();
            buf_hot.push(s);
            buf_hot.push(s);
        }
        guard_hot.process_interleaved(&buf_hot, lookahead_frames);
        let db_hot = guard_hot.provisional_gain_db(DEFAULT_TARGET_LUFS);
        assert!(
            db_hot < -13.0 && db_hot > -16.5,
            "hot track 115 ms lookahead should attenuate ~-15 dB, got {db_hot:.2} dB"
        );

        // 2. Track with 50 ms silence followed by 65 ms loud drop: silence must NOT dilute drop protection
        let mut guard_drop = ProvisionalLoudnessGuard::new(sr, 2);
        let sil_frames = (sr as usize) / 20; // 50 ms silence
        let drop_frames = lookahead_frames - sil_frames;
        let mut buf_drop = vec![0.0_f32; sil_frames * 2];
        for n in 0..drop_frames {
            let s = amp_hot * (2.0 * std::f32::consts::PI * 1000.0 * n as f32 / sr as f32).sin();
            buf_drop.push(s);
            buf_drop.push(s);
        }
        guard_drop.process_interleaved(&buf_drop, lookahead_frames);
        let db_drop = guard_drop.provisional_gain_db(DEFAULT_TARGET_LUFS);
        assert!(
            db_drop < -13.0,
            "silence-then-drop 115 ms lookahead must still attenuate ~-15 dB, got {db_drop:.2} dB"
        );

        // 3. Quiet classical track (~-22 LUFS): must NOT boost or attenuate during scanning (0.0 dB)
        let mut guard_quiet = ProvisionalLoudnessGuard::new(sr, 2);
        let amp_quiet = 0.08_f32;
        let mut buf_quiet = Vec::with_capacity(lookahead_frames * 2);
        for n in 0..lookahead_frames {
            let s = amp_quiet * (2.0 * std::f32::consts::PI * 1000.0 * n as f32 / sr as f32).sin();
            buf_quiet.push(s);
            buf_quiet.push(s);
        }
        guard_quiet.process_interleaved(&buf_quiet, lookahead_frames);
        assert!(
            guard_quiet.provisional_gain_db(DEFAULT_TARGET_LUFS).abs() < 0.01,
            "quiet track should stay at 0.0 dB while scanning"
        );
        assert!((guard_quiet.provisional_gain_lin(DEFAULT_TARGET_LUFS) - 1.0).abs() < 1e-6);

        // 4. Monotonic latch: subsequent silence after loud start never releases attenuation prematurely
        let zeros = vec![0.0_f32; lookahead_frames * 2];
        guard_hot.process_interleaved(&zeros, lookahead_frames);
        let db_after_sil = guard_hot.provisional_gain_db(DEFAULT_TARGET_LUFS);
        assert!(
            (db_after_sil - db_hot).abs() < 0.01,
            "provisional attenuation must stay latched while scanning"
        );
    }

    #[test]
    fn live_loudness_meter_tracks_lufs_lra_psr_and_4x_true_peak() {
        let sr = 48_000_u32;
        let mut live = LiveLoudnessMeter::new(sr);

        // 4 seconds of -20 dBFS 1 kHz stereo sine -> ~-20.0 LUFS, steady LRA (~0 LU), TP ~-20 dBTP
        let amp_lo = 0.1_f32;
        for n in 0..(sr as usize * 4) {
            let s = amp_lo * (2.0 * std::f32::consts::PI * 1000.0 * n as f32 / sr as f32).sin();
            live.push_stereo(s, s);
        }
        assert!(live.snapshot.has_signal);
        assert!(live.snapshot.has_integrated);
        assert!(live.snapshot.has_lra);
        assert!(
            (live.snapshot.st_lufs - (-20.0)).abs() < 0.9,
            "steady -20 dBFS sine ST = {:.2}",
            live.snapshot.st_lufs
        );
        assert!(
            (live.snapshot.int_lufs - (-20.0)).abs() < 0.9,
            "steady -20 dBFS sine INT = {:.2}",
            live.snapshot.int_lufs
        );
        assert!(
            live.snapshot.lra_lu < 0.5,
            "steady sine LRA should be ~0 LU, got {:.2}",
            live.snapshot.lra_lu
        );
        assert!(
            live.snapshot.history.len() == 80,
            "4 seconds at 50 ms cadence must produce 80 history points, got {}",
            live.snapshot.history.len()
        );

        // Add 4 seconds 12 dB louder (-8 dBFS sine) -> LRA must expand significantly
        let amp_hi = 0.4_f32;
        for n in 0..(sr as usize * 4) {
            let s = amp_hi * (2.0 * std::f32::consts::PI * 1000.0 * n as f32 / sr as f32).sin();
            live.push_stereo(s, s);
        }
        assert!(
            live.snapshot.lra_lu > 6.0,
            "dynamic 12 dB shift should produce LRA > 6 LU, got {:.2}",
            live.snapshot.lra_lu
        );

        // 4× windowed-sinc True Peak accurately reconstructs Fs/4 0 dBFS cosine inter-sample crest (~1.00)
        let s = std::f32::consts::FRAC_1_SQRT_2;
        let tp_wave = [s, -s, -s, s, s, -s, -s, s];
        let tp_over = true_peak_4x_sinc(&tp_wave, true_peak_4x_kernels());
        assert!(
            (tp_over - 1.0).abs() < 0.03,
            "4x windowed-sinc True Peak should reconstruct Fs/4 0 dBFS crest (~1.00), got {tp_over:.4}"
        );
        // Brickwall-clipped Fs/4 wave ([-1,-1,+1,+1]) exceeds 0 dBFS by ~+3 dBTP
        let tp_clip = true_peak_4x_sinc(&[1.0, -1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0], true_peak_4x_kernels());
        assert!(
            tp_clip > 1.35,
            "4x True Peak should catch >+2.6 dBTP inter-sample over on clipped wave, got {tp_clip:.4}"
        );

        // Verify 300 Hz sub-block updates: pushing a single 3.33 ms (160-sample) step advances
        // live `sub_phase` and live scalar readouts immediately (ready for 144/240 Hz displays).
        let prev_hist_len = live.snapshot.history.len();
        let prev_ver = live.snapshot.history_ver;
        let prev_mom = live.snapshot.mom_lufs;
        for n in 0..(sr as usize / 300) {
            let s = 0.02_f32 * (2.0 * std::f32::consts::PI * 1000.0 * n as f32 / sr as f32).sin();
            live.push_stereo(s, s);
        }
        live.refresh_phase();
        assert_eq!(live.snapshot.history.len(), prev_hist_len);
        assert!(
            live.snapshot.sub_phase > 0.04 && live.snapshot.sub_phase < 0.12,
            "3.33 ms sub-block should advance sub_phase to ~1/15, got {:.3}",
            live.snapshot.sub_phase
        );
        assert!(
            live.snapshot.mom_lufs < prev_mom - 0.01,
            "300 Hz sub-block must update live momentary LUFS immediately"
        );

        live.reset();
        assert!(!live.snapshot.has_signal);
        assert!(live.snapshot.history.is_empty());
        assert!(live.snapshot.history_ver > prev_ver, "reset must bump history_ver");
    }

    #[test]
    fn loudness_meters_survive_nan_samples_and_deferred_history_flush() {
        let sr = 48_000_u32;
        let mut live = LiveLoudnessMeter::new(sr);
        live.set_publish_history(false);
        // Inject NaN / Inf samples followed by clean 1 kHz stereo sine
        live.push_stereo(f32::NAN, f32::INFINITY);
        live.push_stereo(f32::NEG_INFINITY, f32::NAN);
        for n in 0..(sr as usize * 2) {
            let s = 0.1_f32 * (2.0 * std::f32::consts::PI * 1000.0 * n as f32 / sr as f32).sin();
            live.push_stereo(s, s);
        }
        assert!(live.snapshot.st_lufs.is_finite());
        assert!(live.snapshot.cur_tp_dbtp.is_finite());
        assert!(live.snapshot.history.is_empty(), "history publishing disabled while LUFS hidden");
        live.set_publish_history(true);
        assert_eq!(
            live.snapshot.history.len(),
            40,
            "re-enabling LUFS view must immediately flush buffered history"
        );
    }
}

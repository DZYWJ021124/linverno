use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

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
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// ITU-R BS.1770-4 Stage 1 K-weighting pre-filter (high shelf: f0 = 1681.97 Hz, G = +4.0 dB, Q = 0.7072).
pub fn k_pre_coeffs(fs: u32) -> [f64; 5] {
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
pub fn k_rlb_coeffs(fs: u32) -> [f64; 5] {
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

/// Streaming EBU R128 / ITU-R BS.1770-4 integrated loudness & sample peak meter.
pub struct LoudnessMeter {
    ch: usize,
    step_samples: usize,
    sh: Vec<Biquad>,
    hp: Vec<Biquad>,
    step_sum: Vec<f64>,
    step_fill: usize,
    step_pow: Vec<f64>,
    peak_lin: f64,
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
            finished: false,
        }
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
                self.step_sum[c] += y * y;
            }
            self.step_fill += 1;
            if self.step_fill >= self.step_samples {
                self.close_step();
            }
        }
    }

    fn close_step(&mut self) {
        let mut pow = 0.0_f64;
        let denom = self.step_fill.max(1) as f64;
        for c in 0..self.ch {
            pow += self.step_sum[c] / denom;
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
        if self.step_fill > 0 {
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

/// Computes peak-clamped normalization gain in dB (`target_lufs - lufs`), leaving 0.1 dB
/// headroom below 0 dBFS to guarantee zero clipping.
pub fn normalize_gain_db(lufs: f64, peak_db: Option<f64>, target_lufs: f64) -> f32 {
    if !lufs.is_finite() || lufs <= -69.5 {
        return 0.0;
    }
    let mut g = target_lufs - lufs;
    if let Some(pk) = peak_db {
        if pk.is_finite() {
            let max_g = -pk - 0.1;
            if g > max_g {
                g = max_g;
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

    // Serialize & persist outside the main `CACHE` lock so real-time audio/preload cache
    // lookups never stall on disk I/O or Windows Defender rename retries.
    let wlock = CACHE_WRITE_LOCK.get_or_init(|| Mutex::new(()));
    if let Ok(_wg) = wlock.lock() {
        let json_opt = cache_lock()
            .lock()
            .ok()
            .and_then(|g| serde_json::to_string(&g.map).ok());
        if let Some(json) = json_opt {
            let p = cache_file_path();
            let _ = atomic_write(&p, json.as_bytes());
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

        // Quiet dynamic track (-24 LUFS, -1.0 dBFS peak) -> clamped to +0.9 dB to prevent clipping
        let clamped = normalize_gain_db(-24.0, Some(-1.0), DEFAULT_TARGET_LUFS);
        assert!((clamped - 0.9).abs() < 0.01);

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
}

use gpui_kit::*;
use std::sync::Arc;

use crate::fonts::mono_canvas_font;
use crate::i18n::Lang;
use crate::theme::{Palette, lerp_color};
use crate::ui::{lerp_f32, pal_darkness};

/// IEC 61260 / ISO 266 base-10 1/15-octave spectrum scale (`50` bands per decade):
/// `f_center(i) = 10^((BAND_START_STEP + i) / BANDS_PER_DECADE)`.
///
/// Spanning `i = 0..155` (`19.95 Hz .. 23.99 kHz`, passbands `19.50 Hz .. 24.55 kHz`), every
/// labeled frequency aligns dead-center on a dedicated integer bar index spaced in exact
/// multiples of 5 bars (`20 -> 0`, `50 -> 20`, `100 -> 35`, `200 -> 50`, `500 -> 70`,
/// `1K -> 85`, `2K -> 100`, `5K -> 120`, `10K -> 135`, `20K -> 150`), and every minor decade
/// subdivision (`30, 40, 60, 70, 80, 90, ...`) also falls strictly inside its assigned bar.
pub const BANDS_PER_DECADE: f64 = 50.0;
pub const BAND_START_STEP: i32 = 65; // 10^(65/50) = 19.9526 Hz (ISO 20 Hz)
pub const BAND_N: usize = 155; // 65..=219 -> 19.95 Hz .. 23.99 kHz
/// Ultrasonic Hi-Res extension (`220..=234` -> `25.12 kHz .. 47.86 kHz`, exact `40K` at index `165`).
pub const BAND_HIRES_EXTRA: usize = 15;
pub const BAND_HIRES_N: usize = BAND_N + BAND_HIRES_EXTRA; // 170 bands -> 19.95 Hz .. 47.86 kHz
/// Sub-columns per IEC 61260 1/15-octave band for raw-bin Hi-Res FFT spectrum (`1/60`-octave).
/// Guarantees exact subpixel alignment with `freq_grid()` bars in `SPLIT` and 4:1 row alignment
/// with the exterior frequency axis in `SPEC`.
pub const HIRES_SUB: usize = 4;
/// Standard audible Hi-Res raw-bin FFT columns (`155 * 4 = 620`, `19.50 Hz .. 24.55 kHz`).
pub const HIRES_N: usize = BAND_N * HIRES_SUB;
/// Ultrasonic Hi-Res raw-bin FFT extension (`15 * 4 = 60`, `24.55 kHz .. 48.98 kHz`).
pub const HIRES_EXTRA: usize = BAND_HIRES_EXTRA * HIRES_SUB;
/// Combined audible + ultrasonic Hi-Res raw-bin FFT columns (`680`).
pub const HIRES_TOTAL: usize = HIRES_N + HIRES_EXTRA;
pub const DB_CEIL: f32 = 0.0;

const F_MIN: f32 = 20.0;
const F_MAX: f32 = 24_000.0;

/// Beat-length peak freeze duration (seconds) before gravity drop begins.
const PEAK_HOLD_SECS: f32 = 0.55;
/// Ballistic downward acceleration (dB / s²) for crisp, rhythmic node drops.
const PEAK_GRAVITY_DB_S2: f32 = 155.0;
const PEAK_MAX_VEL_DB_S: f32 = 190.0;

/// Returns `(lo_hz, mid_hz, hi_hz)` for band `i` (`0..BAND_N`) on the IEC 61260 1/15-octave scale.
#[inline]
pub fn band_freq_bounds(i: usize) -> (f32, f32, f32) {
    let k = BAND_START_STEP as f64 + i as f64;
    let lo = 10.0_f64.powf((k - 0.5) / BANDS_PER_DECADE) as f32;
    let mid = 10.0_f64.powf(k / BANDS_PER_DECADE) as f32;
    let hi = 10.0_f64.powf((k + 0.5) / BANDS_PER_DECADE) as f32;
    (lo, mid, hi)
}

/// Returns `(lo_hz, mid_hz, hi_hz)` for Hi-Res raw-bin FFT column `i` (`0..HIRES_TOTAL`),
/// subdividing each IEC 61260 1/15-octave band into `HIRES_SUB` (`4`) log-uniform sub-columns.
#[inline]
pub fn hires_col_freq_bounds(i: usize) -> (f32, f32, f32) {
    let inv_sub = 1.0 / (HIRES_SUB as f64);
    let bc_lo = -0.5 + (i as f64) * inv_sub;
    let bc_mid = bc_lo + 0.5 * inv_sub;
    let bc_hi = bc_lo + inv_sub;
    let base = BAND_START_STEP as f64;
    let lo = 10.0_f64.powf((base + bc_lo) / BANDS_PER_DECADE) as f32;
    let mid = 10.0_f64.powf((base + bc_mid) / BANDS_PER_DECADE) as f32;
    let hi = 10.0_f64.powf((base + bc_hi) / BANDS_PER_DECADE) as f32;
    (lo, mid, hi)
}

/// Formats an arbitrary frequency in Hz cleanly for hover precision probes.
pub fn format_freq_hz(freq_hz: f32) -> String {
    if freq_hz >= 10_000.0 {
        format!("{:.1} kHz", freq_hz / 1000.0)
    } else if freq_hz >= 1000.0 {
        format!("{:.2} kHz", freq_hz / 1000.0)
    } else {
        format!("{} Hz", freq_hz.round() as u32)
    }
}

/// Spectrum display style for `SPLIT` view (persisted in `settings.json`, toggled via pill or `F`):
/// - `Bars`: 155 discrete IEC 61260 1/15-octave RTA bars with ballistic peak-hold caps
/// - `Fft`: 620-column raw-bin Hi-Res FFT contour curve (live only, zero peak-hold clutter)
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SplitSpectrumStyle {
    #[default]
    Bars,
    Fft,
}

impl SplitSpectrumStyle {
    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "fft" | "curve" | "hires" => Self::Fft,
            _ => Self::Bars,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bars => "bars",
            Self::Fft => "fft",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Bars => "BARS",
            Self::Fft => "FFT",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Bars => Self::Fft,
            Self::Fft => Self::Bars,
        }
    }

    #[inline]
    pub fn slide_pos(self) -> f32 {
        match self {
            Self::Bars => 0.0,
            Self::Fft => 1.0,
        }
    }
}

/// Continuous band-index coordinate (`0.0` = bar 0 center, `BAND_N - 1` = last bar center).
#[inline]
pub fn freq_to_band_coord(f: f32) -> f32 {
    ((f.max(1.0) as f64).log10() * BANDS_PER_DECADE - BAND_START_STEP as f64) as f32
}

/// Nearest discrete band index (`0..BAND_N`) whose passband contains frequency `f`.
#[inline]
pub fn freq_to_band_index(f: f32) -> usize {
    freq_to_band_coord(f)
        .round()
        .clamp(0.0, (BAND_N - 1) as f32) as usize
}

/// Two-tier studio warning / overload LED state:
/// - `Off`: normal headroom
/// - `Warn` (Amber): spectrum band or RMS level reached `>= -10 dB`
/// - `Clip` (Red): per-channel source flat-top (`>= 3` consecutive samples `>= 0.999`) or post-gain output overload (`> 1.0`)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClipLevel {
    Off,
    Warn,
    Clip,
}

/// Normalizes user/persisted analyzer floor dB to one of the three supported scale presets.
#[inline]
pub fn normalize_db_floor(db_floor: f32) -> f32 {
    if (db_floor - (-60.0)).abs() < 1.0 {
        -60.0
    } else if (db_floor - (-96.0)).abs() < 1.0 {
        -96.0
    } else {
        -72.0
    }
}

/// Zero-allocation static label lookup for standard spectrum dB axis ticks.
#[inline]
fn static_db_tick_label(db: i32) -> Option<&'static str> {
    match db {
        0 => Some("-00dB"),
        -10 => Some("-10dB"),
        -20 => Some("-20dB"),
        -30 => Some("-30dB"),
        -40 => Some("-40dB"),
        -50 => Some("-50dB"),
        -60 => Some("-60dB"),
        -70 => Some("-70dB"),
        -72 => Some("-72dB"),
        -80 => Some("-80dB"),
        -90 => Some("-90dB"),
        -96 => Some("-96dB"),
        _ => None,
    }
}

#[derive(Clone)]
pub struct SpectrumState {
    pub disp: [f32; BAND_N],
    pub peak: [f32; BAND_N],
    pub peak_hold: [f32; BAND_N],
    pub peak_vel: [f32; BAND_N],
    /// Live high-resolution raw-bin FFT spectrum (`HIRES_N = 620` standard `20 Hz..24 kHz`, plus
    /// `60` ultrasonic `24..48 kHz` active when `fft_sample_rate > 48_000`). Pure live ballistics
    /// (no peak hold) powering both `SPLIT (FFT)` and the fused `SPEC` view.
    pub hires_disp: [f32; HIRES_TOTAL],
    pub hi_res_active: bool,
    pub db_floor: f32,
    pub level_l: f32,
    pub level_r: f32,
    pub meter_db_l: f32,
    pub meter_db_r: f32,
    pub meter_peak_l: f32,
    pub meter_peak_r: f32,
    pub meter_peak_hold_l: f32,
    pub meter_peak_hold_r: f32,
    pub rms: f32,
    pub clip_level: ClipLevel,
    pub clip_hold: f32,
    pub has_content: bool,
    pub settled: bool,
}

impl SpectrumState {
    pub fn new(db_floor: f32) -> Self {
        let floor = normalize_db_floor(db_floor);
        Self {
            disp: [floor; BAND_N],
            peak: [floor; BAND_N],
            peak_hold: [0.0; BAND_N],
            peak_vel: [0.0; BAND_N],
            hires_disp: [floor; HIRES_TOTAL],
            hi_res_active: false,
            db_floor: floor,
            level_l: 0.0,
            level_r: 0.0,
            meter_db_l: floor,
            meter_db_r: floor,
            meter_peak_l: 0.0,
            meter_peak_r: 0.0,
            meter_peak_hold_l: 0.0,
            meter_peak_hold_r: 0.0,
            rms: 0.0,
            clip_level: ClipLevel::Off,
            clip_hold: 0.0,
            has_content: false,
            settled: true,
        }
    }

    #[inline]
    pub fn active_band_count(&self) -> usize {
        if self.hi_res_active {
            BAND_HIRES_N
        } else {
            BAND_N
        }
    }

    #[inline]
    pub fn active_hires_count(&self) -> usize {
        if self.hi_res_active {
            HIRES_TOTAL
        } else {
            HIRES_N
        }
    }

    pub fn set_db_floor(&mut self, floor: f32) {
        let floor = normalize_db_floor(floor);
        self.db_floor = floor;
        for i in 0..BAND_N {
            if self.disp[i] < floor {
                self.disp[i] = floor;
            }
            if self.peak[i] < floor {
                self.peak[i] = floor;
                self.peak_vel[i] = 0.0;
            }
        }
        for v in &mut self.hires_disp {
            if *v < floor {
                *v = floor;
            }
        }
        self.settled = false;
    }

    /// Advances standard 155-band RTA spectrum + 620/680-column raw-bin Hi-Res FFT spectrum.
    #[allow(clippy::too_many_arguments)]
    pub fn step_with_hires(
        &mut self,
        dt: f32,
        playing: bool,
        has_content: bool,
        target_bands: &[f32; BAND_N],
        target_hires: &[f32; HIRES_TOTAL],
        fft_sample_rate: u32,
        rms: f32,
        rms_l: f32,
        rms_r: f32,
        clipped: bool,
    ) {
        if fft_sample_rate > 0 {
            self.hi_res_active = fft_sample_rate > 48_000;
        } else if !has_content {
            self.hi_res_active = false;
        }
        self.step(
            dt,
            playing,
            has_content,
            target_bands,
            rms,
            rms_l,
            rms_r,
            clipped,
        );
        let dt_c = dt.clamp(0.001, 0.1);
        let floor = self.db_floor;
        // Snappy attack + brisk decay so harmonic needles lock cleanly to transients
        let k_atk = 1.0 - (1.0 - 0.96_f32).powf(dt_c * 60.0);
        let k_rel = 1.0 - (1.0 - 0.24_f32).powf(dt_c * 60.0);
        let has_sig = playing || rms > 1e-6;
        let active_len = self.active_hires_count();
        for i in 0..HIRES_TOTAL {
            let target = if has_sig && i < active_len {
                target_hires[i].clamp(floor, DB_CEIL)
            } else {
                floor
            };
            let k = if target > self.hires_disp[i] { k_atk } else { k_rel };
            self.hires_disp[i] += (target - self.hires_disp[i]) * k;
            if (!has_sig || i >= active_len) && self.hires_disp[i] < floor + 0.08 {
                self.hires_disp[i] = floor;
            }
            if self.hires_disp[i] > floor + 0.05 {
                self.settled = false;
            }
        }
    }

    /// Advances punchy display ballistics & gravity-accelerated peak-hold nodes from zero-phase
    /// multi-resolution FFT band dB values. Sets `settled = true` once fully decayed (0% CPU/GPU idle).
    #[allow(clippy::too_many_arguments)]
    pub fn step(
        &mut self,
        dt: f32,
        playing: bool,
        has_content: bool,
        target_bands: &[f32; BAND_N],
        rms: f32,
        rms_l: f32,
        rms_r: f32,
        clipped: bool,
    ) {
        let dt = dt.clamp(0.001, 0.1);
        let floor = self.db_floor;
        self.has_content = has_content;
        self.rms = if playing { rms } else { 0.0 };
        let eff_l = if playing { rms_l } else { 0.0 };
        let eff_r = if playing { rms_r } else { 0.0 };
        let rms_db = 20.0 * (self.rms + 1e-9).log10();
        let rms_db_l = 20.0 * (eff_l + 1e-9).log10();
        let rms_db_r = 20.0 * (eff_r + 1e-9).log10();

        if playing && clipped {
            // Crisp 120 ms pulse so single-sample 0 dBFS overs register clearly without lingering
            self.clip_hold = 0.12;
        } else if !playing {
            self.clip_hold = 0.0;
        } else if self.clip_hold > 0.0 {
            self.clip_hold = (self.clip_hold - dt).max(0.0);
        }
        let clipped_now = playing && self.clip_hold > 0.0;

        // Instant transient attack (explosive snap on kicks/snares) + brisk release to open clear
        // separation beneath the frozen peak-hold nodes.
        let k_atk = 1.0 - (1.0 - 0.97_f32).powf(dt * 60.0);
        let k_rel = 1.0 - (1.0 - 0.22_f32).powf(dt * 60.0);
        let k_ma = 1.0 - (1.0 - 0.90_f32).powf(dt * 60.0);
        let k_mr = 1.0 - (1.0 - 0.16_f32).powf(dt * 60.0);

        let has_signal = playing || rms > 1e-6 || rms_l > 1e-6 || rms_r > 1e-6;
        if has_signal {
            self.settled = false;
        }

        // Real-time stereo L/R RMS level meter smoothing with peak-hold ticks
        let step_meter = |cur_db: &mut f32,
                          cur_lvl: &mut f32,
                          cur_pk: &mut f32,
                          cur_hold: &mut f32,
                          target_db: f32| {
            let km = if target_db > *cur_db { k_ma } else { k_mr };
            *cur_db += (target_db - *cur_db) * km;
            if !has_signal && *cur_db < -60.0 {
                *cur_db = floor;
            }
            *cur_lvl = ((*cur_db + 54.0) / 54.0).clamp(0.0, 1.0);
            if *cur_lvl >= *cur_pk {
                *cur_pk = *cur_lvl;
                *cur_hold = 0.65;
            } else if *cur_hold > 0.0 {
                *cur_hold = (*cur_hold - dt).max(0.0);
            } else {
                *cur_pk = (*cur_pk - 0.55 * dt).max(*cur_lvl);
            }
        };

        step_meter(
            &mut self.meter_db_l,
            &mut self.level_l,
            &mut self.meter_peak_l,
            &mut self.meter_peak_hold_l,
            rms_db_l,
        );
        step_meter(
            &mut self.meter_db_r,
            &mut self.level_r,
            &mut self.meter_peak_r,
            &mut self.meter_peak_hold_r,
            rms_db_r,
        );

        let mut all_at_floor = !has_signal
            && self.level_l <= 0.001
            && self.level_r <= 0.001
            && self.meter_peak_l <= 0.001
            && self.meter_peak_r <= 0.001;
        let mut any_disp_above_warn = false;

        for i in 0..BAND_N {
            let target = if has_signal {
                target_bands[i].clamp(floor, DB_CEIL)
            } else {
                floor
            };
            let k = if target > self.disp[i] { k_atk } else { k_rel };
            self.disp[i] += (target - self.disp[i]) * k;
            if !has_signal && self.disp[i] < floor + 0.08 {
                self.disp[i] = floor;
            }
            if self.disp[i] >= -10.0 {
                any_disp_above_warn = true;
            }

            if self.disp[i] >= self.peak[i] {
                self.peak[i] = self.disp[i];
                self.peak_hold[i] = PEAK_HOLD_SECS;
                self.peak_vel[i] = 0.0;
            } else if self.peak_hold[i] > 0.0 {
                self.peak_hold[i] = (self.peak_hold[i] - dt).max(0.0);
            } else {
                self.peak_vel[i] =
                    (self.peak_vel[i] + PEAK_GRAVITY_DB_S2 * dt).min(PEAK_MAX_VEL_DB_S);
                let next_pk = self.peak[i] - self.peak_vel[i] * dt;
                if next_pk <= self.disp[i] {
                    self.peak[i] = self.disp[i];
                    self.peak_vel[i] = 0.0;
                } else {
                    self.peak[i] = next_pk;
                }
            }

            if all_at_floor && (self.disp[i] > floor + 0.05 || self.peak[i] > floor + 0.05) {
                all_at_floor = false;
            }
        }

        // Instantaneous >= -10 dB Amber warning (lights immediately above -10 dB, clears immediately below)
        let warn_now = playing && (rms_db >= -10.0 || any_disp_above_warn);
        self.clip_level = if clipped_now {
            ClipLevel::Clip
        } else if warn_now {
            ClipLevel::Warn
        } else {
            ClipLevel::Off
        };

        if all_at_floor {
            self.level_l = 0.0;
            self.level_r = 0.0;
            self.meter_peak_l = 0.0;
            self.meter_peak_r = 0.0;
            self.settled = true;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FreqGridMark {
    pub freq_hz: f32,
    pub band_idx: usize,
    pub label: Option<&'static str>,
    pub major: bool,
}

pub fn freq_grid() -> &'static [FreqGridMark] {
    static GRID: std::sync::OnceLock<Vec<FreqGridMark>> = std::sync::OnceLock::new();
    GRID.get_or_init(|| {
        let mut out = Vec::new();
        for dec in 1..=4 {
            let base = 10.0_f32.powi(dec);
            for m in 1..=9 {
                let f = m as f32 * base;
                if !(F_MIN..=F_MAX).contains(&f) {
                    continue;
                }
                let label = match (dec, m) {
                    (1, 2) => Some("20"),
                    (1, 5) => Some("50"),
                    (2, 1) => Some("100"),
                    (2, 2) => Some("200"),
                    (2, 5) => Some("500"),
                    (3, 1) => Some("1K"),
                    (3, 2) => Some("2K"),
                    (3, 5) => Some("5K"),
                    (4, 1) => Some("10K"),
                    (4, 2) => Some("20K"),
                    _ => None,
                };
                out.push(FreqGridMark {
                    freq_hz: f,
                    band_idx: freq_to_band_index(f),
                    label,
                    major: m == 1,
                });
            }
        }
        out
    })
}

/// Exact continuous edge-to-edge bar geometry for `count` uniform bars spanning `[x0, x0 + span_w]`.
/// Rendered through `window.paint_path()` (gpui-fast's Slug analytical GPU subpixel coverage shader)
/// rather than `paint_quad()` (which hard-snaps every edge to integer device pixels), yielding both
/// 100% smooth 1px-by-1px window resizing AND mathematically uniform spacing with zero Moiré gaps.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmoothBarGrid {
    pub x0: f32,
    pub step: f32,
    pub bw: f32,
    pub gap: f32,
    pub count: usize,
}

impl SmoothBarGrid {
    /// Exact subpixel horizontal center of bar `i`.
    #[inline]
    pub fn bar_center_x(&self, i: usize) -> f32 {
        self.x0 + i as f32 * self.step + self.bw * 0.5
    }
}

pub fn compute_smooth_bar_grid(
    x0: f32,
    span_w: f32,
    count: usize,
    gap_ratio: f32,
) -> Option<SmoothBarGrid> {
    if count == 0 || span_w <= 4.0 {
        return None;
    }
    let ratio = gap_ratio.clamp(0.05, 0.45);
    // Exact edge-to-edge equation: count * bw + (count - 1) * gap = span_w
    // => (count - ratio) * step = span_w
    let step = span_w / (count as f32 - ratio).max(1.0);
    let gap = step * ratio;
    let bw = (step - gap).max(0.5);
    Some(SmoothBarGrid {
        x0,
        step,
        bw,
        gap,
        count,
    })
}

#[inline]
fn push_rect(pb: &mut PathBuilder, x: f32, y: f32, w: f32, h: f32) {
    pb.move_to(point(px(x), px(y)));
    pb.line_to(point(px(x + w), px(y)));
    pb.line_to(point(px(x + w), px(y + h)));
    pb.line_to(point(px(x), px(y + h)));
    pb.close();
}

pub fn format_probe_freq(band_idx: usize) -> String {
    if band_idx < BAND_N {
        if let Some(mark) = freq_grid()
            .iter()
            .find(|m| m.band_idx == band_idx && m.label.is_some())
        {
            return if mark.freq_hz >= 1000.0 {
                let khz = mark.freq_hz / 1000.0;
                if khz >= 10.0 {
                    format!("{khz:.1} kHz")
                } else {
                    format!("{khz:.2} kHz")
                }
            } else {
                format!("{} Hz", mark.freq_hz.round() as u32)
            };
        }
    }
    let (_, mid_hz, _) = band_freq_bounds(band_idx);
    format_freq_hz(mid_hz)
}

/// Computes Fritsch-Carlson monotone cubic Hermite tangents directly into `out` (zero temporary
/// heap allocations). Guarantees exact point interpolation with zero overshoot or peak-shaving
/// at sharp local extrema (`out[i] = 0` at every peak and valley).
///
/// When `vertical == false`, treats `x` as strictly increasing (`dy/dx`); when `vertical == true`,
/// treats `y` as strictly increasing (`dx/dy`).
pub(crate) fn compute_monotone_tangents_into(pts: &[(f32, f32)], vertical: bool, out: &mut [f32]) {
    let n = pts.len();
    debug_assert!(out.len() >= n);
    if n < 2 {
        for v in out.iter_mut().take(n) {
            *v = 0.0;
        }
        return;
    }

    let secant = |a: (f32, f32), b: (f32, f32)| -> f32 {
        let (dx, dy) = if vertical {
            (b.1 - a.1, b.0 - a.0)
        } else {
            (b.0 - a.0, b.1 - a.1)
        };
        if dx.abs() > 1e-5 { dy / dx } else { 0.0 }
    };

    let mut prev_s = secant(pts[0], pts[1]);
    out[0] = prev_s;
    for i in 1..n - 1 {
        let next_s = secant(pts[i], pts[i + 1]);
        out[i] = if prev_s * next_s > 0.0 {
            (2.0 * prev_s * next_s) / (prev_s + next_s)
        } else {
            // Exact local extremum (peak or valley): horizontal tangent -> zero overshoot!
            0.0
        };
        prev_s = next_s;
    }
    out[n - 1] = prev_s;

    // Fritsch-Carlson overshoot clamp (`alpha^2 + beta^2 <= 9`)
    for i in 0..n - 1 {
        let s = secant(pts[i], pts[i + 1]);
        if s.abs() < 1e-6 {
            out[i] = 0.0;
            out[i + 1] = 0.0;
        } else {
            let a = out[i] / s;
            let b = out[i + 1] / s;
            let r2 = a * a + b * b;
            if r2 > 9.0 {
                let tau = 3.0 / r2.sqrt();
                out[i] = tau * a * s;
                out[i + 1] = tau * b * s;
            }
        }
    }
}

/// Traces an exact-interpolating monotone cubic Hermite curve using precomputed `tangents`
/// (allowing a curve's fill and stroke passes to share one tangent pass with zero extra math).
pub(crate) fn trace_exact_curve_with_tangents(
    pb: &mut PathBuilder,
    pts: &[(f32, f32)],
    tangents: &[f32],
    smooth: Option<&[f32]>,
    default_smooth: f32,
    vertical: bool,
    move_first: bool,
) {
    let n = pts.len();
    if n == 0 {
        return;
    }
    if move_first {
        pb.move_to(point(px(pts[0].0), px(pts[0].1)));
    } else {
        pb.line_to(point(px(pts[0].0), px(pts[0].1)));
    }
    if n == 1 {
        return;
    }
    if n == 2 {
        pb.line_to(point(px(pts[1].0), px(pts[1].1)));
        return;
    }

    for i in 0..n - 1 {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[i + 1];
        let k = smooth
            .and_then(|s| s.get(i).zip(s.get(i + 1)).map(|(a, b)| 0.5 * (a + b)))
            .unwrap_or(default_smooth)
            .clamp(0.0, 1.0);
        let (c1x, c1y, c2x, c2y) = if vertical {
            let h = ((y1 - y0) / 3.0) * k;
            (x0 + tangents[i] * h, y0 + h, x1 - tangents[i + 1] * h, y1 - h)
        } else {
            let h = ((x1 - x0) / 3.0) * k;
            (x0 + h, y0 + tangents[i] * h, x1 - h, y1 - tangents[i + 1] * h)
        };
        pb.cubic_bezier_to(
            point(px(x1), px(y1)),
            point(px(c1x), px(c1y)),
            point(px(c2x), px(c2y)),
        );
    }
}

/// DPI-aware ultra-fine hairline width (logical px) for continuous raw-bin FFT contour curves
/// (~0.75 physical px on HiDPI, 0.58 px at 100% scale) so dense high-frequency harmonic needle
/// forests stay laser-sharp without visual line bloat.
#[inline]
pub(crate) fn fft_hairline_px(scale: f32) -> f32 {
    (0.75 / scale.max(1.0)).clamp(0.42, 0.58)
}

/// Renders the `SPLIT` spectrum canvas with smooth animated crossfade (`style_blend` in `0.0..=1.0`):
/// - `0.0` (`Bars`): 155 ISO 1/15-octave GPU subpixel-anti-aliased spectrum bars with discrete
///   peak-hold caps and bar-aligned hover probe.
/// - `1.0` (`Fft`): 620-column raw-bin Hi-Res FFT contour curve (FabFilter Pro-Q / Voxengo SPAN
///   aesthetic — silky bass slope, razor-sharp mid/high harmonic spires, pure live contour with
///   zero peak-hold clutter, translucent silhouette fill, and raw-bin hover probe).
/// - Intermediate values crossfade both representations smoothly with zero steady-state overhead.
pub fn render_spectrum_canvas(
    state: Arc<SpectrumState>,
    style_blend: f32,
    hover_pos: Option<Point<Pixels>>,
    lang: Lang,
    pal: Palette,
) -> impl IntoElement {
    let db_floor = state.db_floor;
    let blend = style_blend.clamp(0.0, 1.0);

    canvas(
        move |bounds, _window, _cx| bounds,
        move |bounds, _, window, cx| {
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            if w <= 24.0 || h <= 24.0 {
                return;
            }

            let d = pal_darkness(pal);
            let scale = window.scale_factor();
            let pad_top = 14.0_f32;
            let pad_right = 56.0_f32;
            let pad_bottom = 26.0_f32;
            let pad_left = 10.0_f32;

            let ox: f32 = bounds.origin.x.into();
            let oy: f32 = bounds.origin.y.into();
            let area_w = (w - pad_left - pad_right).max(10.0);
            let area_h = (h - pad_top - pad_bottom).max(10.0);
            let x0 = ox + pad_left;
            let y0 = oy + pad_top;
            let base_y = y0 + area_h;

            let Some(grid) = compute_smooth_bar_grid(x0, area_w, BAND_N, 0.24) else {
                return;
            };

            let db_to_y = |db: f32| -> f32 {
                let t = ((db - db_floor) / (DB_CEIL - db_floor)).clamp(0.0, 1.0);
                y0 + (1.0 - t) * area_h
            };

            let font = mono_canvas_font(window, FontWeight::NORMAL);
            let axis_font_size = px(10.0);
            let axis_color = pal.muted;

            // 1. Vertical logarithmic frequency grid + ticks + labels, each centered cleanly on
            //    its exact IEC 61260 bar center (`grid.bar_center_x(mark.band_idx)`).
            let line_w_phys = scale.round().max(1.0);
            let line_w = line_w_phys / scale;
            for mark in freq_grid() {
                let cx_bar = grid.bar_center_x(mark.band_idx);
                let gx = (cx_bar * scale - line_w_phys * 0.5).round() / scale;
                window.paint_quad(fill(
                    Bounds::new(point(px(gx), px(y0)), size(px(line_w), px(area_h + 4.0))),
                    if mark.major { pal.grid_major } else { pal.grid },
                ));
                if let Some(lbl) = mark.label {
                    let run = TextRun {
                        len: lbl.len(),
                        font: font.clone(),
                        color: axis_color,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let shaped =
                        window
                            .text_system()
                            .shape_line(lbl.into(), axis_font_size, &[run], None);
                    let tw: f32 = shaped.width.into();
                    let tx = (cx_bar - tw * 0.5).clamp(ox + 2.0, x0 + area_w - tw + 8.0);
                    let _ = shaped.paint(
                        point(px(tx), px(base_y + 7.0)),
                        px(12.0),
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                }
            }

            // 2. Horizontal dB grid + right-side labels
            let db_step = if area_h < 130.0 && db_floor <= -90.0 {
                20
            } else {
                10
            };
            let mut db = 0_i32;
            while (db as f32) > db_floor + 5.0 {
                let gy = (db_to_y(db as f32) * scale).floor() / scale;
                window.paint_quad(fill(
                    Bounds::new(point(px(x0), px(gy)), size(px(area_w + 4.0), px(1.0))),
                    if db == 0 { pal.grid_major } else { pal.grid },
                ));
                let txt: SharedString = match static_db_tick_label(db) {
                    Some(s) => s.into(),
                    None => format!("{db}dB").into(),
                };
                let run = TextRun {
                    len: txt.len(),
                    font: font.clone(),
                    color: axis_color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let shaped =
                    window
                        .text_system()
                        .shape_line(txt, axis_font_size, &[run], None);
                let _ = shaped.paint(
                    point(px(x0 + area_w + 10.0), px(gy - 6.0)),
                    px(12.0),
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
                db -= db_step;
            }
            // Floor baseline
            let gy = (base_y * scale).floor() / scale;
            window.paint_quad(fill(
                Bounds::new(point(px(x0), px(gy)), size(px(area_w + 4.0), px(1.0))),
                pal.grid_major,
            ));
            let floor_db_i = db_floor as i32;
            let floor_txt: SharedString = match static_db_tick_label(floor_db_i) {
                Some(s) => s.into(),
                None => format!("{floor_db_i}dB").into(),
            };
            let run = TextRun {
                len: floor_txt.len(),
                font: font.clone(),
                color: axis_color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped =
                window
                    .text_system()
                    .shape_line(floor_txt, axis_font_size, &[run], None);
            let _ = shaped.paint(
                point(px(x0 + area_w + 10.0), px(gy - 6.0)),
                px(12.0),
                TextAlign::Left,
                None,
                window,
                cx,
            );

            let base_y_snap = (base_y * scale).round() / scale;
            let cap_h = 2.0_f32;
            let hires_col_x = |i: usize| -> f32 {
                let bc = -0.5 + (i as f32 + 0.5) / (HIRES_SUB as f32);
                (grid.x0 + bc * grid.step + grid.bw * 0.5).clamp(x0, x0 + area_w)
            };

            let bars_vis = (1.0 - blend).clamp(0.0, 1.0);
            let fft_vis = blend;

            if bars_vis > 0.002 {
                let mut any_peak = false;
                let mut max_disp_db = db_floor;
                for i in 0..BAND_N {
                    if state.peak[i] > db_floor + 0.1 {
                        any_peak = true;
                    }
                    if state.disp[i] > max_disp_db {
                        max_disp_db = state.disp[i];
                    }
                }

                // 3. Subtle translucent peak envelope fill between live bar tops and frozen peaks
                if any_peak {
                    let mut env = PathBuilder::fill();
                    env.move_to(point(px(x0), px(db_to_y(state.disp[0]))));
                    for i in 0..BAND_N {
                        env.line_to(point(px(grid.bar_center_x(i)), px(db_to_y(state.disp[i]))));
                    }
                    env.line_to(point(px(x0 + area_w), px(db_to_y(state.disp[BAND_N - 1]))));
                    env.line_to(point(px(x0 + area_w), px(db_to_y(state.peak[BAND_N - 1]))));
                    for i in (0..BAND_N).rev() {
                        env.line_to(point(px(grid.bar_center_x(i)), px(db_to_y(state.peak[i]))));
                    }
                    env.line_to(point(px(x0), px(db_to_y(state.peak[0]))));
                    env.close();
                    if let Ok(path) = env.build() {
                        window.paint_path(
                            path,
                            pal.accent.alpha(lerp_f32(0.09, 0.10, d) * bars_vis),
                        );
                    }
                }

                // 4. All spectrum bars batched into ONE GPU Slug subpixel-AA path!
                //    Exact floating-point width & spacing -> smooth resize + zero Moiré gaps.
                let mut bars_pb = PathBuilder::fill();
                for i in 0..BAND_N {
                    let by = db_to_y(state.disp[i]);
                    let bh = (base_y_snap - by).max(2.0);
                    let bx = grid.x0 + i as f32 * grid.step;
                    push_rect(&mut bars_pb, bx, base_y_snap - bh, grid.bw, bh);
                }
                if let Ok(path) = bars_pb.build() {
                    let max_norm =
                        ((max_disp_db - db_floor) / (DB_CEIL - db_floor)).clamp(0.0, 1.0);
                    let top_bright = lerp_color(pal.accent, rgb(0xa8fbff).into(), d);
                    let bar_top = if max_norm > 0.65 {
                        let t = ((max_norm - 0.65) / 0.35).clamp(0.0, 1.0) * d;
                        lerp_color(pal.accent, top_bright, t)
                    } else {
                        pal.accent
                    }
                    .alpha(bars_vis);
                    let bar_bot = pal.accent_dim.alpha(lerp_f32(0.55, 0.45, d) * bars_vis);
                    let bar_grad = linear_gradient(
                        180.0,
                        linear_color_stop(bar_top, 0.0),
                        linear_color_stop(bar_bot, 1.0),
                    );
                    window.paint_path(path, bar_grad);
                }

                // 5. All discrete peak-hold caps batched by state with matching exact subpixel X
                if any_peak {
                    let mut hold_cool = PathBuilder::fill();
                    let mut fall_cool = PathBuilder::fill();
                    let mut hold_hot = PathBuilder::fill();
                    let mut fall_hot = PathBuilder::fill();
                    let mut n_hc = 0_usize;
                    let mut n_fc = 0_usize;
                    let mut n_hh = 0_usize;
                    let mut n_fh = 0_usize;

                    for i in 0..BAND_N {
                        let pk_db = state.peak[i];
                        if pk_db <= db_floor + 0.25 {
                            continue;
                        }
                        let py = db_to_y(pk_db);
                        if py >= base_y - 2.0 {
                            continue;
                        }
                        let bx = grid.x0 + i as f32 * grid.step;
                        let py_snap = ((py * scale).round().max(y0 * scale)) / scale;
                        let is_holding = state.peak_hold[i] > 0.001;
                        let norm = ((pk_db - db_floor) / (DB_CEIL - db_floor)).clamp(0.0, 1.0);
                        let is_hot = norm > 0.80;

                        match (is_holding, is_hot) {
                            (true, true) => {
                                push_rect(&mut hold_hot, bx, py_snap, grid.bw, cap_h);
                                n_hh += 1;
                            }
                            (false, true) => {
                                push_rect(&mut fall_hot, bx, py_snap, grid.bw, cap_h);
                                n_fh += 1;
                            }
                            (true, false) => {
                                push_rect(&mut hold_cool, bx, py_snap, grid.bw, cap_h);
                                n_hc += 1;
                            }
                            (false, false) => {
                                push_rect(&mut fall_cool, bx, py_snap, grid.bw, cap_h);
                                n_fc += 1;
                            }
                        }
                    }

                    let cool_base = lerp_color(pal.amber, rgb(0xe8fcff).into(), d);
                    if n_fc > 0 {
                        if let Ok(path) = fall_cool.build() {
                            window.paint_path(
                                path,
                                cool_base.alpha(lerp_f32(0.64, 0.66, d) * bars_vis),
                            );
                        }
                    }
                    if n_hc > 0 {
                        if let Ok(path) = hold_cool.build() {
                            window.paint_path(
                                path,
                                cool_base.alpha(lerp_f32(0.90, 0.94, d) * bars_vis),
                            );
                        }
                    }
                    if n_fh > 0 {
                        if let Ok(path) = fall_hot.build() {
                            window.paint_path(
                                path,
                                pal.amber.alpha(lerp_f32(0.68, 0.74, d) * bars_vis),
                            );
                        }
                    }
                    if n_hh > 0 {
                        if let Ok(path) = hold_hot.build() {
                            window.paint_path(
                                path,
                                pal.amber.alpha(lerp_f32(0.92, 0.96, d) * bars_vis),
                            );
                        }
                    }
                }
            }

            if fft_vis > 0.002 {
                // Pure live 620-column raw-bin FFT contour curve (no peak-hold ghost envelope)
                let mut max_hi_db = db_floor;
                for i in 0..HIRES_N {
                    if state.hires_disp[i] > max_hi_db {
                        max_hi_db = state.hires_disp[i];
                    }
                }
                let max_norm =
                    ((max_hi_db - db_floor) / (DB_CEIL - db_floor)).clamp(0.0, 1.0);
                let stroke_base = lerp_color(pal.accent, rgb(0xbbf6fc).into(), d * 0.55);
                let stroke_col = if max_norm > 0.72 {
                    let t = ((max_norm - 0.72) / 0.28).clamp(0.0, 1.0) * d;
                    lerp_color(stroke_base, rgb(0xe4fcff).into(), t * 0.65)
                } else {
                    stroke_base
                }
                .alpha(lerp_f32(0.88, 0.86, d) * fft_vis);

                let first_y = db_to_y(state.hires_disp[0]).clamp(y0, base_y_snap);
                let last_y = db_to_y(state.hires_disp[HIRES_N - 1]).clamp(y0, base_y_snap);

                // 3. Airy translucent silhouette fill beneath raw-bin contour (grid stays crisp)
                let mut fill_pb = PathBuilder::fill();
                fill_pb.move_to(point(px(x0), px(base_y_snap)));
                fill_pb.line_to(point(px(x0), px(first_y)));
                for i in 0..HIRES_N {
                    let cx_i = hires_col_x(i);
                    let cy_i = db_to_y(state.hires_disp[i]).clamp(y0, base_y_snap);
                    fill_pb.line_to(point(px(cx_i), px(cy_i)));
                }
                fill_pb.line_to(point(px(x0 + area_w), px(last_y)));
                fill_pb.line_to(point(px(x0 + area_w), px(base_y_snap)));
                fill_pb.close();
                if let Ok(path) = fill_pb.build() {
                    let fill_top = lerp_color(pal.accent, rgb(0x7eeaf4).into(), d * 0.35)
                        .alpha(lerp_f32(0.24, 0.23, d) * fft_vis);
                    let fill_bot = pal.accent_dim.alpha(lerp_f32(0.025, 0.03, d) * fft_vis);
                    let fill_grad = linear_gradient(
                        180.0,
                        linear_color_stop(fill_top, 0.0),
                        linear_color_stop(fill_bot, 1.0),
                    );
                    window.paint_path(path, fill_grad);
                }

                // 4. Ultra-fine DPI-aware hairline contour preserving every harmonic needle
                let mut line_pb = PathBuilder::stroke(px(fft_hairline_px(scale)));
                line_pb.move_to(point(px(x0), px(first_y)));
                for i in 0..HIRES_N {
                    let cx_i = hires_col_x(i);
                    let cy_i = db_to_y(state.hires_disp[i]).clamp(y0, base_y_snap);
                    line_pb.line_to(point(px(cx_i), px(cy_i)));
                }
                line_pb.line_to(point(px(x0 + area_w), px(last_y)));
                if let Ok(path) = line_pb.build() {
                    window.paint_path(path, stroke_col);
                }
            }

            // 6. Idle watermark when no track is loaded
            if !state.has_content {
                let txt = lang.awaiting_signal_watermark();
                let run = TextRun {
                    len: txt.len(),
                    font: font.clone(),
                    color: pal.muted.alpha(0.65),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let shaped = window
                    .text_system()
                    .shape_line(txt.into(), px(12.0), &[run], None);
                let tw: f32 = shaped.width.into();
                let cx_pos = grid.bar_center_x(freq_to_band_index(1000.0)) - tw * 0.5;
                let cy_pos = y0 + area_h * 0.5 - 7.0;
                let _ = shaped.paint(
                    point(px(cx_pos.clamp(x0 + 8.0, x0 + area_w - tw - 8.0)), px(cy_pos)),
                    px(16.0),
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }

            // 7. Non-intrusive studio hover crosshair + live frequency/dB probe
            if let Some(hp) = hover_pos {
                let mx: f32 = hp.x.into();
                let my: f32 = hp.y.into();
                if mx >= x0 - 4.0
                    && mx <= x0 + area_w + 4.0
                    && my >= y0 - 4.0
                    && my <= base_y + 4.0
                {
                    let probe_style = if blend >= 0.5 {
                        SplitSpectrumStyle::Fft
                    } else {
                        SplitSpectrumStyle::Bars
                    };
                    let (probe_x, probe_y, readout) = match probe_style {
                        SplitSpectrumStyle::Bars => {
                            let band_idx = (((mx - x0) / grid.step).floor() as isize)
                                .clamp(0, (BAND_N - 1) as isize) as usize;
                            let cx_bar = grid.bar_center_x(band_idx);
                            let bx = grid.x0 + band_idx as f32 * grid.step;
                            window.paint_quad(fill(
                                Bounds::new(point(px(bx), px(y0)), size(px(grid.bw), px(area_h))),
                                pal.accent.alpha(lerp_f32(0.11, 0.14, d)),
                            ));
                            let disp_db = state.disp[band_idx];
                            let pk_db = state.peak[band_idx];
                            let freq_str = format_probe_freq(band_idx);
                            let txt = if pk_db > disp_db + 0.45 && pk_db > db_floor + 0.25 {
                                format!("{freq_str}  ·  {disp_db:.1} dB  ·  PK {pk_db:.1} dB")
                            } else {
                                format!("{freq_str}  ·  {disp_db:.1} dB")
                            };
                            (cx_bar, db_to_y(disp_db).clamp(y0, base_y), txt)
                        }
                        SplitSpectrumStyle::Fft => {
                            let bc = (mx - grid.x0 - grid.bw * 0.5) / grid.step;
                            let hi_idx = (((bc + 0.5) * HIRES_SUB as f32).floor() as isize)
                                .clamp(0, (HIRES_N - 1) as isize) as usize;
                            let cx_hi = hires_col_x(hi_idx);
                            let disp_db = state.hires_disp[hi_idx];
                            let (_, mid_hz, _) = hires_col_freq_bounds(hi_idx);
                            let txt = format!("{}  ·  {disp_db:.1} dB", format_freq_hz(mid_hz));
                            (cx_hi, db_to_y(disp_db).clamp(y0, base_y), txt)
                        }
                    };

                    let gx = (probe_x * scale - line_w_phys * 0.5).round() / scale;
                    window.paint_quad(fill(
                        Bounds::new(point(px(gx), px(y0)), size(px(line_w), px(area_h))),
                        pal.accent.alpha(lerp_f32(0.50, 0.62, d)),
                    ));
                    // Crisp marker dot on the inspected crest
                    window.paint_quad(PaintQuad {
                        bounds: Bounds::new(
                            point(px(probe_x - 2.5), px(probe_y - 2.5)),
                            size(px(5.0), px(5.0)),
                        ),
                        corner_radii: Corners::all(px(2.5)),
                        background: lerp_color(pal.accent, Hsla::white(), lerp_f32(0.20, 0.55, d))
                            .into(),
                        border_widths: Edges::default(),
                        border_color: transparent_black(),
                        border_style: BorderStyle::Solid,
                    });

                    let mut pfont = font.clone();
                    pfont.weight = FontWeight::BOLD;
                    let run = TextRun {
                        len: readout.len(),
                        font: pfont,
                        color: pal.text,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let shaped =
                        window
                            .text_system()
                            .shape_line(readout.into(), px(10.5), &[run], None);
                    let tw: f32 = shaped.width.into();
                    let pill_w = tw + 14.0;
                    let pill_h = 20.0_f32;
                    let prefer_right = probe_x + 10.0;
                    let pill_x = if prefer_right + pill_w <= x0 + area_w - 2.0 {
                        prefer_right
                    } else {
                        (probe_x - pill_w - 10.0).max(x0 + 2.0)
                    };
                    // Avoid colliding with the top-right `BARS / FFT` micro-chip inside the plot
                    let pill_y = if pill_x + pill_w > x0 + area_w - 94.0 {
                        y0 + 29.0
                    } else {
                        y0 + 4.0
                    };

                    window.paint_quad(PaintQuad {
                        bounds: Bounds::new(
                            point(px(pill_x), px(pill_y)),
                            size(px(pill_w), px(pill_h)),
                        ),
                        corner_radii: Corners::all(px(4.5)),
                        background: pal.panel.alpha(lerp_f32(0.95, 0.93, d)).into(),
                        border_widths: Edges::all(px(1.0)),
                        border_color: pal.accent.alpha(lerp_f32(0.42, 0.52, d)),
                        border_style: BorderStyle::Solid,
                    });
                    let _ = shaped.paint(
                        point(px(pill_x + 7.0), px(pill_y + 3.5)),
                        px(13.0),
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                }
            }
        },
    )
    .size_full()
}

/// Full-window ambient 155-bar spectrum (live energy only, no peak-hold caps) rendered on the base
/// window layer behind frosted cards using ONE Slug subpixel-AA `paint_path` call so resizing is
/// 100% continuous with zero Moiré gaps.
pub fn render_window_bg_bars(state: Arc<SpectrumState>, pal: Palette) -> impl IntoElement {
    canvas(
        move |bounds, _window, _cx| bounds,
        move |bounds, _, window, _cx| {
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            if w <= 32.0 || h <= 48.0 {
                return;
            }
            let ox: f32 = bounds.origin.x.into();
            let oy: f32 = bounds.origin.y.into();
            let pad_x = 6.0_f32;
            let Some(grid) = compute_smooth_bar_grid(ox + pad_x, w - pad_x * 2.0, BAND_N, 0.25)
            else {
                return;
            };

            let db_floor = state.db_floor;
            let base_y = oy + h;
            let max_h = (h * 0.78).max(16.0);

            let mut heights = [0.0_f32; BAND_N];
            let mut max_norm = 0.0_f32;
            let mut any_bar = false;

            for i in 0..BAND_N {
                let norm = ((state.disp[i] - db_floor) / (DB_CEIL - db_floor)).clamp(0.0, 1.0);
                if norm <= 0.004 {
                    continue;
                }
                any_bar = true;
                if norm > max_norm {
                    max_norm = norm;
                }
                heights[i] = (norm.powf(1.08) * max_h).max(1.0);
            }

            if !any_bar {
                return;
            }

            // 1. Soft frosted diffusion aura behind the bars so translucent cards read as frosted ice
            //    glass rather than sharp stripes (computes 9-tap smoothing ONLY at sampled vertices).
            let smooth_at = |i: usize| -> f32 {
                let mut sum = 0.0_f32;
                let mut wsum = 0.0_f32;
                let lo = i.saturating_sub(4);
                let hi = (i + 4).min(BAND_N - 1);
                for (j, &hj) in heights.iter().enumerate().take(hi + 1).skip(lo) {
                    let wt = 5.0 - (j as f32 - i as f32).abs();
                    sum += hj * wt;
                    wsum += wt;
                }
                if wsum > 0.0 { sum / wsum } else { 0.0 }
            };
            let mut halo = PathBuilder::fill();
            halo.move_to(point(px(ox), px(base_y)));
            halo.line_to(point(px(ox), px((base_y - smooth_at(0) * 1.12).max(oy))));
            for i in (0..BAND_N).step_by(2) {
                let cx_i = grid.x0 + i as f32 * grid.step + grid.bw * 0.5;
                let hy = (base_y - smooth_at(i) * 1.12).max(oy);
                halo.line_to(point(px(cx_i), px(hy)));
            }
            let last_hy = (base_y - smooth_at(BAND_N - 1) * 1.12).max(oy);
            halo.line_to(point(px(ox + w), px(last_hy)));
            halo.line_to(point(px(ox + w), px(base_y)));
            halo.close();
            let d = pal_darkness(pal);
            if let Ok(halo_path) = halo.build() {
                let halo_top_a = lerp_f32(0.11, 0.14, d) * (0.40 + 0.60 * max_norm);
                let halo_grad = linear_gradient(
                    180.0,
                    linear_color_stop(pal.accent.alpha(halo_top_a), 0.0),
                    linear_color_stop(pal.accent_dim.alpha(0.01), 1.0),
                );
                window.paint_path(halo_path, halo_grad);
            }

            // 2. Softened ambient bar background layer batched into ONE Slug subpixel-AA GPU path
            let mut pb = PathBuilder::fill();
            for i in 0..BAND_N {
                let bh = heights[i];
                if bh <= 0.0 {
                    continue;
                }
                let bx = grid.x0 + i as f32 * grid.step;
                push_rect(&mut pb, bx, base_y - bh, grid.bw, bh);
            }

            if let Ok(path) = pb.build() {
                let top_alpha_max = lerp_f32(0.20, 0.25, d);
                let bot_alpha = lerp_f32(0.025, 0.03, d);
                let bright_tip = lerp_color(pal.accent, rgb(0x88f4fa).into(), d);
                let top_col = if max_norm > 0.70 {
                    let t = ((max_norm - 0.70) / 0.30).clamp(0.0, 1.0) * d;
                    lerp_color(pal.accent, bright_tip, t)
                        .alpha(top_alpha_max * (0.45 + 0.55 * max_norm))
                } else {
                    pal.accent.alpha(top_alpha_max * (0.45 + 0.55 * max_norm))
                };
                let bar_grad = linear_gradient(
                    180.0,
                    linear_color_stop(top_col, 0.0),
                    linear_color_stop(pal.accent_dim.alpha(bot_alpha), 1.0),
                );
                window.paint_path(path, bar_grad);
            }
        },
    )
    .size_full()
}

#[cfg(test)]
mod tests {
    use super::{
        BAND_HIRES_N, BAND_N, ClipLevel, HIRES_N, HIRES_SUB, HIRES_TOTAL, PEAK_HOLD_SECS,
        SpectrumState, SplitSpectrumStyle, band_freq_bounds, compute_monotone_tangents_into,
        compute_smooth_bar_grid, freq_grid, hires_col_freq_bounds,
    };

    #[test]
    fn monotone_hermite_preserves_exact_extrema() {
        // Sharp isolated spike [0, 0, 20, 0, 0]: local peak & valley tangents must be strictly 0
        // so the interpolating cubic Bezier passes verbatim through y = 20 with zero overshoot.
        let pts = [(0.0_f32, 0.0), (1.0, 0.0), (2.0, 20.0), (3.0, 0.0), (4.0, 0.0)];
        let mut m = [0.0_f32; 5];
        compute_monotone_tangents_into(&pts, false, &mut m);
        assert_eq!(m[1], 0.0);
        assert_eq!(m[2], 0.0, "peak tangent must be zero to prevent overshoot");
        assert_eq!(m[3], 0.0);

        // Monotonic step must produce positive bounded tangents
        let pts_mono = [(0.0_f32, 0.0), (1.0, 2.0), (2.0, 12.0), (3.0, 14.0), (4.0, 14.0)];
        let mut m_mono = [0.0_f32; 5];
        compute_monotone_tangents_into(&pts_mono, false, &mut m_mono);
        assert!(m_mono[1] > 0.0 && m_mono[2] > 0.0);
        assert_eq!(m_mono[3], 0.0);
    }

    #[test]
    fn hires_subdivision_locks_exact_band_boundaries_and_style_roundtrips() {
        assert_eq!(HIRES_N, BAND_N * HIRES_SUB);
        assert_eq!(HIRES_TOTAL, BAND_HIRES_N * HIRES_SUB);
        let (b0_lo, _, _) = band_freq_bounds(0);
        let (h0_lo, _, _) = hires_col_freq_bounds(0);
        assert!((b0_lo - h0_lo).abs() < 1e-3);

        let (_, _, b_last_hi) = band_freq_bounds(BAND_N - 1);
        let (_, _, h_last_hi) = hires_col_freq_bounds(HIRES_N - 1);
        assert!((b_last_hi - h_last_hi).abs() / b_last_hi < 1e-5);

        let (_, _, b_hi_last) = band_freq_bounds(BAND_HIRES_N - 1);
        let (_, _, h_hi_last) = hires_col_freq_bounds(HIRES_TOTAL - 1);
        assert!((b_hi_last - h_hi_last).abs() / b_hi_last < 1e-5);

        assert_eq!(SplitSpectrumStyle::from_str("bars"), SplitSpectrumStyle::Bars);
        assert_eq!(SplitSpectrumStyle::from_str("fft"), SplitSpectrumStyle::Fft);
        assert_eq!(SplitSpectrumStyle::from_str("unknown"), SplitSpectrumStyle::Bars);
        assert_eq!(SplitSpectrumStyle::Bars.toggle(), SplitSpectrumStyle::Fft);
        assert_eq!(SplitSpectrumStyle::Fft.toggle(), SplitSpectrumStyle::Bars);
    }

    #[test]
    fn freq_grid_marks_align_to_exact_iso_band_centers() {
        let marks = freq_grid();
        assert!(!marks.is_empty());

        let mut prev_idx: Option<usize> = None;
        let mut labeled = Vec::new();
        for mark in marks {
            assert!(mark.band_idx < BAND_N);
            if let Some(p) = prev_idx {
                assert!(
                    mark.band_idx > p,
                    "grid mark {:.0} Hz collided with previous bar index {p}",
                    mark.freq_hz
                );
            }
            prev_idx = Some(mark.band_idx);

            let (lo, mid, hi) = band_freq_bounds(mark.band_idx);
            assert!(
                mark.freq_hz >= lo && mark.freq_hz <= hi,
                "grid mark {:.0} Hz outside bar {} passband [{lo:.2}, {hi:.2}]",
                mark.freq_hz,
                mark.band_idx
            );
            if let Some(lbl) = mark.label {
                labeled.push((lbl, mark.band_idx));
                let rel_err = (mid - mark.freq_hz).abs() / mark.freq_hz;
                if mark.major {
                    assert!(
                        rel_err < 1e-5,
                        "major decade {lbl} must be exact: mid={mid:.4} Hz"
                    );
                } else {
                    assert!(
                        rel_err < 0.0025,
                        "labeled ISO mark {lbl} drifted too far: mid={mid:.2} Hz ({:.3}%)",
                        rel_err * 100.0
                    );
                }
            }
        }

        assert_eq!(
            labeled,
            vec![
                ("20", 0),
                ("50", 20),
                ("100", 35),
                ("200", 50),
                ("500", 70),
                ("1K", 85),
                ("2K", 100),
                ("5K", 120),
                ("10K", 135),
                ("20K", 150),
            ]
        );

        // Verify snapped vertical grid line center stays within <= 0.5 physical px of bar center
        for &scale in &[1.0_f32, 1.5, 2.0] {
            let line_w_phys = scale.round().max(1.0);
            let line_w = line_w_phys / scale;
            let grid = compute_smooth_bar_grid(10.0, 983.0, BAND_N, 0.24).unwrap();
            for mark in marks {
                let cx_bar = grid.bar_center_x(mark.band_idx);
                let gx = (cx_bar * scale - line_w_phys * 0.5).round() / scale;
                let line_cx = gx + line_w * 0.5;
                assert!(
                    (line_cx - cx_bar).abs() <= 0.5 / scale + 1e-4,
                    "scale {scale}: line_cx={line_cx:.3} vs bar_cx={cx_bar:.3}"
                );
            }
        }
    }

    #[test]
    fn smooth_bar_grid_fits_edge_to_edge_with_exact_uniform_pitch() {
        for &span in &[780.0_f32, 982.0, 1088.0, 1347.5, 1908.0] {
            let g = compute_smooth_bar_grid(10.0, span, BAND_N, 0.24).expect("valid grid");
            assert_eq!(g.count, BAND_N);
            let first_left = g.x0;
            let last_right = g.x0 + (BAND_N - 1) as f32 * g.step + g.bw;
            assert!(
                (first_left - 10.0).abs() < 1e-4,
                "first bar must align flush with left edge"
            );
            assert!(
                (last_right - (10.0 + span)).abs() < 1e-3,
                "last bar right edge {last_right} must align flush with {}",
                10.0 + span
            );
            // Every adjacent gap is mathematically identical
            for i in 1..BAND_N {
                let prev_right = g.x0 + (i - 1) as f32 * g.step + g.bw;
                let cur_left = g.x0 + i as f32 * g.step;
                assert!(((cur_left - prev_right) - g.gap).abs() < 1e-3);
            }
        }
    }

    #[test]
    fn peak_hold_freezes_then_accelerates_under_gravity() {
        let mut st = SpectrumState::new(-72.0);
        let mut hit = [-72.0_f32; BAND_N];
        hit[40] = -6.0;
        st.step(1.0 / 60.0, true, true, &hit, 0.5, 0.5, 0.5, false);
        let locked_peak = st.peak[40];
        assert!(locked_peak > -9.0, "instant attack should snap peak high");

        let silence = [-72.0_f32; BAND_N];
        let hold_frames = ((PEAK_HOLD_SECS * 60.0) as usize).saturating_sub(2);
        for _ in 0..hold_frames {
            st.step(1.0 / 60.0, false, true, &silence, 0.0, 0.0, 0.0, false);
        }
        assert!(
            (st.peak[40] - locked_peak).abs() < 1e-4,
            "peak node must remain locked during hold window"
        );
        assert!(
            st.disp[40] < locked_peak - 35.0,
            "live bar must snap briskly below locked peak to open clear visual separation"
        );

        for _ in 0..5 {
            st.step(1.0 / 60.0, false, true, &silence, 0.0, 0.0, 0.0, false);
        }
        let p0 = st.peak[40];
        for _ in 0..4 {
            st.step(1.0 / 60.0, false, true, &silence, 0.0, 0.0, 0.0, false);
        }
        let p1 = st.peak[40];
        for _ in 0..4 {
            st.step(1.0 / 60.0, false, true, &silence, 0.0, 0.0, 0.0, false);
        }
        let p2 = st.peak[40];
        let drop1 = p0 - p1;
        let drop2 = p1 - p2;
        assert!(
            drop1 > 0.2 && drop2 > drop1 * 1.15,
            "peak drop must accelerate under gravity: drop1={drop1:.2}, drop2={drop2:.2}"
        );

        for _ in 0..180 {
            st.step(1.0 / 60.0, false, true, &silence, 0.0, 0.0, 0.0, false);
        }
        assert!(st.settled, "spectrum must settle cleanly to 0 FPS idle");
    }

    #[test]
    fn clip_indicator_tiers_off_amber_and_red_priority() {
        let mut st = SpectrumState::new(-72.0);
        let quiet = [-24.0_f32; BAND_N];
        st.step(1.0 / 60.0, true, true, &quiet, 0.06, 0.06, 0.06, false);
        assert_eq!(st.clip_level, ClipLevel::Off);

        // Single spectrum band >= -10 dB triggers Amber Warn immediately
        let mut hot_band = [-30.0_f32; BAND_N];
        hot_band[25] = -8.5;
        st.step(1.0 / 60.0, true, true, &hot_band, 0.08, 0.08, 0.08, false);
        assert_eq!(st.clip_level, ClipLevel::Warn);

        // Drops below -10 dB -> Amber turns OFF immediately (zero sluggish tail)
        st.step(1.0 / 60.0, true, true, &quiet, 0.06, 0.06, 0.06, false);
        assert_eq!(st.clip_level, ClipLevel::Off);

        // 0 dBFS clip triggers Red Clip and overrides Amber Warn
        st.step(1.0 / 60.0, true, true, &hot_band, 0.08, 0.08, 0.08, true);
        assert_eq!(st.clip_level, ClipLevel::Clip);

        // High RMS >= -10 dB (rms = 0.35 => -9.1 dB) shows Amber once brief red pulse expires
        for _ in 0..10 {
            st.step(1.0 / 60.0, true, true, &quiet, 0.35, 0.35, 0.35, false);
        }
        assert_eq!(st.clip_level, ClipLevel::Warn);

        // Dropping RMS below -10 dB immediately extinguishes Amber
        st.step(1.0 / 60.0, true, true, &quiet, 0.06, 0.06, 0.06, false);
        assert_eq!(st.clip_level, ClipLevel::Off);

        // Pausing immediately clears warning/clip LEDs
        st.step(1.0 / 60.0, true, true, &hot_band, 0.35, 0.35, 0.35, true);
        st.step(1.0 / 60.0, false, true, &quiet, 0.0, 0.0, 0.0, false);
        assert_eq!(st.clip_level, ClipLevel::Off);
    }
}

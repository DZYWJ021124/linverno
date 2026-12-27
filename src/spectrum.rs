use gpui_kit::*;
use std::sync::Arc;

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
pub const DB_CEIL: f32 = 0.0;

/// Spectrum rendering style (persisted in `settings.json`, applies globally to both `SPLIT`
/// horizontal spectrum and `SPEC` seam-anchored vertical spectrum).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SpectrumStyle {
    #[default]
    Bars,
    Curve,
}

impl SpectrumStyle {
    pub const ALL: [Self; 2] = [Self::Bars, Self::Curve];

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "curve" | "smooth" | "line" => Self::Curve,
            _ => Self::Bars,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bars => "bars",
            Self::Curve => "curve",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Bars => "Bars (Discrete)",
            Self::Curve => "Smooth Curve",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Bars => "Bars",
            Self::Curve => "Curve",
        }
    }
}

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
    /// Ultrasonic Hi-Res extension (`BAND_N..BAND_HIRES_N`: 24 kHz .. 48 kHz) active when
    /// `fft_sample_rate > 48_000`.
    pub hi_disp: [f32; BAND_HIRES_EXTRA],
    pub hi_peak: [f32; BAND_HIRES_EXTRA],
    pub hi_peak_hold: [f32; BAND_HIRES_EXTRA],
    pub hi_peak_vel: [f32; BAND_HIRES_EXTRA],
    pub hi_res_active: bool,
    pub sample_rate: u32,
    pub style: SpectrumStyle,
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
            hi_disp: [floor; BAND_HIRES_EXTRA],
            hi_peak: [floor; BAND_HIRES_EXTRA],
            hi_peak_hold: [0.0; BAND_HIRES_EXTRA],
            hi_peak_vel: [0.0; BAND_HIRES_EXTRA],
            hi_res_active: false,
            sample_rate: 48_000,
            style: SpectrumStyle::Bars,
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
    pub fn band_disp(&self, idx: usize) -> f32 {
        if idx < BAND_N {
            self.disp[idx]
        } else {
            self.hi_disp[(idx - BAND_N).min(BAND_HIRES_EXTRA - 1)]
        }
    }

    #[inline]
    pub fn band_peak(&self, idx: usize) -> f32 {
        if idx < BAND_N {
            self.peak[idx]
        } else {
            self.hi_peak[(idx - BAND_N).min(BAND_HIRES_EXTRA - 1)]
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
        for i in 0..BAND_HIRES_EXTRA {
            if self.hi_disp[i] < floor {
                self.hi_disp[i] = floor;
            }
            if self.hi_peak[i] < floor {
                self.hi_peak[i] = floor;
                self.hi_peak_vel[i] = 0.0;
            }
        }
        self.settled = false;
    }

    /// Advances standard 155-band spectrum + optional 15 ultrasonic Hi-Res bands (`24–48 kHz`).
    #[allow(clippy::too_many_arguments)]
    pub fn step_with_hires(
        &mut self,
        dt: f32,
        playing: bool,
        has_content: bool,
        target_bands: &[f32; BAND_N],
        target_hi_bands: &[f32; BAND_HIRES_EXTRA],
        fft_sample_rate: u32,
        rms: f32,
        rms_l: f32,
        rms_r: f32,
        clipped: bool,
    ) {
        if fft_sample_rate > 0 {
            self.sample_rate = fft_sample_rate;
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
        let k_atk = 1.0 - (1.0 - 0.97_f32).powf(dt_c * 60.0);
        let k_rel = 1.0 - (1.0 - 0.22_f32).powf(dt_c * 60.0);
        let has_sig = (playing || rms > 1e-6) && self.hi_res_active;
        for i in 0..BAND_HIRES_EXTRA {
            let target = if has_sig {
                target_hi_bands[i].clamp(floor, DB_CEIL)
            } else {
                floor
            };
            let k = if target > self.hi_disp[i] { k_atk } else { k_rel };
            self.hi_disp[i] += (target - self.hi_disp[i]) * k;
            if !has_sig && self.hi_disp[i] < floor + 0.08 {
                self.hi_disp[i] = floor;
            }
            if self.hi_disp[i] >= self.hi_peak[i] {
                self.hi_peak[i] = self.hi_disp[i];
                self.hi_peak_hold[i] = PEAK_HOLD_SECS;
                self.hi_peak_vel[i] = 0.0;
            } else if self.hi_peak_hold[i] > 0.0 {
                self.hi_peak_hold[i] = (self.hi_peak_hold[i] - dt_c).max(0.0);
            } else {
                self.hi_peak_vel[i] =
                    (self.hi_peak_vel[i] + PEAK_GRAVITY_DB_S2 * dt_c).min(PEAK_MAX_VEL_DB_S);
                let next_pk = self.hi_peak[i] - self.hi_peak_vel[i] * dt_c;
                if next_pk <= self.hi_disp[i] {
                    self.hi_peak[i] = self.hi_disp[i];
                    self.hi_peak_vel[i] = 0.0;
                } else {
                    self.hi_peak[i] = next_pk;
                }
            }
            if self.hi_disp[i] > floor + 0.05 || self.hi_peak[i] > floor + 0.05 {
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
    if mid_hz >= 10_000.0 {
        format!("{:.1} kHz", mid_hz / 1000.0)
    } else if mid_hz >= 1000.0 {
        format!("{:.2} kHz", mid_hz / 1000.0)
    } else {
        format!("{} Hz", mid_hz.round() as u32)
    }
}

/// Band-adaptive cubic Hermite curvature tightness (`0.0` = pinpoint polyline, `1.0` = full Hermite):
/// - **LOW (`20–250 Hz`)**: `0.48` — smooth, organic bass contours across wide FFT lobes
/// - **MID (`250 Hz–2.5 kHz`)**: `0.22` — crisp harmonic articulation with tight vertices
/// - **HIGH (`2.5–48 kHz`)**: `0.06` — surgical pinpoint high-frequency peaks & valleys (zero blobby rounding)
/// Regardless of band smoothness, monotone cubic Hermite passes through **100% of every data
/// point with 0.0 dB peak attenuation and zero overshoot**.
#[inline]
pub(crate) fn band_curve_smoothness(band_idx: usize) -> f32 {
    // Band 55 ≈ 251 Hz (LOW/MID crossover), Band 105 ≈ 2.51 kHz (MID/HIGH crossover)
    const LO: f32 = 0.48;
    const MID: f32 = 0.22;
    const HI: f32 = 0.06;
    let b = band_idx as f32;
    if b <= 51.0 {
        LO
    } else if b < 59.0 {
        lerp_f32(LO, MID, (b - 51.0) / 8.0)
    } else if b <= 101.0 {
        MID
    } else if b < 109.0 {
        lerp_f32(MID, HI, (b - 101.0) / 8.0)
    } else {
        HI
    }
}

/// Computes Fritsch-Carlson monotone cubic Hermite tangents `dy/dx` for strictly increasing `xs`.
/// Guarantees exact point interpolation (every data point is hit verbatim) with zero overshoot
/// or peak-shaving at sharp local extrema (`m[i] = 0` at every peak and valley).
fn compute_monotone_tangents(xs: &[f32], ys: &[f32]) -> Vec<f32> {
    let n = xs.len();
    if n < 2 {
        return vec![0.0; n];
    }
    let mut sec = vec![0.0_f32; n - 1];
    for i in 0..n - 1 {
        let dx = xs[i + 1] - xs[i];
        sec[i] = if dx.abs() > 1e-5 {
            (ys[i + 1] - ys[i]) / dx
        } else {
            0.0
        };
    }

    let mut m = vec![0.0_f32; n];
    m[0] = sec[0];
    m[n - 1] = sec[n - 2];
    for i in 1..n - 1 {
        let s0 = sec[i - 1];
        let s1 = sec[i];
        if s0 * s1 <= 0.0 {
            // Exact local extremum (peak or valley): horizontal tangent -> zero overshoot!
            m[i] = 0.0;
        } else {
            // Harmonic mean bounded strictly inside monotone cone
            m[i] = (2.0 * s0 * s1) / (s0 + s1);
        }
    }

    // Fritsch-Carlson overshoot clamp (`alpha^2 + beta^2 <= 9`)
    for i in 0..n - 1 {
        let s = sec[i];
        if s.abs() < 1e-6 {
            m[i] = 0.0;
            m[i + 1] = 0.0;
        } else {
            let a = m[i] / s;
            let b = m[i + 1] / s;
            let r2 = a * a + b * b;
            if r2 > 9.0 {
                let tau = 3.0 / r2.sqrt();
                m[i] = tau * a * s;
                m[i + 1] = tau * b * s;
            }
        }
    }
    m
}

/// Traces an exact-interpolating monotone cubic Hermite curve for **horizontal charts**
/// (`x` strictly increasing, `y = f(x)`), using optional per-point smoothness `smooth[i] ∈ [0, 1]`.
pub(crate) fn trace_exact_curve_x(
    pb: &mut PathBuilder,
    pts: &[(f32, f32)],
    smooth: Option<&[f32]>,
    default_smooth: f32,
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

    let xs: Vec<f32> = pts.iter().map(|p| p.0).collect();
    let ys: Vec<f32> = pts.iter().map(|p| p.1).collect();
    let tangents = compute_monotone_tangents(&xs, &ys);

    for i in 0..n - 1 {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[i + 1];
        let dx = x1 - x0;
        let k = smooth
            .and_then(|s| s.get(i).zip(s.get(i + 1)).map(|(a, b)| 0.5 * (a + b)))
            .unwrap_or(default_smooth)
            .clamp(0.0, 1.0);
        let h = (dx / 3.0) * k;
        let c1x = x0 + h;
        let c1y = y0 + tangents[i] * h;
        let c2x = x1 - h;
        let c2y = y1 - tangents[i + 1] * h;
        pb.cubic_bezier_to(
            point(px(x1), px(y1)),
            point(px(c1x), px(c1y)),
            point(px(c2x), px(c2y)),
        );
    }
}

/// Traces an exact-interpolating monotone cubic Hermite curve for **vertical charts**
/// (`y` strictly increasing top→bottom, `x = f(y)`), used by the left seam-anchored `SPEC` view.
pub(crate) fn trace_exact_curve_y(
    pb: &mut PathBuilder,
    pts: &[(f32, f32)],
    smooth: Option<&[f32]>,
    default_smooth: f32,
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

    let ys: Vec<f32> = pts.iter().map(|p| p.1).collect();
    let xs: Vec<f32> = pts.iter().map(|p| p.0).collect();
    let tangents = compute_monotone_tangents(&ys, &xs);

    for i in 0..n - 1 {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[i + 1];
        let dy = y1 - y0;
        let k = smooth
            .and_then(|s| s.get(i).zip(s.get(i + 1)).map(|(a, b)| 0.5 * (a + b)))
            .unwrap_or(default_smooth)
            .clamp(0.0, 1.0);
        let h = (dy / 3.0) * k;
        let c1x = x0 + tangents[i] * h;
        let c1y = y0 + h;
        let c2x = x1 - tangents[i + 1] * h;
        let c2y = y1 - h;
        pb.cubic_bezier_to(
            point(px(x1), px(y1)),
            point(px(c1x), px(c1y)),
            point(px(c2x), px(c2y)),
        );
    }
}

/// Renders the Analyzer card with 155 ISO 1/15-octave GPU subpixel-anti-aliased spectrum bars
/// (`paint_path` Slug analytical coverage — smooth continuous resize + uniform spacing with zero
/// Moiré gaps) paired with 155 matching discrete peak-hold caps, bar-center-aligned frequency
/// reference lines, and an unobtrusive hover precision readout probe.
pub fn render_spectrum_canvas(
    state: Arc<SpectrumState>,
    hover_pos: Option<Point<Pixels>>,
    pal: Palette,
) -> impl IntoElement {
    let db_floor = state.db_floor;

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

            let mut font = window.text_style().font();
            font.family = crate::fonts::FONT_MONO.into();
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

            let base_y_snap = (base_y * scale).round() / scale;
            let cap_h = 2.0_f32;

            if state.style == SpectrumStyle::Curve {
                // Exact 3-band monotone cubic Hermite curve: passes through 100% of every band's
                // exact (freq, dB) coordinate with zero peak-shaving & zero overshoot, using tighter
                // precision in LOW (20–250 Hz), balanced MID, and silky HIGH.
                let mut live_pts = Vec::with_capacity(BAND_N + 2);
                let mut peak_pts = Vec::with_capacity(BAND_N + 2);
                let mut band_smooth = Vec::with_capacity(BAND_N + 2);
                live_pts.push((x0, db_to_y(state.disp[0])));
                peak_pts.push((x0, db_to_y(state.peak[0])));
                band_smooth.push(band_curve_smoothness(0));
                for i in 0..BAND_N {
                    let cx_i = grid.bar_center_x(i);
                    live_pts.push((cx_i, db_to_y(state.disp[i])));
                    peak_pts.push((cx_i, db_to_y(state.peak[i])));
                    band_smooth.push(band_curve_smoothness(i));
                }
                live_pts.push((x0 + area_w, db_to_y(state.disp[BAND_N - 1])));
                peak_pts.push((x0 + area_w, db_to_y(state.peak[BAND_N - 1])));
                band_smooth.push(band_curve_smoothness(BAND_N - 1));

                // 3a. Peak envelope wash + delicate Peak-Hold contour curve
                if any_peak {
                    let mut env_pb = PathBuilder::fill();
                    trace_exact_curve_x(&mut env_pb, &peak_pts, Some(&band_smooth), 0.62, true);
                    env_pb.line_to(point(px(x0 + area_w), px(base_y_snap)));
                    env_pb.line_to(point(px(x0), px(base_y_snap)));
                    env_pb.close();
                    if let Ok(path) = env_pb.build() {
                        window.paint_path(path, pal.accent.alpha(lerp_f32(0.055, 0.075, d)));
                    }

                    let mut pk_stroke = PathBuilder::stroke(px(0.8));
                    trace_exact_curve_x(&mut pk_stroke, &peak_pts, Some(&band_smooth), 0.22, true);
                    if let Ok(path) = pk_stroke.build() {
                        let pk_col = lerp_color(pal.amber, rgb(0xe8fcff).into(), d)
                            .alpha(lerp_f32(0.58, 0.52, d));
                        window.paint_path(path, pk_col);
                    }
                }

                // 3b. Translucent glacier gradient fill under live exact curve
                let max_norm = ((max_disp_db - db_floor) / (DB_CEIL - db_floor)).clamp(0.0, 1.0);
                let top_bright = lerp_color(pal.accent, rgb(0xa8fbff).into(), d);
                let curve_col = if max_norm > 0.65 {
                    let t = ((max_norm - 0.65) / 0.35).clamp(0.0, 1.0) * d;
                    lerp_color(pal.accent, top_bright, t)
                } else {
                    pal.accent
                };

                let mut fill_pb = PathBuilder::fill();
                fill_pb.move_to(point(px(x0), px(base_y_snap)));
                trace_exact_curve_x(&mut fill_pb, &live_pts, Some(&band_smooth), 0.22, false);
                fill_pb.line_to(point(px(x0 + area_w), px(base_y_snap)));
                fill_pb.close();
                if let Ok(path) = fill_pb.build() {
                    let fill_grad = linear_gradient(
                        180.0,
                        linear_color_stop(curve_col.alpha(lerp_f32(0.32, 0.34, d)), 0.0),
                        linear_color_stop(pal.accent_dim.alpha(lerp_f32(0.03, 0.02, d)), 1.0),
                    );
                    window.paint_path(path, fill_grad);
                }

                // 3c. Razor-fine 1.0 px live spectrum spline crest so dense high peaks never merge
                let mut crest_pb = PathBuilder::stroke(px(1.0));
                trace_exact_curve_x(&mut crest_pb, &live_pts, Some(&band_smooth), 0.22, true);
                if let Ok(path) = crest_pb.build() {
                    window.paint_path(path, curve_col);
                }
            } else {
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
                        window.paint_path(path, pal.accent.alpha(lerp_f32(0.09, 0.10, d)));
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
                    let max_norm = ((max_disp_db - db_floor) / (DB_CEIL - db_floor)).clamp(0.0, 1.0);
                    let top_bright = lerp_color(pal.accent, rgb(0xa8fbff).into(), d);
                    let bar_top = if max_norm > 0.65 {
                        let t = ((max_norm - 0.65) / 0.35).clamp(0.0, 1.0) * d;
                        lerp_color(pal.accent, top_bright, t)
                    } else {
                        pal.accent
                    };
                    let bar_bot = pal.accent_dim.alpha(lerp_f32(0.55, 0.45, d));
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
                            window.paint_path(path, cool_base.alpha(lerp_f32(0.64, 0.66, d)));
                        }
                    }
                    if n_hc > 0 {
                        if let Ok(path) = hold_cool.build() {
                            window.paint_path(path, cool_base.alpha(lerp_f32(0.90, 0.94, d)));
                        }
                    }
                    if n_fh > 0 {
                        if let Ok(path) = fall_hot.build() {
                            window.paint_path(path, pal.amber.alpha(lerp_f32(0.68, 0.74, d)));
                        }
                    }
                    if n_hh > 0 {
                        if let Ok(path) = hold_hot.build() {
                            window.paint_path(path, pal.amber.alpha(lerp_f32(0.92, 0.96, d)));
                        }
                    }
                }
            }

            // 6. Idle watermark when no track is loaded
            if !state.has_content {
                let txt = "AWAITING SIGNAL  ·  DROP AUDIO FILES OR OPEN LIBRARY";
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

            // 7. Non-intrusive studio hover crosshair + live frequency/dB/peak probe
            if let Some(hp) = hover_pos {
                let mx: f32 = hp.x.into();
                let my: f32 = hp.y.into();
                if mx >= x0 - 4.0
                    && mx <= x0 + area_w + 4.0
                    && my >= y0 - 4.0
                    && my <= base_y + 4.0
                {
                    let band_idx = (((mx - x0) / grid.step).floor() as isize)
                        .clamp(0, (BAND_N - 1) as isize) as usize;
                    let cx_bar = grid.bar_center_x(band_idx);
                    let bx = grid.x0 + band_idx as f32 * grid.step;
                    let gx = (cx_bar * scale - line_w_phys * 0.5).round() / scale;

                    // Subtle frost highlight wash behind inspected bar + centered vertical hairline
                    window.paint_quad(fill(
                        Bounds::new(point(px(bx), px(y0)), size(px(grid.bw), px(area_h))),
                        pal.accent.alpha(lerp_f32(0.11, 0.14, d)),
                    ));
                    window.paint_quad(fill(
                        Bounds::new(point(px(gx), px(y0)), size(px(line_w), px(area_h))),
                        pal.accent.alpha(lerp_f32(0.50, 0.62, d)),
                    ));

                    let disp_db = state.disp[band_idx];
                    let pk_db = state.peak[band_idx];
                    let bar_top_y = db_to_y(disp_db).clamp(y0, base_y);
                    // Crisp marker dot on the inspected bar crest
                    window.paint_quad(PaintQuad {
                        bounds: Bounds::new(
                            point(px(cx_bar - 2.5), px(bar_top_y - 2.5)),
                            size(px(5.0), px(5.0)),
                        ),
                        corner_radii: Corners::all(px(2.5)),
                        background: lerp_color(pal.accent, Hsla::white(), lerp_f32(0.20, 0.55, d))
                            .into(),
                        border_widths: Edges::default(),
                        border_color: transparent_black(),
                        border_style: BorderStyle::Solid,
                    });

                    let freq_str = format_probe_freq(band_idx);
                    let readout = if pk_db > disp_db + 0.45 && pk_db > db_floor + 0.25 {
                        format!("{freq_str}  ·  {disp_db:.1} dB  ·  PK {pk_db:.1} dB")
                    } else {
                        format!("{freq_str}  ·  {disp_db:.1} dB")
                    };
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
                    let prefer_right = cx_bar + 10.0;
                    let pill_x = if prefer_right + pill_w <= x0 + area_w - 2.0 {
                        prefer_right
                    } else {
                        (cx_bar - pill_w - 10.0).max(x0 + 2.0)
                    };
                    let pill_y = y0 + 4.0;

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
        BAND_N, ClipLevel, PEAK_HOLD_SECS, SpectrumState, band_curve_smoothness, band_freq_bounds,
        compute_monotone_tangents, compute_smooth_bar_grid, freq_grid,
    };

    #[test]
    fn monotone_hermite_preserves_exact_extrema_and_three_band_smoothness() {
        // Sharp isolated spike [0, 0, 20, 0, 0]: local peak & valley tangents must be strictly 0
        // so the interpolating cubic Bezier passes verbatim through y = 20 with zero overshoot.
        let xs = [0.0_f32, 1.0, 2.0, 3.0, 4.0];
        let ys = [0.0_f32, 0.0, 20.0, 0.0, 0.0];
        let m = compute_monotone_tangents(&xs, &ys);
        assert_eq!(m[1], 0.0);
        assert_eq!(m[2], 0.0, "peak tangent must be zero to prevent overshoot");
        assert_eq!(m[3], 0.0);

        // Monotonic step must produce positive bounded tangents
        let ys_mono = [0.0_f32, 2.0, 12.0, 14.0, 14.0];
        let m_mono = compute_monotone_tangents(&xs, &ys_mono);
        assert!(m_mono[1] > 0.0 && m_mono[2] > 0.0);
        assert_eq!(m_mono[3], 0.0);

        // Three-band adaptive smoothness tightens cleanly LOW > MID > HIGH for pinpoint highs
        let s_lo = band_curve_smoothness(20);  // 50 Hz
        let s_mid = band_curve_smoothness(85); // 1 kHz
        let s_hi = band_curve_smoothness(135); // 10 kHz
        assert!(s_lo > s_mid && s_mid > s_hi);
        assert!((s_lo - 0.48).abs() < 1e-4);
        assert!((s_mid - 0.22).abs() < 1e-4);
        assert!((s_hi - 0.06).abs() < 1e-4);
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

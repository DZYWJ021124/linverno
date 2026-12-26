use std::f32::consts::{FRAC_PI_2, PI};
use std::sync::{Arc, OnceLock};

use gpui_kit::*;

use crate::fonts::FONT_MONO;
use crate::spectrum::normalize_db_floor;
use crate::theme::{Palette, lerp_color};
use crate::ui::{lerp_f32, pal_darkness};

/// 65 angular sectors spanning `-90°` (index 0, `-S` anti-phase) through `-45°` (index 16, `L`),
/// `0°` (index 32, `C`), `+45°` (index 48, `R`) to `+90°` (index 64, `+S` anti-phase).
/// Every cardinal azimuth lands on an exact integer bin index (`2.8125°` step).
pub const STEREO_BINS: usize = 65;

/// Crossover boundaries for the 3-band polar stereo field:
/// - Low:  20 Hz .. 250 Hz   (bass, kick, celli / contrabass fundamentals)
/// - Mid:  250 Hz .. 2.5 kHz (vocals, piano body, strings, brass)
/// - High: 2.5 kHz .. 20 kHz (brilliance, harp, cymbals, hall air)
pub const STEREO_LO_HZ: f32 = 250.0;
pub const STEREO_HI_HZ: f32 = 2500.0;

/// Crisp peak-hold duration before gravity release (prioritizes live transient clarity).
const POLAR_PEAK_HOLD_SECS: f32 = 0.34;
const POLAR_PEAK_GRAV_DB_S2: f32 = 148.0;
const POLAR_PEAK_MAX_VEL: f32 = 185.0;

/// Analyzer card display mode (persisted in `settings.json`, toggled via card pill, Settings, or `V`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AnalyzerViewMode {
    #[default]
    Spectrum,
    Split,
}

impl AnalyzerViewMode {
    pub const ALL: [Self; 2] = [Self::Split, Self::Spectrum];

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "split" | "stereo" | "field" => Self::Split,
            _ => Self::Spectrum,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Spectrum => "spectrum",
            Self::Split => "split",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Spectrum => "Spectrum Only",
            Self::Split => "Split (Spectrum + Field)",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Spectrum => "SPEC",
            Self::Split => "SPLIT",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Spectrum => Self::Split,
            Self::Split => Self::Spectrum,
        }
    }

    #[inline]
    pub fn shows_stereo(self) -> bool {
        matches!(self, Self::Split)
    }
}

/// Adaptive container orientation for the stereo field panel in `SPLIT` mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StereoLayout {
    /// Side column beside the spectrum (normal, wide, and ultra-wide windows).
    SideColumn,
    /// Full-width horizontal strip beneath the spectrum (tall / square windows).
    BottomStrip,
}

/// Exact angle in radians (`-π/2 .. +π/2`, `0` = Center up) for polar bin `idx` (`0..STEREO_BINS`).
#[inline]
pub fn stereo_bin_angle_rad(idx: usize) -> f32 {
    let frac = (idx.min(STEREO_BINS - 1) as f32) / ((STEREO_BINS - 1) as f32);
    (frac - 0.5) * PI
}

/// Zero-phase multi-band polar stereo snapshot produced by `FftAnalyzer::compute_stereo`.
#[derive(Clone, Copy, Debug)]
pub struct StereoFrame {
    pub total_db: [f32; STEREO_BINS],
    pub low_db: [f32; STEREO_BINS],
    pub mid_db: [f32; STEREO_BINS],
    pub high_db: [f32; STEREO_BINS],
    /// Broadband inter-channel phase correlation in `[-1.0, +1.0]`.
    pub correlation: f32,
    pub corr_low: f32,
    pub corr_mid: f32,
    pub corr_high: f32,
    /// L/R RMS balance in `[-1.0, +1.0]` (`-1` = pure Left, `0` = Center, `+1` = pure Right).
    pub balance: f32,
    /// Mid/Side width index in `[0.0, 2.0]` (`0` = mono, `1` = full stereo/hard-pan, `2` = anti-phase).
    pub width: f32,
    /// Mid channel RMS (`(L + R) / sqrt(2)`).
    pub rms_m: f32,
    /// Side channel RMS (`(R - L) / sqrt(2)`).
    pub rms_s: f32,
}

impl Default for StereoFrame {
    fn default() -> Self {
        Self {
            total_db: [-120.0; STEREO_BINS],
            low_db: [-120.0; STEREO_BINS],
            mid_db: [-120.0; STEREO_BINS],
            high_db: [-120.0; STEREO_BINS],
            correlation: 0.0,
            corr_low: 0.0,
            corr_mid: 0.0,
            corr_high: 0.0,
            balance: 0.0,
            width: 0.0,
            rms_m: 0.0,
            rms_s: 0.0,
        }
    }
}

/// High-responsiveness UI display state for the Polar Stereo Field + Phase Correlation meters.
#[derive(Clone)]
pub struct StereoState {
    pub total: [f32; STEREO_BINS],
    pub low: [f32; STEREO_BINS],
    pub mid: [f32; STEREO_BINS],
    pub high: [f32; STEREO_BINS],
    pub peak: [f32; STEREO_BINS],
    pub peak_hold: [f32; STEREO_BINS],
    pub peak_vel: [f32; STEREO_BINS],
    pub db_floor: f32,
    pub correlation: f32,
    pub corr_low: f32,
    pub corr_mid: f32,
    pub corr_high: f32,
    pub balance: f32,
    pub width: f32,
    pub rms_m: f32,
    pub rms_s: f32,
    pub rms: f32,
    pub settled: bool,
}

impl StereoState {
    pub fn new(db_floor: f32) -> Self {
        let floor = normalize_db_floor(db_floor);
        Self {
            total: [floor; STEREO_BINS],
            low: [floor; STEREO_BINS],
            mid: [floor; STEREO_BINS],
            high: [floor; STEREO_BINS],
            peak: [floor; STEREO_BINS],
            peak_hold: [0.0; STEREO_BINS],
            peak_vel: [0.0; STEREO_BINS],
            db_floor: floor,
            correlation: 0.0,
            corr_low: 0.0,
            corr_mid: 0.0,
            corr_high: 0.0,
            balance: 0.0,
            width: 0.0,
            rms_m: 0.0,
            rms_s: 0.0,
            rms: 0.0,
            settled: true,
        }
    }

    pub fn set_db_floor(&mut self, floor: f32) {
        let floor = normalize_db_floor(floor);
        self.db_floor = floor;
        for i in 0..STEREO_BINS {
            self.total[i] = self.total[i].max(floor);
            self.low[i] = self.low[i].max(floor);
            self.mid[i] = self.mid[i].max(floor);
            self.high[i] = self.high[i].max(floor);
            if self.peak[i] < floor {
                self.peak[i] = floor;
                self.peak_vel[i] = 0.0;
            }
        }
        self.settled = false;
    }

    /// Advances display ballistics with response speed prioritized first:
    /// - Instantaneous 1-frame transient attack (`0.97`, locked to `SpectrumState`) + brisk `0.26` release
    /// - Snappy directional needle & M/S gauges (`0.72` attack / `0.34` release)
    /// - Fast correlation tracking (`0.46`) to catch transient phase drops immediately
    pub fn step(&mut self, dt: f32, playing: bool, frame: &StereoFrame, rms: f32) {
        let dt = dt.clamp(0.001, 0.1);
        let floor = self.db_floor;
        let eff_rms = if playing { rms } else { 0.0 };
        let has_signal = playing && eff_rms > 1e-6;
        if has_signal {
            self.settled = false;
        }

        let k_atk = 1.0 - (1.0 - 0.97_f32).powf(dt * 60.0);
        let k_rel = 1.0 - (1.0 - 0.26_f32).powf(dt * 60.0);
        let k_fast_up = 1.0 - (1.0 - 0.72_f32).powf(dt * 60.0);
        let k_fast_dn = 1.0 - (1.0 - 0.34_f32).powf(dt * 60.0);
        let k_corr = 1.0 - (1.0 - 0.46_f32).powf(dt * 60.0);
        let k_decay = 1.0 - (1.0 - 0.24_f32).powf(dt * 60.0);

        let target_corr = if has_signal { frame.correlation } else { 0.0 };
        let target_cl = if has_signal { frame.corr_low } else { 0.0 };
        let target_cm = if has_signal { frame.corr_mid } else { 0.0 };
        let target_ch = if has_signal { frame.corr_high } else { 0.0 };
        let target_bal = if has_signal { frame.balance } else { 0.0 };
        let target_wid = if has_signal { frame.width } else { 0.0 };
        let target_m = if has_signal { frame.rms_m } else { 0.0 };
        let target_s = if has_signal { frame.rms_s } else { 0.0 };

        let kc = if has_signal { k_corr } else { k_decay };
        self.correlation += (target_corr - self.correlation) * kc;
        self.corr_low += (target_cl - self.corr_low) * kc;
        self.corr_mid += (target_cm - self.corr_mid) * kc;
        self.corr_high += (target_ch - self.corr_high) * kc;

        // Snappy directional needle & M/S energy tracking
        let step_asym = |cur: &mut f32, target: f32| {
            let k = if !has_signal {
                k_decay
            } else if target.abs() > cur.abs() {
                k_fast_up
            } else {
                k_fast_dn
            };
            *cur += (target - *cur) * k;
        };
        step_asym(&mut self.balance, target_bal);
        step_asym(&mut self.width, target_wid);
        step_asym(&mut self.rms_m, target_m);
        step_asym(&mut self.rms_s, target_s);
        step_asym(&mut self.rms, eff_rms);

        let mut all_settled = !has_signal
            && self.correlation.abs() < 0.002
            && self.balance.abs() < 0.002
            && self.width < 0.002
            && self.rms < 1e-4;

        let step_band = |cur: &mut [f32; STEREO_BINS], src: &[f32; STEREO_BINS], settled: &mut bool| {
            for i in 0..STEREO_BINS {
                let target = if has_signal {
                    src[i].clamp(floor, 0.0)
                } else {
                    floor
                };
                let k = if target > cur[i] { k_atk } else { k_rel };
                cur[i] += (target - cur[i]) * k;
                if !has_signal && cur[i] < floor + 0.08 {
                    cur[i] = floor;
                }
                if *settled && cur[i] > floor + 0.05 {
                    *settled = false;
                }
            }
        };

        step_band(&mut self.total, &frame.total_db, &mut all_settled);
        step_band(&mut self.low, &frame.low_db, &mut all_settled);
        step_band(&mut self.mid, &frame.mid_db, &mut all_settled);
        step_band(&mut self.high, &frame.high_db, &mut all_settled);

        for i in 0..STEREO_BINS {
            if self.total[i] >= self.peak[i] {
                self.peak[i] = self.total[i];
                self.peak_hold[i] = POLAR_PEAK_HOLD_SECS;
                self.peak_vel[i] = 0.0;
            } else if self.peak_hold[i] > 0.0 {
                self.peak_hold[i] = (self.peak_hold[i] - dt).max(0.0);
            } else {
                self.peak_vel[i] =
                    (self.peak_vel[i] + POLAR_PEAK_GRAV_DB_S2 * dt).min(POLAR_PEAK_MAX_VEL);
                let next_pk = self.peak[i] - self.peak_vel[i] * dt;
                if next_pk <= self.total[i] {
                    self.peak[i] = self.total[i];
                    self.peak_vel[i] = 0.0;
                } else {
                    self.peak[i] = next_pk;
                }
            }
            if all_settled && self.peak[i] > floor + 0.05 {
                all_settled = false;
            }
        }

        if all_settled {
            self.correlation = 0.0;
            self.corr_low = 0.0;
            self.corr_mid = 0.0;
            self.corr_high = 0.0;
            self.balance = 0.0;
            self.width = 0.0;
            self.rms_m = 0.0;
            self.rms_s = 0.0;
            self.rms = 0.0;
            self.settled = true;
        }
    }
}

#[inline]
fn polar_eff_floor(db_floor: f32) -> f32 {
    if db_floor <= -90.0 {
        -84.0
    } else if db_floor >= -64.0 {
        -56.0
    } else {
        -66.0
    }
}

/// Maps calibrated polar sector dBFS to `[0.0, 1.0]` radial radius using the active dynamic range
/// with headroom tuned so `-18 LUFS` masters fill ~68–88% of the stage while quiet passages remain clear.
#[inline]
fn polar_db_to_radius(db: f32, db_floor: f32, visual_lift_db: f32) -> f32 {
    let eff_floor = polar_eff_floor(db_floor);
    let eff_ceil = -4.0_f32;
    let shifted = db + visual_lift_db;
    if shifted <= eff_floor {
        return 0.0;
    }
    let norm = ((shifted - eff_floor) / (eff_ceil - eff_floor)).clamp(0.0, 1.0);
    norm.powf(1.08)
}

/// Precomputed `(sin(θ), cos(θ))` unit vectors for all `STEREO_BINS = 65` fixed azimuths
/// (eliminates 325+ trigonometric calls per frame on the live polar stage).
fn polar_unit_vecs() -> &'static [(f32, f32); STEREO_BINS] {
    static TABLE: OnceLock<[(f32, f32); STEREO_BINS]> = OnceLock::new();
    TABLE.get_or_init(|| {
        std::array::from_fn(|i| {
            let a = stereo_bin_angle_rad(i);
            (a.sin(), a.cos())
        })
    })
}

/// Tight 3-tap angular smoothing `[0.10, 0.80, 0.10]` preserving sharp directional azimuth accuracy.
fn smooth_radii(src: &[f32; STEREO_BINS]) -> [f32; STEREO_BINS] {
    let mut out = [0.0_f32; STEREO_BINS];
    for i in 0..STEREO_BINS {
        let prev = if i > 0 { src[i - 1] } else { src[i] };
        let next = if i + 1 < STEREO_BINS { src[i + 1] } else { src[i] };
        out[i] = 0.10 * prev + 0.80 * src[i] + 0.10 * next;
    }
    out
}

#[inline]
fn polar_xy(cx: f32, cy: f32, r: f32, angle_rad: f32) -> (f32, f32) {
    (cx + r * angle_rad.sin(), cy - r * angle_rad.cos())
}

fn push_wedge(pb: &mut PathBuilder, cx: f32, cy: f32, r: f32, ang0: f32, ang1: f32, segs: usize) {
    let segs = segs.max(2);
    pb.move_to(point(px(cx), px(cy)));
    for s in 0..=segs {
        let a = ang0 + (ang1 - ang0) * (s as f32 / segs as f32);
        let (x, y) = polar_xy(cx, cy, r, a);
        pb.line_to(point(px(x), px(y)));
    }
    pb.close();
}

fn push_arc_ribbon(
    pb: &mut PathBuilder,
    cx: f32,
    cy: f32,
    r: f32,
    hw: f32,
    ang0: f32,
    ang1: f32,
    segs: usize,
) {
    let segs = segs.max(4);
    let r_out = r + hw;
    let r_in = (r - hw).max(0.0);
    let (x0, y0) = polar_xy(cx, cy, r_out, ang0);
    pb.move_to(point(px(x0), px(y0)));
    for s in 1..=segs {
        let a = ang0 + (ang1 - ang0) * (s as f32 / segs as f32);
        let (x, y) = polar_xy(cx, cy, r_out, a);
        pb.line_to(point(px(x), px(y)));
    }
    for s in (0..=segs).rev() {
        let a = ang0 + (ang1 - ang0) * (s as f32 / segs as f32);
        let (x, y) = polar_xy(cx, cy, r_in, a);
        pb.line_to(point(px(x), px(y)));
    }
    pb.close();
}

fn push_line_ribbon(pb: &mut PathBuilder, x0: f32, y0: f32, x1: f32, y1: f32, hw: f32) {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 0.01 {
        return;
    }
    let nx = -dy / len * hw;
    let ny = dx / len * hw;
    pb.move_to(point(px(x0 + nx), px(y0 + ny)));
    pb.line_to(point(px(x1 + nx), px(y1 + ny)));
    pb.line_to(point(px(x1 - nx), px(y1 - ny)));
    pb.line_to(point(px(x0 - nx), px(y0 - ny)));
    pb.close();
}

/// Zero-allocation fixed-size polyline ribbon builder for `STEREO_BINS`-point contours.
fn push_polyline_ribbon(pb: &mut PathBuilder, pts: &[(f32, f32); STEREO_BINS], hw: f32) {
    let mut normals = [(0.0_f32, -hw); STEREO_BINS];
    for i in 0..STEREO_BINS {
        let (dx, dy) = if i == 0 {
            (pts[1].0 - pts[0].0, pts[1].1 - pts[0].1)
        } else if i == STEREO_BINS - 1 {
            (
                pts[STEREO_BINS - 1].0 - pts[STEREO_BINS - 2].0,
                pts[STEREO_BINS - 1].1 - pts[STEREO_BINS - 2].1,
            )
        } else {
            let a0 = (pts[i].0 - pts[i - 1].0, pts[i].1 - pts[i - 1].1);
            let l0 = (a0.0 * a0.0 + a0.1 * a0.1).sqrt().max(1e-4);
            let a1 = (pts[i + 1].0 - pts[i].0, pts[i + 1].1 - pts[i].1);
            let l1 = (a1.0 * a1.0 + a1.1 * a1.1).sqrt().max(1e-4);
            (a0.0 / l0 + a1.0 / l1, a0.1 / l0 + a1.1 / l1)
        };
        let len = (dx * dx + dy * dy).sqrt();
        if len >= 1e-4 {
            normals[i] = (-dy / len * hw, dx / len * hw);
        }
    }
    pb.move_to(point(px(pts[0].0 + normals[0].0), px(pts[0].1 + normals[0].1)));
    for i in 1..STEREO_BINS {
        pb.line_to(point(px(pts[i].0 + normals[i].0), px(pts[i].1 + normals[i].1)));
    }
    for i in (0..STEREO_BINS).rev() {
        pb.line_to(point(px(pts[i].0 - normals[i].0), px(pts[i].1 - normals[i].1)));
    }
    pb.close();
}

/// Projects normalized sector radii onto screen-space coordinates using the precomputed unit table
/// (zero heap allocation, zero trig calls). Returns `None` if all bins are silent.
fn polar_curve_points(
    cx: f32,
    cy: f32,
    radius: f32,
    radii: &[f32; STEREO_BINS],
) -> Option<[(f32, f32); STEREO_BINS]> {
    let mut any = false;
    let units = polar_unit_vecs();
    let mut pts = [(cx, cy); STEREO_BINS];
    for i in 0..STEREO_BINS {
        let rn = radii[i];
        if rn > 0.004 {
            any = true;
        }
        let r = rn * radius;
        let (s, c) = units[i];
        pts[i] = (cx + r * s, cy - r * c);
    }
    any.then_some(pts)
}

fn build_polar_fan_path(
    cx: f32,
    cy: f32,
    pts: &[(f32, f32); STEREO_BINS],
) -> Option<gpui_kit::Path> {
    let mut pb = PathBuilder::fill();
    pb.move_to(point(px(cx), px(cy)));
    for &(x, y) in pts {
        pb.line_to(point(px(x), px(y)));
    }
    pb.close();
    pb.build().ok()
}

/// High-band crystal accent color: luminous ice-white-cyan in Dark, deep glacier sapphire in Light.
#[inline]
pub fn high_band_color(pal: Palette) -> Hsla {
    let d = pal_darkness(pal);
    lerp_color(rgb(0x285ea8).into(), rgb(0xc4f7ff).into(), d)
}

#[inline]
fn corr_color(c: f32, pal: Palette) -> Hsla {
    if c < -0.05 {
        pal.danger
    } else if c < 0.25 {
        pal.amber
    } else {
        pal.accent
    }
}

fn format_balance_label(bal: f32) -> SharedString {
    let pct = (bal.abs() * 100.0).round() as i32;
    if pct <= 1 {
        "C".into()
    } else if bal < 0.0 {
        format!("L {pct}%").into()
    } else {
        format!("R {pct}%").into()
    }
}

fn format_azimuth_deg(deg: f32) -> SharedString {
    let a = deg.round() as i32;
    if a.abs() <= 1 {
        "C 0°".into()
    } else if a < -45 {
        format!("-S {}°", -a).into()
    } else if a > 45 {
        format!("+S {a}°").into()
    } else if a < 0 {
        format!("L {}°", -a).into()
    } else {
        format!("R {a}°").into()
    }
}

#[derive(Clone, Copy)]
enum StereoTextAlign {
    Left,
    Center,
    Right,
}

/// Per-frame drawing context shared by polar radar & telemetry block painters (eliminates 9
/// `clippy::too_many_arguments` helper signatures and zero-copy shapes static `SharedString` labels).
struct StereoPainter<'a, 'w, 'c> {
    window: &'w mut Window,
    cx: &'c mut App,
    state: &'a StereoState,
    sig_active: bool,
    font: &'a Font,
    font_bold: &'a Font,
    pal: Palette,
    d: f32,
}

impl<'a, 'w, 'c> StereoPainter<'a, 'w, 'c> {
    fn draw_text(
        &mut self,
        bold: bool,
        size_px: f32,
        color: Hsla,
        text: impl Into<SharedString>,
        x: f32,
        y: f32,
        align: StereoTextAlign,
    ) {
        let text: SharedString = text.into();
        let run = TextRun {
            len: text.len(),
            font: if bold {
                self.font_bold.clone()
            } else {
                self.font.clone()
            },
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = self
            .window
            .text_system()
            .shape_line(text, px(size_px), &[run], None);
        let tw: f32 = shaped.width.into();
        let tx = match align {
            StereoTextAlign::Left => x,
            StereoTextAlign::Center => x - tw * 0.5,
            StereoTextAlign::Right => x - tw,
        };
        let _ = shaped.paint(
            point(px(tx), px(y)),
            px(size_px + 3.0),
            TextAlign::Left,
            None,
            self.window,
            self.cx,
        );
    }

    fn paint_bar_trough(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let trough_top = lerp_color(
            lerp_color(self.pal.bg, self.pal.line, 0.34),
            lerp_color(self.pal.bg, Hsla::black(), 0.36),
            self.d,
        );
        let trough_bot = lerp_color(
            lerp_color(self.pal.panel_alt, self.pal.bg, 0.25),
            lerp_color(self.pal.panel, self.pal.bg, 0.45),
            self.d,
        );
        self.window.paint_quad(PaintQuad {
            bounds: Bounds::new(point(px(x), px(y)), size(px(w), px(h))),
            corner_radii: Corners::all(px(h * 0.48)),
            background: linear_gradient(
                180.0,
                linear_color_stop(trough_top, 0.0),
                linear_color_stop(trough_bot, 1.0),
            ),
            border_widths: Edges::default(),
            border_color: transparent_black(),
            border_style: BorderStyle::Solid,
        });
    }

    fn paint_bipolar_bar(&mut self, x: f32, y: f32, w: f32, h: f32, value: f32, fill_col: Hsla) {
        self.paint_bar_trough(x, y, w, h);

        let inner_x = x + 1.0;
        let inner_y = y + 1.0;
        let inner_w = (w - 2.0).max(2.0);
        let inner_h = (h - 2.0).max(2.0);
        let mid_x = inner_x + inner_w * 0.5;

        let tick_col = self.pal.muted.alpha(lerp_f32(0.35, 0.30, self.d));
        for frac in [0.25_f32, 0.50, 0.75] {
            let tx = (inner_x + inner_w * frac).round();
            let tw = if (frac - 0.5).abs() < 0.01 { 1.5 } else { 1.0 };
            self.window.paint_quad(fill(
                Bounds::new(point(px(tx - tw * 0.5), px(inner_y)), size(px(tw), px(inner_h))),
                if (frac - 0.5).abs() < 0.01 {
                    self.pal.muted.alpha(0.55)
                } else {
                    tick_col
                },
            ));
        }

        if self.sig_active {
            let v = value.clamp(-1.0, 1.0);
            let cur_x = mid_x + v * (inner_w * 0.5);
            let fx0 = mid_x.min(cur_x);
            let fw = (cur_x - mid_x).abs();
            if fw > 0.8 {
                self.window.paint_quad(PaintQuad {
                    bounds: Bounds::new(point(px(fx0), px(inner_y)), size(px(fw), px(inner_h))),
                    corner_radii: Corners::all(px(inner_h * 0.45)),
                    background: fill_col.alpha(lerp_f32(0.76, 0.84, self.d)).into(),
                    border_widths: Edges::default(),
                    border_color: transparent_black(),
                    border_style: BorderStyle::Solid,
                });
            }
            let bead_w = 3.0_f32;
            let bx = (cur_x - bead_w * 0.5).clamp(inner_x, inner_x + inner_w - bead_w);
            let bead_col = lerp_color(fill_col, Hsla::white(), lerp_f32(0.18, 0.50, self.d));
            self.window.paint_quad(PaintQuad {
                bounds: Bounds::new(
                    point(px(bx), px(inner_y - 0.5)),
                    size(px(bead_w), px(inner_h + 1.0)),
                ),
                corner_radii: Corners::all(px(1.5)),
                background: bead_col.into(),
                border_widths: Edges::default(),
                border_color: transparent_black(),
                border_style: BorderStyle::Solid,
            });
        }
    }

    fn paint_unipolar_bar(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        frac: f32,
        fill_start: Hsla,
        fill_end: Hsla,
    ) {
        self.paint_bar_trough(x, y, w, h);

        let inner_w = (w - 2.0).max(0.0);
        let inner_h = (h - 2.0).max(1.5);
        let f = frac.clamp(0.0, 1.0);
        if f > 0.004 && inner_w > 2.0 {
            let fw = (inner_w * f).max(inner_h * 0.7).min(inner_w);
            self.window.paint_quad(PaintQuad {
                bounds: Bounds::new(point(px(x + 1.0), px(y + 1.0)), size(px(fw), px(inner_h))),
                corner_radii: Corners::all(px(inner_h * 0.48)),
                background: linear_gradient(
                    90.0,
                    linear_color_stop(fill_start, 0.0),
                    linear_color_stop(fill_end, 1.0),
                ),
                border_widths: Edges::default(),
                border_color: transparent_black(),
                border_style: BorderStyle::Solid,
            });
        }
    }

    /// Paints the semicircular Polar Stereo Field radar with crystal-clear glacial single-fill body
    /// + crisp non-muddy `LOW / MID / HIGH` vector contour lines + peak halo + directional compass needle.
    fn paint_polar_radar(
        &mut self,
        hover_pos: Option<Point<Pixels>>,
        center_x: f32,
        center_y: f32,
        r_max: f32,
        pill_bounds_x: (f32, f32),
        pill_y: f32,
        show_ring_labels: bool,
    ) {
        let pal = self.pal;
        let d = self.d;
        let state = self.state;
        let high_col = high_band_color(pal);
        let mid_col = pal.accent;
        let low_col = pal.amber;

        // 1. Background stage shading: normal stereo cone (-45°..+45°) vs outer ±S anti-phase wings
        {
            let mut safe_cone = PathBuilder::fill();
            push_wedge(
                &mut safe_cone,
                center_x,
                center_y,
                r_max,
                -FRAC_PI_2 * 0.5,
                FRAC_PI_2 * 0.5,
                32,
            );
            if let Ok(path) = safe_cone.build() {
                self.window
                    .paint_path(path, pal.accent.alpha(lerp_f32(0.045, 0.055, d)));
            }

            let anti_phase_pulse = if state.rms > 1e-4 && state.correlation < -0.05 {
                ((-state.correlation - 0.05) / 0.95).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let mut side_wings = PathBuilder::fill();
            push_wedge(
                &mut side_wings,
                center_x,
                center_y,
                r_max,
                -FRAC_PI_2,
                -FRAC_PI_2 * 0.5,
                18,
            );
            push_wedge(
                &mut side_wings,
                center_x,
                center_y,
                r_max,
                FRAC_PI_2 * 0.5,
                FRAC_PI_2,
                18,
            );
            if let Ok(path) = side_wings.build() {
                let wing_col = if anti_phase_pulse > 0.01 {
                    lerp_color(pal.amber, pal.danger, anti_phase_pulse)
                        .alpha(lerp_f32(0.035, 0.045, d) + anti_phase_pulse * 0.14)
                } else {
                    pal.amber.alpha(lerp_f32(0.022, 0.028, d))
                };
                self.window.paint_path(path, wing_col);
            }
        }

        // 2. Precision etched polar reticle (2 batched Slug GPU calls)
        {
            let mut minor_pb = PathBuilder::fill();
            for &ring_f in &[0.25_f32, 0.50, 0.75] {
                push_arc_ribbon(
                    &mut minor_pb,
                    center_x,
                    center_y,
                    r_max * ring_f,
                    0.45,
                    -FRAC_PI_2,
                    FRAC_PI_2,
                    56,
                );
            }
            for &deg in &[-67.5_f32, -22.5, 22.5, 67.5] {
                let a = deg.to_radians();
                let (ex, ey) = polar_xy(center_x, center_y, r_max, a);
                push_line_ribbon(&mut minor_pb, center_x, center_y, ex, ey, 0.42);
            }
            if let Ok(path) = minor_pb.build() {
                self.window.paint_path(path, pal.grid);
            }

            let mut major_pb = PathBuilder::fill();
            push_arc_ribbon(
                &mut major_pb,
                center_x,
                center_y,
                r_max,
                0.58,
                -FRAC_PI_2,
                FRAC_PI_2,
                72,
            );
            push_line_ribbon(
                &mut major_pb,
                center_x - r_max,
                center_y,
                center_x + r_max,
                center_y,
                0.58,
            );
            for &deg in &[-45.0_f32, 0.0, 45.0] {
                let a = deg.to_radians();
                let (ex, ey) = polar_xy(center_x, center_y, r_max, a);
                push_line_ribbon(&mut major_pb, center_x, center_y, ex, ey, 0.52);
            }
            if let Ok(path) = major_pb.build() {
                self.window.paint_path(path, pal.grid_major);
            }
        }

        // 3. Cardinal azimuth annotations (`-S`, `L`, `C`, `R`, `+S`)
        {
            let lbl_pad = if r_max < 115.0 { 11.0 } else { 13.0 };
            let lbl_sz = if r_max < 115.0 { 9.5 } else { 10.5 };
            let (cx_l, cy_l) = polar_xy(center_x, center_y, r_max + lbl_pad, -FRAC_PI_2 * 0.5);
            let (cx_r, cy_r) = polar_xy(center_x, center_y, r_max + lbl_pad, FRAC_PI_2 * 0.5);
            let (cx_c, cy_c) = polar_xy(center_x, center_y, r_max + lbl_pad - 1.0, 0.0);

            self.draw_text(true, lbl_sz, pal.text.alpha(0.85), "C", cx_c, cy_c - 6.0, StereoTextAlign::Center);
            self.draw_text(true, lbl_sz, pal.accent, "L", cx_l, cy_l - 6.0, StereoTextAlign::Center);
            self.draw_text(true, lbl_sz, pal.accent, "R", cx_r, cy_r - 6.0, StereoTextAlign::Center);

            let side_lbl_col = pal.amber.alpha(lerp_f32(0.80, 0.72, d));
            self.draw_text(
                false,
                lbl_sz - 1.0,
                side_lbl_col,
                "-S",
                center_x - r_max - 10.0,
                center_y - 6.0,
                StereoTextAlign::Center,
            );
            self.draw_text(
                false,
                lbl_sz - 1.0,
                side_lbl_col,
                "+S",
                center_x + r_max + 10.0,
                center_y - 6.0,
                StereoTextAlign::Center,
            );

            if show_ring_labels && r_max >= 112.0 {
                let eff_floor = polar_eff_floor(state.db_floor);
                let eff_ceil = -4.0_f32;
                let db_at = |rf: f32| -> i32 {
                    (eff_floor + rf.powf(1.0 / 1.08) * (eff_ceil - eff_floor)).round() as i32
                };
                let lbl_50: SharedString = format!("{}", db_at(0.50)).into();
                let lbl_75: SharedString = format!("{}", db_at(0.75)).into();
                let lbl_100: SharedString = "-4dB".into();
                for (rf, txt) in [(0.50_f32, lbl_50), (0.75_f32, lbl_75), (1.00_f32, lbl_100)] {
                    self.draw_text(
                        false,
                        8.5,
                        pal.muted.alpha(0.65),
                        txt,
                        center_x + r_max * rf - 2.0,
                        center_y + 3.0,
                        StereoTextAlign::Center,
                    );
                }
            }
        }

        // 4. Compute smoothed radii for Total, High, Mid, Low, and Peak contour
        let floor = state.db_floor;
        let mut raw_tot = [0.0_f32; STEREO_BINS];
        let mut raw_hi = [0.0_f32; STEREO_BINS];
        let mut raw_mid = [0.0_f32; STEREO_BINS];
        let mut raw_lo = [0.0_f32; STEREO_BINS];
        let mut raw_pk = [0.0_f32; STEREO_BINS];

        for i in 0..STEREO_BINS {
            raw_tot[i] = polar_db_to_radius(state.total[i], floor, 0.0);
            raw_hi[i] = polar_db_to_radius(state.high[i], floor, 5.5);
            raw_mid[i] = polar_db_to_radius(state.mid[i], floor, 1.5);
            raw_lo[i] = polar_db_to_radius(state.low[i], floor, -1.0);
            raw_pk[i] = polar_db_to_radius(state.peak[i], floor, 0.0);
        }

        let r_tot = smooth_radii(&raw_tot);
        let r_hi = smooth_radii(&raw_hi);
        let r_mid = smooth_radii(&raw_mid);
        let r_lo = smooth_radii(&raw_lo);
        let r_pk = smooth_radii(&raw_pk);

        // 4a. ONE clean translucent glacial-cyan gradient fill for Total energy
        if let Some(pts) = polar_curve_points(center_x, center_y, r_max, &r_tot) {
            if let Some(fan) = build_polar_fan_path(center_x, center_y, &pts) {
                let top_col = lerp_color(pal.accent, rgb(0x88f4fa).into(), d * 0.45)
                    .alpha(lerp_f32(0.28, 0.30, d));
                let bot_col = pal.accent_dim.alpha(lerp_f32(0.05, 0.06, d));
                let grad = linear_gradient(
                    180.0,
                    linear_color_stop(top_col, 0.0),
                    linear_color_stop(bot_col, 1.0),
                );
                self.window.paint_path(fan, grad);
            }
        }

        // 4b. High-band crystal contour ribbon (subtle icy whisper + crisp outline)
        if let Some(pts) = polar_curve_points(center_x, center_y, r_max, &r_hi) {
            if let Some(fan) = build_polar_fan_path(center_x, center_y, &pts) {
                self.window
                    .paint_path(fan, high_col.alpha(lerp_f32(0.055, 0.065, d)));
            }
            let mut stroke = PathBuilder::fill();
            push_polyline_ribbon(&mut stroke, &pts, 0.72);
            if let Ok(sp) = stroke.build() {
                self.window
                    .paint_path(sp, high_col.alpha(lerp_f32(0.76, 0.78, d)));
            }
        }

        // 4c. Mid-band glacial cyan contour ribbon (contour-only, zero wasted fill path!)
        if let Some(pts) = polar_curve_points(center_x, center_y, r_max, &r_mid) {
            let mut stroke = PathBuilder::fill();
            push_polyline_ribbon(&mut stroke, &pts, 0.88);
            if let Ok(sp) = stroke.build() {
                self.window
                    .paint_path(sp, mid_col.alpha(lerp_f32(0.92, 0.94, d)));
            }
        }

        // 4d. Low-band concert amber contour ribbon (contour-only, zero wasted fill path!)
        if let Some(pts) = polar_curve_points(center_x, center_y, r_max, &r_lo) {
            let mut stroke = PathBuilder::fill();
            push_polyline_ribbon(&mut stroke, &pts, 0.95);
            if let Ok(sp) = stroke.build() {
                self.window
                    .paint_path(sp, low_col.alpha(lerp_f32(0.92, 0.94, d)));
            }
        }

        // 4e. Fine frosted peak-hold outer contour (ice-cyan inside ±45°, warm amber outside ±45°)
        if let Some(pk_pts) = polar_curve_points(center_x, center_y, r_max, &r_pk) {
            let mut inner_pk = PathBuilder::fill();
            let mut outer_pk = PathBuilder::fill();
            let mut has_inner = false;
            let mut has_outer = false;
            for i in 0..(STEREO_BINS - 1) {
                if r_pk[i] <= 0.01 && r_pk[i + 1] <= 0.01 {
                    continue;
                }
                let is_out_zone = i < 16 || i >= 48;
                let (x0, y0) = pk_pts[i];
                let (x1, y1) = pk_pts[i + 1];
                if is_out_zone {
                    push_line_ribbon(&mut outer_pk, x0, y0, x1, y1, 0.68);
                    has_outer = true;
                } else {
                    push_line_ribbon(&mut inner_pk, x0, y0, x1, y1, 0.62);
                    has_inner = true;
                }
            }
            let pk_cool = lerp_color(pal.accent, rgb(0xeafcff).into(), lerp_f32(0.10, 0.72, d));
            if has_inner {
                if let Ok(p) = inner_pk.build() {
                    self.window
                        .paint_path(p, pk_cool.alpha(lerp_f32(0.55, 0.76, d)));
                }
            }
            if has_outer {
                if let Ok(p) = outer_pk.build() {
                    self.window
                        .paint_path(p, pal.amber.alpha(lerp_f32(0.75, 0.84, d)));
                }
            }
        }

        // 4f. Instantaneous directional centroid compass needle
        if state.rms > 2e-4 {
            let dir_angle = state.balance.clamp(-1.0, 1.0) * (FRAC_PI_2 * 0.5);
            let rms_db = 20.0 * (state.rms + 1e-9).log10();
            let needle_r = r_max * polar_db_to_radius(rms_db, floor, 4.0).clamp(0.18, 0.96);
            let (nx, ny) = polar_xy(center_x, center_y, needle_r, dir_angle);
            let mut needle = PathBuilder::fill();
            push_line_ribbon(&mut needle, center_x, center_y, nx, ny, 0.72);
            if let Ok(p) = needle.build() {
                let ncol = lerp_color(pal.accent, Hsla::white(), lerp_f32(0.08, 0.45, d));
                self.window
                    .paint_path(p, ncol.alpha(lerp_f32(0.58, 0.68, d)));
            }
            let tip_col = lerp_color(pal.accent, Hsla::white(), lerp_f32(0.16, 0.65, d));
            self.window.paint_quad(PaintQuad {
                bounds: Bounds::new(point(px(nx - 2.5), px(ny - 2.5)), size(px(5.0), px(5.0))),
                corner_radii: Corners::all(px(2.5)),
                background: tip_col.into(),
                border_widths: Edges::default(),
                border_color: transparent_black(),
                border_style: BorderStyle::Solid,
            });
        }

        // Center origin pivot jewel
        self.window.paint_quad(PaintQuad {
            bounds: Bounds::new(
                point(px(center_x - 2.5), px(center_y - 2.5)),
                size(px(5.0), px(5.0)),
            ),
            corner_radii: Corners::all(px(2.5)),
            background: pal.accent.alpha(0.88).into(),
            border_widths: Edges::default(),
            border_color: transparent_black(),
            border_style: BorderStyle::Solid,
        });

        // 5. Interactive hover azimuth probe inside the polar semicircle
        if let Some(hp) = hover_pos {
            let mx: f32 = hp.x.into();
            let my: f32 = hp.y.into();
            let dx = mx - center_x;
            let dy = center_y - my;
            let dist = (dx * dx + dy * dy).sqrt();
            if dy >= -6.0 && dist >= 8.0 && dist <= r_max + 14.0 {
                let ang = dx.atan2(dy.max(0.001)).clamp(-FRAC_PI_2, FRAC_PI_2);
                let bin_f = ((ang + FRAC_PI_2) / PI) * ((STEREO_BINS - 1) as f32);
                let bin_idx = (bin_f.round() as isize).clamp(0, (STEREO_BINS - 1) as isize) as usize;
                let snapped_ang = stereo_bin_angle_rad(bin_idx);
                let (s_a, c_a) = polar_unit_vecs()[bin_idx];
                let (rx, ry) = (center_x + r_max * s_a, center_y - r_max * c_a);

                let mut ray = PathBuilder::fill();
                push_line_ribbon(&mut ray, center_x, center_y, rx, ry, 0.55);
                if let Ok(p) = ray.build() {
                    self.window
                        .paint_path(p, pal.accent.alpha(lerp_f32(0.55, 0.65, d)));
                }

                let rr = r_tot[bin_idx] * r_max;
                let (px_pt, py_pt) = (center_x + rr * s_a, center_y - rr * c_a);
                self.window.paint_quad(PaintQuad {
                    bounds: Bounds::new(
                        point(px(px_pt - 2.5), px(py_pt - 2.5)),
                        size(px(5.0), px(5.0)),
                    ),
                    corner_radii: Corners::all(px(2.5)),
                    background: lerp_color(pal.accent, Hsla::white(), 0.45).into(),
                    border_widths: Edges::default(),
                    border_color: transparent_black(),
                    border_style: BorderStyle::Solid,
                });

                let az_str = format_azimuth_deg(snapped_ang.to_degrees());
                let tot_db = state.total[bin_idx];
                let dom_band = if state.low[bin_idx] >= state.mid[bin_idx]
                    && state.low[bin_idx] >= state.high[bin_idx]
                {
                    "LOW"
                } else if state.mid[bin_idx] >= state.high[bin_idx] {
                    "MID"
                } else {
                    "HIGH"
                };
                let readout = if tot_db > floor + 0.5 {
                    format!("{az_str}  ·  {tot_db:.1} dB  ·  {dom_band}")
                } else {
                    format!("{az_str}  ·  — dB")
                };

                let run = TextRun {
                    len: readout.len(),
                    font: self.font_bold.clone(),
                    color: pal.text,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let shaped = self
                    .window
                    .text_system()
                    .shape_line(readout.into(), px(10.0), &[run], None);
                let tw: f32 = shaped.width.into();
                let pill_w = tw + 14.0;
                let pill_h = 19.0_f32;
                let pill_x = (center_x - pill_w * 0.5)
                    .clamp(pill_bounds_x.0, (pill_bounds_x.1 - pill_w).max(pill_bounds_x.0));

                self.window.paint_quad(PaintQuad {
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
                    point(px(pill_x + 7.0), px(pill_y + 3.0)),
                    px(13.0),
                    TextAlign::Left,
                    None,
                    self.window,
                    self.cx,
                );
            }
        }
    }

    fn paint_phase_block(&mut self, x: f32, y: f32, w: f32) -> f32 {
        let corr_val = self.state.correlation;
        let corr_col = if self.sig_active {
            corr_color(corr_val, self.pal)
        } else {
            self.pal.muted
        };
        let corr_str: SharedString = if self.sig_active {
            format!("{corr_val:+.2}").into()
        } else {
            "—".into()
        };
        self.draw_text(true, 9.5, self.pal.muted, "PHASE CORRELATION", x, y, StereoTextAlign::Left);
        self.draw_text(true, 10.5, corr_col, corr_str, x + w, y - 0.5, StereoTextAlign::Right);
        self.paint_bipolar_bar(x, y + 15.0, w, 9.0, corr_val, corr_col);
        self.draw_text(false, 8.5, self.pal.danger.alpha(0.75), "-1", x, y + 27.0, StereoTextAlign::Left);
        self.draw_text(false, 8.5, self.pal.muted, "0", x + w * 0.5, y + 27.0, StereoTextAlign::Center);
        self.draw_text(false, 8.5, self.pal.accent.alpha(0.85), "+1", x + w, y + 27.0, StereoTextAlign::Right);
        y + 38.0
    }

    fn paint_balance_block(&mut self, x: f32, y: f32, w: f32) -> f32 {
        let bal_str: SharedString = if self.sig_active {
            format_balance_label(self.state.balance)
        } else {
            "—".into()
        };
        self.draw_text(true, 9.5, self.pal.muted, "L / R BALANCE", x, y, StereoTextAlign::Left);
        self.draw_text(true, 10.0, self.pal.accent, bal_str, x + w, y - 0.5, StereoTextAlign::Right);
        self.paint_bipolar_bar(x, y + 15.0, w, 8.0, self.state.balance, self.pal.accent);
        self.draw_text(false, 8.5, self.pal.muted, "L", x, y + 26.0, StereoTextAlign::Left);
        self.draw_text(false, 8.5, self.pal.muted, "C", x + w * 0.5, y + 26.0, StereoTextAlign::Center);
        self.draw_text(false, 8.5, self.pal.muted, "R", x + w, y + 26.0, StereoTextAlign::Right);
        y + 37.0
    }

    fn paint_width_block(&mut self, x: f32, y: f32, w: f32) -> f32 {
        let wid_pct = (self.state.width * 100.0).round() as i32;
        let wid_col = if !self.sig_active {
            self.pal.muted
        } else if self.state.width > 1.15 {
            self.pal.amber
        } else {
            self.pal.accent
        };
        let wid_tag: SharedString = if !self.sig_active {
            "—".into()
        } else if wid_pct <= 6 {
            format!("{wid_pct}% MONO").into()
        } else if wid_pct > 115 {
            format!("{wid_pct}% WIDE").into()
        } else {
            format!("{wid_pct}%").into()
        };
        self.draw_text(true, 9.5, self.pal.muted, "STEREO WIDTH", x, y, StereoTextAlign::Left);
        self.draw_text(true, 10.0, wid_col, wid_tag, x + w, y - 0.5, StereoTextAlign::Right);
        self.paint_unipolar_bar(
            x,
            y + 15.0,
            w,
            8.0,
            if self.sig_active {
                (self.state.width / 1.5).clamp(0.0, 1.0)
            } else {
                0.0
            },
            self.pal.accent_dim,
            wid_col,
        );
        y + 27.0
    }

    fn paint_ms_block(&mut self, x: f32, y: f32, w: f32) -> f32 {
        let m_db = 20.0 * (self.state.rms_m + 1e-9).log10();
        let s_db = 20.0 * (self.state.rms_s + 1e-9).log10();
        let m_frac = if self.sig_active {
            ((m_db + 54.0) / 54.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let s_frac = if self.sig_active {
            ((s_db + 54.0) / 54.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let bar_w = (w - 30.0).max(40.0);

        self.draw_text(true, 9.0, self.pal.muted, "MID", x, y, StereoTextAlign::Left);
        self.paint_unipolar_bar(x + 30.0, y + 2.0, bar_w, 7.0, m_frac, self.pal.accent_dim, self.pal.accent);
        self.draw_text(true, 9.0, self.pal.muted, "SIDE", x, y + 15.0, StereoTextAlign::Left);
        self.paint_unipolar_bar(
            x + 30.0,
            y + 17.0,
            bar_w,
            7.0,
            s_frac,
            self.pal.amber.alpha(0.65),
            self.pal.amber,
        );
        y + 29.0
    }

    fn paint_band_phase_block(&mut self, x: f32, y: f32, w: f32, row_h: f32) -> f32 {
        let high_col = high_band_color(self.pal);
        self.draw_text(true, 9.0, self.pal.muted, "BAND PHASE", x, y, StereoTextAlign::Left);
        let mut cur_y = y + 15.0;
        for (lbl, band_col, cval) in [
            ("LOW   20–250 Hz", self.pal.amber, self.state.corr_low),
            ("MID  250–2.5 kHz", self.pal.accent, self.state.corr_mid),
            ("HIGH 2.5–20 kHz", high_col, self.state.corr_high),
        ] {
            self.window.paint_quad(PaintQuad {
                bounds: Bounds::new(point(px(x), px(cur_y + 2.5)), size(px(7.0), px(7.0))),
                corner_radii: Corners::all(px(3.5)),
                background: band_col.into(),
                border_widths: Edges::default(),
                border_color: transparent_black(),
                border_style: BorderStyle::Solid,
            });
            self.draw_text(false, 9.0, self.pal.muted, lbl, x + 12.0, cur_y, StereoTextAlign::Left);
            let c_txt: SharedString = if self.sig_active {
                format!("{cval:+.2}").into()
            } else {
                "—".into()
            };
            let cc = if self.sig_active {
                corr_color(cval, self.pal)
            } else {
                self.pal.muted
            };
            self.draw_text(true, 9.5, cc, c_txt, x + w, cur_y, StereoTextAlign::Right);
            cur_y += row_h;
        }
        cur_y
    }

    fn paint_compact_footer(&mut self, x: f32, y: f32, w: f32) {
        let corr_val = self.state.correlation;
        let corr_col = if self.sig_active {
            corr_color(corr_val, self.pal)
        } else {
            self.pal.muted
        };
        let bar_x = x + 16.0;
        let bar_w = (w - 32.0).max(52.0);

        self.draw_text(false, 8.5, self.pal.danger.alpha(0.8), "-1", x, y - 1.0, StereoTextAlign::Left);
        self.paint_bipolar_bar(bar_x, y, bar_w, 8.5, corr_val, corr_col);
        self.draw_text(false, 8.5, self.pal.accent.alpha(0.85), "+1", x + w, y - 1.0, StereoTextAlign::Right);

        let row_y = y + 15.0;
        let c_str: SharedString = if self.sig_active {
            format!("Φ {corr_val:+.2}").into()
        } else {
            "Φ —".into()
        };
        let w_str: SharedString = if self.sig_active {
            format!("W {}%", (self.state.width * 100.0).round() as i32).into()
        } else {
            "W —".into()
        };
        let b_str: SharedString = if self.sig_active {
            format!("BAL {}", format_balance_label(self.state.balance)).into()
        } else {
            "BAL —".into()
        };
        self.draw_text(true, 9.5, corr_col, c_str, x, row_y, StereoTextAlign::Left);
        self.draw_text(
            true,
            9.5,
            if self.sig_active && self.state.width > 1.15 {
                self.pal.amber
            } else {
                self.pal.text.alpha(0.85)
            },
            w_str,
            x + w * 0.5,
            row_y,
            StereoTextAlign::Center,
        );
        self.draw_text(true, 9.5, self.pal.muted, b_str, x + w, row_y, StereoTextAlign::Right);
    }
}

/// Renders the Polar Multi-Band Stereo Field instrument in aspect-adaptive `SPLIT` layouts:
/// - `StereoLayout::SideColumn`: radar + cohesive attached telemetry stack (auto-expands from
///   compact correlation bar on short windows up to full 5-block studio telemetry tower on tall windows,
///   vertically centered as one unit so there is never an empty void between radar and meters).
/// - `StereoLayout::BottomStrip`: wide horizontal 2:1 stereo strip beneath the spectrum (large polar
///   radar on the left + balanced 2-column full studio telemetry deck on the right).
pub fn render_stereo_canvas(
    state: Arc<StereoState>,
    hover_pos: Option<Point<Pixels>>,
    layout: StereoLayout,
    pal: Palette,
) -> impl IntoElement {
    canvas(
        move |bounds, _window, _cx| bounds,
        move |bounds, _, window, cx| {
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            if w <= 48.0 || h <= 48.0 {
                return;
            }

            let d = pal_darkness(pal);
            let ox: f32 = bounds.origin.x.into();
            let oy: f32 = bounds.origin.y.into();

            let mut font = window.text_style().font();
            font.family = FONT_MONO.into();
            let mut font_bold = font.clone();
            font_bold.weight = FontWeight::BOLD;
            let sig_active = state.rms > 2e-4;

            let mut painter = StereoPainter {
                window,
                cx,
                state: &state,
                sig_active,
                font: &font,
                font_bold: &font_bold,
                pal,
                d,
            };

            match layout {
                StereoLayout::BottomStrip => {
                    // Wide horizontal strip (tall/square window): big 2:1 polar radar on left
                    // + 2-column full telemetry deck on right (zero empty vertical/horizontal voids).
                    let pad_x = 12.0_f32;
                    let pad_top = 18.0_f32;
                    let pad_bot = 14.0_f32;
                    let avail_h = (h - pad_top - pad_bot).max(60.0);

                    let two_col = w >= 680.0;
                    let radar_zone_w = if two_col {
                        (w * 0.42).clamp(240.0, (avail_h * 2.35).max(260.0))
                    } else {
                        (w * 0.52).clamp(210.0, 340.0)
                    };
                    let r_max = ((radar_zone_w - 32.0) * 0.46)
                        .min(avail_h * 0.90)
                        .max(48.0);
                    let center_x = ox + pad_x + radar_zone_w * 0.5;
                    let center_y = oy + pad_top + (avail_h + r_max) * 0.5;

                    painter.paint_polar_radar(
                        hover_pos,
                        center_x,
                        center_y,
                        r_max,
                        (ox + pad_x, ox + pad_x + radar_zone_w),
                        oy + 2.0,
                        true,
                    );

                    // Vertical divider between radar and right telemetry deck
                    let div_x = ox + pad_x + radar_zone_w + 8.0;
                    painter.window.paint_quad(fill(
                        Bounds::new(point(px(div_x), px(oy + 10.0)), size(px(1.0), px(h - 20.0))),
                        pal.line.alpha(lerp_f32(0.65, 0.55, d)),
                    ));

                    let tx0 = div_x + 16.0;
                    let tw_total = (ox + w - pad_x - tx0).max(140.0);

                    if two_col && tw_total >= 340.0 {
                        let col_gap = 22.0_f32;
                        let col_w = (tw_total - col_gap) * 0.5;
                        let col1_x = tx0;
                        let col2_x = tx0 + col_w + col_gap;

                        // Left telemetry column (3 blocks: PHASE + BALANCE + WIDTH = ~126px)
                        let col1_h = 38.0 + 12.0 + 37.0 + 12.0 + 27.0;
                        let mut y1 = oy + ((h - col1_h) * 0.5).max(8.0);
                        y1 = painter.paint_phase_block(col1_x, y1, col_w);
                        y1 += 12.0;
                        y1 = painter.paint_balance_block(col1_x, y1, col_w);
                        y1 += 12.0;
                        let _ = painter.paint_width_block(col1_x, y1, col_w);

                        // Right telemetry column (MID/SIDE + divider + BAND PHASE = ~108px)
                        let col2_h = 29.0 + 16.0 + 15.0 + 16.0 * 3.0;
                        let mut y2 = oy + ((h - col2_h) * 0.5).max(8.0);
                        y2 = painter.paint_ms_block(col2_x, y2, col_w);
                        y2 += 8.0;
                        painter.window.paint_quad(fill(
                            Bounds::new(point(px(col2_x), px(y2)), size(px(col_w), px(1.0))),
                            pal.line.alpha(0.55),
                        ));
                        y2 += 9.0;
                        let _ = painter.paint_band_phase_block(col2_x, y2, col_w, 16.0);
                    } else {
                        // Single telemetry column on narrower square windows
                        let stack_h = 38.0 + 10.0 + 37.0 + 10.0 + 27.0 + 10.0 + 29.0;
                        let mut y = oy + ((h - stack_h) * 0.5).max(6.0);
                        y = painter.paint_phase_block(tx0, y, tw_total);
                        y += 10.0;
                        y = painter.paint_balance_block(tx0, y, tw_total);
                        y += 10.0;
                        y = painter.paint_width_block(tx0, y, tw_total);
                        if y + 32.0 <= oy + h {
                            y += 10.0;
                            let _ = painter.paint_ms_block(tx0, y, tw_total);
                        }
                    }
                }

                StereoLayout::SideColumn => {
                    // Side column beside spectrum: radar + attached telemetry rendered as ONE
                    // cohesive vertically balanced studio unit (zero floating void!).
                    let pad_x = 12.0_f32;
                    let inner_w = (w - pad_x * 2.0).max(80.0);
                    let r_w_cap = (inner_w * 0.445).max(36.0);
                    let radar_head = 20.0_f32; // room for top "C" label
                    let radar_foot = 10.0_f32; // baseline clearance

                    // Pick the richest telemetry tier that fits comfortably right below the radar
                    // without shrinking the radar unnecessarily.
                    let r_full = r_w_cap.min((h - 268.0 - radar_head - radar_foot).max(0.0)).max(0.0);
                    let r_med = r_w_cap.min((h - 172.0 - radar_head - radar_foot).max(0.0)).max(0.0);

                    let tier = if r_full >= r_w_cap * 0.82 && r_full >= 88.0 {
                        3u8
                    } else if r_med >= r_w_cap * 0.78 && r_med >= 80.0 {
                        2u8
                    } else {
                        1u8
                    };

                    let (r_max, telem_h) = match tier {
                        3 => (r_full, 244.0_f32),
                        2 => (r_med, 146.0_f32),
                        _ => {
                            let r = r_w_cap.min((h - 62.0 - radar_head - radar_foot).max(40.0));
                            (r, 40.0_f32)
                        }
                    };

                    let gap_below_radar = if tier == 1 { 12.0 } else { 16.0 };
                    let unit_h = radar_head + r_max + radar_foot + gap_below_radar + telem_h;
                    let top_y = oy + ((h - unit_h) * 0.42).max(4.0);

                    let center_x = ox + w * 0.5;
                    let center_y = top_y + radar_head + r_max;

                    painter.paint_polar_radar(
                        hover_pos,
                        center_x,
                        center_y,
                        r_max,
                        (ox + 6.0, ox + w - 6.0),
                        oy + 2.0,
                        tier >= 2,
                    );

                    let tx = ox + pad_x;
                    let ty = center_y + radar_foot + gap_below_radar;

                    match tier {
                        3 => {
                            let mut y = ty;
                            y = painter.paint_phase_block(tx, y, inner_w);
                            y += 11.0;
                            y = painter.paint_balance_block(tx, y, inner_w);
                            y += 11.0;
                            y = painter.paint_width_block(tx, y, inner_w);
                            y += 10.0;
                            y = painter.paint_ms_block(tx, y, inner_w);
                            y += 8.0;
                            painter.window.paint_quad(fill(
                                Bounds::new(point(px(tx), px(y)), size(px(inner_w), px(1.0))),
                                pal.line.alpha(0.55),
                            ));
                            y += 9.0;
                            let _ = painter.paint_band_phase_block(tx, y, inner_w, 15.0);
                        }
                        2 => {
                            let mut y = ty;
                            y = painter.paint_phase_block(tx, y, inner_w);
                            y += 11.0;
                            y = painter.paint_balance_block(tx, y, inner_w);
                            y += 11.0;
                            y = painter.paint_width_block(tx, y, inner_w);
                            if y + 36.0 <= oy + h {
                                y += 9.0;
                                let _ = painter.paint_ms_block(tx, y, inner_w);
                            }
                        }
                        _ => {
                            painter.paint_compact_footer(tx, ty, inner_w);
                        }
                    }
                }
            }
        },
    )
    .size_full()
}

#[cfg(test)]
mod tests {
    use super::{AnalyzerViewMode, StereoFrame, StereoState, stereo_bin_angle_rad};

    #[test]
    fn analyzer_view_mode_roundtrip_legacy_fallback_and_toggle() {
        assert_eq!(AnalyzerViewMode::default(), AnalyzerViewMode::Spectrum);
        assert_eq!(AnalyzerViewMode::from_str("unknown"), AnalyzerViewMode::Spectrum);
        assert_eq!(AnalyzerViewMode::from_str("stereo"), AnalyzerViewMode::Split);
        assert_eq!(AnalyzerViewMode::from_str("field"), AnalyzerViewMode::Split);
        for &mode in &AnalyzerViewMode::ALL {
            assert_eq!(AnalyzerViewMode::from_str(mode.as_str()), mode);
            assert!(!mode.label().is_empty());
            assert!(!mode.short_label().is_empty());
        }
        assert_eq!(AnalyzerViewMode::Spectrum.next(), AnalyzerViewMode::Split);
        assert_eq!(AnalyzerViewMode::Split.next(), AnalyzerViewMode::Spectrum);
        assert!(!AnalyzerViewMode::Spectrum.shows_stereo());
        assert!(AnalyzerViewMode::Split.shows_stereo());
    }

    #[test]
    fn stereo_bin_angles_align_cardinal_directions_to_exact_indices() {
        assert!((stereo_bin_angle_rad(0).to_degrees() - (-90.0)).abs() < 1e-4);
        assert!((stereo_bin_angle_rad(16).to_degrees() - (-45.0)).abs() < 1e-4);
        assert!(stereo_bin_angle_rad(32).to_degrees().abs() < 1e-4);
        assert!((stereo_bin_angle_rad(48).to_degrees() - 45.0).abs() < 1e-4);
        assert!((stereo_bin_angle_rad(64).to_degrees() - 90.0).abs() < 1e-4);
    }

    #[test]
    fn stereo_state_snaps_instantly_and_settles_to_zero_cpu_when_stopped() {
        let mut st = StereoState::new(-72.0);
        assert!(st.settled);

        let mut frame = StereoFrame::default();
        frame.total_db[32] = -6.0;
        frame.mid_db[32] = -6.0;
        frame.correlation = 0.95;
        frame.balance = 0.5;
        frame.width = 0.45;
        frame.rms_m = 0.5;
        frame.rms_s = 0.14;

        // Single-frame attack must already reach >95% of transient jump
        st.step(1.0 / 60.0, true, &frame, 0.35);
        assert!(!st.settled);
        assert!(
            st.total[32] > -10.0,
            "1-frame transient attack should snap near target -6 dB, got {}",
            st.total[32]
        );
        assert!(st.balance > 0.3, "directional needle should react rapidly: {}", st.balance);
        assert!(st.peak[32] >= st.total[32]);

        // Stop playback and advance 3 seconds -> must decay completely and set settled = true
        for _ in 0..240 {
            st.step(1.0 / 60.0, false, &StereoFrame::default(), 0.0);
        }
        assert!(st.settled, "StereoState must settle to 0% CPU idle after playback stops");
        assert_eq!(st.total[32], -72.0);
        assert_eq!(st.peak[32], -72.0);
        assert_eq!(st.correlation, 0.0);
    }
}

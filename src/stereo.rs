use std::f32::consts::{FRAC_PI_2, PI};
use std::sync::Arc;

use gpui_kit::*;

use crate::fonts::FONT_MONO;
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

const POLAR_PEAK_HOLD_SECS: f32 = 0.45;
const POLAR_PEAK_GRAV_DB_S2: f32 = 115.0;
const POLAR_PEAK_MAX_VEL: f32 = 150.0;

/// Analyzer card display mode (persisted in `settings.json`, cycled via card toggle, Settings menu, or `V`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AnalyzerViewMode {
    #[default]
    Spectrum,
    Split,
    Stereo,
}

impl AnalyzerViewMode {
    pub const ALL: [Self; 3] = [Self::Spectrum, Self::Split, Self::Stereo];

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "split" => Self::Split,
            "stereo" | "field" => Self::Stereo,
            _ => Self::Spectrum,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Spectrum => "spectrum",
            Self::Split => "split",
            Self::Stereo => "stereo",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Spectrum => "Spectrum",
            Self::Split => "Split (Spectrum + Field)",
            Self::Stereo => "Stereo Field",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Spectrum => "SPEC",
            Self::Split => "SPLIT",
            Self::Stereo => "FIELD",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Spectrum => Self::Split,
            Self::Split => Self::Stereo,
            Self::Stereo => Self::Spectrum,
        }
    }

    #[inline]
    pub fn shows_spectrum(self) -> bool {
        !matches!(self, Self::Stereo)
    }

    #[inline]
    pub fn shows_stereo(self) -> bool {
        !matches!(self, Self::Spectrum)
    }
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

/// Smoothed UI display state for the Polar Stereo Field + Phase Correlation meters.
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
    pub has_content: bool,
    pub settled: bool,
}

impl StereoState {
    pub fn new(db_floor: f32) -> Self {
        let floor = normalize_floor(db_floor);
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
            has_content: false,
            settled: true,
        }
    }

    pub fn set_db_floor(&mut self, floor: f32) {
        let floor = normalize_floor(floor);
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

    pub fn step(
        &mut self,
        dt: f32,
        playing: bool,
        has_content: bool,
        frame: &StereoFrame,
        rms: f32,
    ) {
        let dt = dt.clamp(0.001, 0.1);
        let floor = self.db_floor;
        self.has_content = has_content;
        let eff_rms = if playing { rms } else { 0.0 };
        let has_signal = playing && eff_rms > 1e-6;
        if has_signal {
            self.settled = false;
        }

        // Crisp attack + fluid musical release for polar petals, steadier smoothing for needle gauges
        let k_atk = 1.0 - (1.0 - 0.86_f32).powf(dt * 60.0);
        let k_rel = 1.0 - (1.0 - 0.18_f32).powf(dt * 60.0);
        let k_gauge = 1.0 - (1.0 - 0.18_f32).powf(dt * 60.0);
        let k_decay = 1.0 - (1.0 - 0.14_f32).powf(dt * 60.0);

        let target_corr = if has_signal { frame.correlation } else { 0.0 };
        let target_cl = if has_signal { frame.corr_low } else { 0.0 };
        let target_cm = if has_signal { frame.corr_mid } else { 0.0 };
        let target_ch = if has_signal { frame.corr_high } else { 0.0 };
        let target_bal = if has_signal { frame.balance } else { 0.0 };
        let target_wid = if has_signal { frame.width } else { 0.0 };
        let target_m = if has_signal { frame.rms_m } else { 0.0 };
        let target_s = if has_signal { frame.rms_s } else { 0.0 };

        let kg = if has_signal { k_gauge } else { k_decay };
        self.correlation += (target_corr - self.correlation) * kg;
        self.corr_low += (target_cl - self.corr_low) * kg;
        self.corr_mid += (target_cm - self.corr_mid) * kg;
        self.corr_high += (target_ch - self.corr_high) * kg;
        self.balance += (target_bal - self.balance) * kg;
        self.width += (target_wid - self.width) * kg;
        self.rms_m += (target_m - self.rms_m) * kg;
        self.rms_s += (target_s - self.rms_s) * kg;
        self.rms += (eff_rms - self.rms) * kg;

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
fn normalize_floor(db_floor: f32) -> f32 {
    if (db_floor - (-60.0)).abs() < 1.0 {
        -60.0
    } else if (db_floor - (-96.0)).abs() < 1.0 {
        -96.0
    } else {
        -72.0
    }
}

/// Maps calibrated polar sector dBFS to `[0.0, 1.0]` radial radius using the active dynamic range
/// with slight headroom tuning so `-18 LUFS` masters fill ~65–85% of the stage while quiet passages
/// remain gracefully legible.
#[inline]
fn polar_db_to_radius(db: f32, db_floor: f32, visual_lift_db: f32) -> f32 {
    let eff_floor = if db_floor <= -90.0 {
        -84.0
    } else if db_floor >= -64.0 {
        -56.0
    } else {
        -66.0
    };
    let eff_ceil = -4.0_f32;
    let shifted = db + visual_lift_db;
    if shifted <= eff_floor {
        return 0.0;
    }
    let norm = ((shifted - eff_floor) / (eff_ceil - eff_floor)).clamp(0.0, 1.0);
    norm.powf(1.12)
}

/// Mild 3-tap angular smoothing `[0.16, 0.68, 0.16]` on visual radii so multi-band petals form
/// fluid acoustic lobes while keeping centered mono spikes razor-sharp.
fn smooth_radii(src: &[f32; STEREO_BINS]) -> [f32; STEREO_BINS] {
    let mut out = [0.0_f32; STEREO_BINS];
    for i in 0..STEREO_BINS {
        let prev = if i > 0 { src[i - 1] } else { src[i] };
        let next = if i + 1 < STEREO_BINS { src[i + 1] } else { src[i] };
        out[i] = 0.16 * prev + 0.68 * src[i] + 0.16 * next;
    }
    out
}

#[inline]
fn polar_xy(cx: f32, cy: f32, r: f32, angle_rad: f32) -> (f32, f32) {
    (cx + r * angle_rad.sin(), cy - r * angle_rad.cos())
}

/// Appends a closed wedge/sector fill from `(cx, cy)` spanning `[ang0, ang1]` at radius `r`.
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

/// Appends an analytical Slug-AA circular arc ribbon of radius `r` and half-width `hw`.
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

/// Appends a crisp anti-aliased line segment quad of half-width `hw` into a `PathBuilder::fill()`.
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

/// Appends a continuous ribbon outline along a polyline `pts` using clamped vertex normals.
fn push_polyline_ribbon(pb: &mut PathBuilder, pts: &[(f32, f32)], hw: f32) {
    let n = pts.len();
    if n < 2 {
        return;
    }
    let mut normals = Vec::with_capacity(n);
    for i in 0..n {
        let (dx, dy) = if i == 0 {
            (pts[1].0 - pts[0].0, pts[1].1 - pts[0].1)
        } else if i == n - 1 {
            (pts[n - 1].0 - pts[n - 2].0, pts[n - 1].1 - pts[n - 2].1)
        } else {
            let a0 = (pts[i].0 - pts[i - 1].0, pts[i].1 - pts[i - 1].1);
            let l0 = (a0.0 * a0.0 + a0.1 * a0.1).sqrt().max(1e-4);
            let a1 = (pts[i + 1].0 - pts[i].0, pts[i + 1].1 - pts[i].1);
            let l1 = (a1.0 * a1.0 + a1.1 * a1.1).sqrt().max(1e-4);
            (a0.0 / l0 + a1.0 / l1, a0.1 / l0 + a1.1 / l1)
        };
        let len = (dx * dx + dy * dy).sqrt();
        if len < 1e-4 {
            normals.push((0.0, -hw));
        } else {
            normals.push((-dy / len * hw, dx / len * hw));
        }
    }
    pb.move_to(point(px(pts[0].0 + normals[0].0), px(pts[0].1 + normals[0].1)));
    for i in 1..n {
        pb.line_to(point(px(pts[i].0 + normals[i].0), px(pts[i].1 + normals[i].1)));
    }
    for i in (0..n).rev() {
        pb.line_to(point(px(pts[i].0 - normals[i].0), px(pts[i].1 - normals[i].1)));
    }
    pb.close();
}

/// Builds a closed polar fan polygon from `(cx, cy)` through the 65 angular vertices.
fn build_polar_fan_path(cx: f32, cy: f32, radius: f32, radii: &[f32; STEREO_BINS]) -> Option<(gpui_kit::Path, Vec<(f32, f32)>)> {
    let mut pts = Vec::with_capacity(STEREO_BINS);
    let mut any = false;
    for (i, &rn) in radii.iter().enumerate() {
        if rn > 0.004 {
            any = true;
        }
        let a = stereo_bin_angle_rad(i);
        pts.push(polar_xy(cx, cy, rn * radius, a));
    }
    if !any {
        return None;
    }
    let mut pb = PathBuilder::fill();
    pb.move_to(point(px(cx), px(cy)));
    for &(x, y) in &pts {
        pb.line_to(point(px(x), px(y)));
    }
    pb.close();
    pb.build().ok().map(|p| (p, pts))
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

fn format_balance_label(bal: f32) -> String {
    let pct = (bal.abs() * 100.0).round() as i32;
    if pct <= 1 {
        "C".to_string()
    } else if bal < 0.0 {
        format!("L {pct}%")
    } else {
        format!("R {pct}%")
    }
}

fn format_azimuth_deg(deg: f32) -> String {
    let a = deg.round() as i32;
    if a.abs() <= 1 {
        "C 0°".to_string()
    } else if a < -45 {
        format!("-S {}°", -a)
    } else if a > 45 {
        format!("+S {a}°")
    } else if a < 0 {
        format!("L {}°", -a)
    } else {
        format!("R {a}°")
    }
}

fn paint_text(
    window: &mut Window,
    cx: &mut App,
    font: &Font,
    size_px: f32,
    color: Hsla,
    text: &str,
    x: f32,
    y: f32,
    align_center: bool,
) -> f32 {
    let run = TextRun {
        len: text.len(),
        font: font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = window
        .text_system()
        .shape_line(text.to_string().into(), px(size_px), &[run], None);
    let tw: f32 = shaped.width.into();
    let tx = if align_center { x - tw * 0.5 } else { x };
    let _ = shaped.paint(
        point(px(tx), px(y)),
        px(size_px + 3.0),
        TextAlign::Left,
        None,
        window,
        cx,
    );
    tw
}

fn paint_text_right(
    window: &mut Window,
    cx: &mut App,
    font: &Font,
    size_px: f32,
    color: Hsla,
    text: &str,
    right_x: f32,
    y: f32,
) -> f32 {
    let run = TextRun {
        len: text.len(),
        font: font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = window
        .text_system()
        .shape_line(text.to_string().into(), px(size_px), &[run], None);
    let tw: f32 = shaped.width.into();
    let _ = shaped.paint(
        point(px(right_x - tw), px(y)),
        px(size_px + 3.0),
        TextAlign::Left,
        None,
        window,
        cx,
    );
    tw
}

/// Paints a recessed glacial bipolar meter bar (`-1` .. `0` .. `+1`) used for Phase Correlation and Balance.
#[allow(clippy::too_many_arguments)]
fn paint_bipolar_bar(
    window: &mut Window,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    value: f32,
    active: bool,
    fill_col: Hsla,
    pal: Palette,
) {
    let d = pal_darkness(pal);
    let trough_top = lerp_color(
        lerp_color(pal.bg, pal.line, 0.34),
        lerp_color(pal.bg, Hsla::black(), 0.36),
        d,
    );
    let trough_bot = lerp_color(
        lerp_color(pal.panel_alt, pal.bg, 0.25),
        lerp_color(pal.panel, pal.bg, 0.45),
        d,
    );
    let r = px(h * 0.48);

    window.paint_quad(PaintQuad {
        bounds: Bounds::new(point(px(x), px(y)), size(px(w), px(h))),
        corner_radii: Corners::all(r),
        background: linear_gradient(
            180.0,
            linear_color_stop(trough_top, 0.0),
            linear_color_stop(trough_bot, 1.0),
        ),
        border_widths: Edges::default(),
        border_color: transparent_black(),
        border_style: BorderStyle::Solid,
    });

    let inner_x = x + 1.0;
    let inner_y = y + 1.0;
    let inner_w = (w - 2.0).max(2.0);
    let inner_h = (h - 2.0).max(2.0);
    let mid_x = inner_x + inner_w * 0.5;

    // Subtle zone divider ticks (-0.5, 0, +0.5)
    let tick_col = pal.muted.alpha(lerp_f32(0.35, 0.30, d));
    for frac in [0.25_f32, 0.50, 0.75] {
        let tx = (inner_x + inner_w * frac).round();
        let tw = if (frac - 0.5).abs() < 0.01 { 1.5 } else { 1.0 };
        window.paint_quad(fill(
            Bounds::new(point(px(tx - tw * 0.5), px(inner_y)), size(px(tw), px(inner_h))),
            if (frac - 0.5).abs() < 0.01 {
                pal.muted.alpha(0.55)
            } else {
                tick_col
            },
        ));
    }

    if active {
        let v = value.clamp(-1.0, 1.0);
        let cur_x = mid_x + v * (inner_w * 0.5);
        let fx0 = mid_x.min(cur_x);
        let fw = (cur_x - mid_x).abs();
        if fw > 0.8 {
            window.paint_quad(PaintQuad {
                bounds: Bounds::new(point(px(fx0), px(inner_y)), size(px(fw), px(inner_h))),
                corner_radii: Corners::all(px(inner_h * 0.45)),
                background: fill_col.alpha(lerp_f32(0.75, 0.82, d)).into(),
                border_widths: Edges::default(),
                border_color: transparent_black(),
                border_style: BorderStyle::Solid,
            });
        }
        // Bright needle cursor bead
        let bead_w = 3.0_f32;
        let bx = (cur_x - bead_w * 0.5).clamp(inner_x, inner_x + inner_w - bead_w);
        let bead_col = lerp_color(fill_col, Hsla::white(), lerp_f32(0.18, 0.50, d));
        window.paint_quad(PaintQuad {
            bounds: Bounds::new(point(px(bx), px(inner_y - 0.5)), size(px(bead_w), px(inner_h + 1.0))),
            corner_radii: Corners::all(px(1.5)),
            background: bead_col.into(),
            border_widths: Edges::default(),
            border_color: transparent_black(),
            border_style: BorderStyle::Solid,
        });
    }
}

/// Paints a recessed unipolar telemetry bar (`0.0 .. 1.0`).
#[allow(clippy::too_many_arguments)]
fn paint_unipolar_bar(
    window: &mut Window,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    frac: f32,
    fill_start: Hsla,
    fill_end: Hsla,
    pal: Palette,
) {
    let d = pal_darkness(pal);
    let trough_top = lerp_color(
        lerp_color(pal.bg, pal.line, 0.34),
        lerp_color(pal.bg, Hsla::black(), 0.36),
        d,
    );
    let trough_bot = lerp_color(
        lerp_color(pal.panel_alt, pal.bg, 0.25),
        lerp_color(pal.panel, pal.bg, 0.45),
        d,
    );
    window.paint_quad(PaintQuad {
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

    let inner_w = (w - 2.0).max(0.0);
    let inner_h = (h - 2.0).max(1.5);
    let f = frac.clamp(0.0, 1.0);
    if f > 0.004 && inner_w > 2.0 {
        let fw = (inner_w * f).max(inner_h * 0.7).min(inner_w);
        window.paint_quad(PaintQuad {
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

/// Renders the Polar Multi-Band Stereo Field instrument + Phase Correlation & spatial telemetry.
/// - `compact = true`: Split-mode right bay (radar + phase correlation bar + compact telemetry row).
/// - `compact = false`: Full-width flagship Stereo Field stage (large radar + studio telemetry sidebar).
pub fn render_stereo_canvas(
    state: Arc<StereoState>,
    hover_pos: Option<Point<Pixels>>,
    compact: bool,
    pal: Palette,
) -> impl IntoElement {
    canvas(
        move |bounds, _window, _cx| bounds,
        move |bounds, _, window, cx| {
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            if w <= 40.0 || h <= 40.0 {
                return;
            }

            let d = pal_darkness(pal);
            let ox: f32 = bounds.origin.x.into();
            let oy: f32 = bounds.origin.y.into();

            let mut font = window.text_style().font();
            font.family = FONT_MONO.into();
            let mut font_bold = font.clone();
            font_bold.weight = FontWeight::BOLD;

            // Layout split: Full mode places a dedicated 236 px studio telemetry panel on the right
            // whenever width >= 600 px; Split mode (or narrow window) stacks compact telemetry below.
            let show_sidebar = !compact && w >= 600.0;
            let sidebar_w = if show_sidebar {
                (w * 0.27).clamp(218.0, 268.0)
            } else {
                0.0
            };
            let sidebar_gap = if show_sidebar { 16.0 } else { 0.0 };

            let radar_x = ox + 8.0;
            let radar_w = (w - 16.0 - sidebar_w - sidebar_gap).max(80.0);
            let bottom_meter_h = if show_sidebar { 18.0 } else { 44.0 };
            let radar_top = oy + 18.0;
            let radar_h = (h - 22.0 - bottom_meter_h).max(56.0);

            let r_max = (radar_w * 0.445).min(radar_h * 0.88).max(34.0);
            let center_x = radar_x + radar_w * 0.5;
            // Vertically balance semicircle inside radar bay
            let center_y = radar_top + (radar_h + r_max) * 0.5;

            let high_col = high_band_color(pal);
            let mid_col = pal.accent;
            let low_col = pal.amber;

            // 1. Background stage shading: safe L..R stereo cone (-45°..+45°) vs outer ±S side wings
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
                    window.paint_path(path, pal.accent.alpha(lerp_f32(0.042, 0.052, d)));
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
                            .alpha(lerp_f32(0.04, 0.05, d) + anti_phase_pulse * 0.14)
                    } else {
                        pal.amber.alpha(lerp_f32(0.025, 0.032, d))
                    };
                    window.paint_path(path, wing_col);
                }
            }

            // 2. Precision etched polar reticle (concentric rings + azimuth spokes) in 2 batched Slug calls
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
                    window.paint_path(path, pal.grid);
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
                // Baseline (-90° .. +90°)
                push_line_ribbon(
                    &mut major_pb,
                    center_x - r_max,
                    center_y,
                    center_x + r_max,
                    center_y,
                    0.58,
                );
                // Major spokes: -45° (L), 0° (C), +45° (R)
                for &deg in &[-45.0_f32, 0.0, 45.0] {
                    let a = deg.to_radians();
                    let (ex, ey) = polar_xy(center_x, center_y, r_max, a);
                    push_line_ribbon(&mut major_pb, center_x, center_y, ex, ey, 0.52);
                }
                if let Ok(path) = major_pb.build() {
                    window.paint_path(path, pal.grid_major);
                }
            }

            // 3. Cardinal azimuth annotations (`-S`, `L`, `C`, `R`, `+S`)
            {
                let lbl_pad = if compact { 11.0 } else { 13.0 };
                let lbl_sz = if compact { 9.5 } else { 10.5 };
                let (cx_l, cy_l) = polar_xy(center_x, center_y, r_max + lbl_pad, -FRAC_PI_2 * 0.5);
                let (cx_r, cy_r) = polar_xy(center_x, center_y, r_max + lbl_pad, FRAC_PI_2 * 0.5);
                let (cx_c, cy_c) = polar_xy(center_x, center_y, r_max + lbl_pad - 1.0, 0.0);

                paint_text(window, cx, &font_bold, lbl_sz, pal.text.alpha(0.85), "C", cx_c, cy_c - 6.0, true);
                paint_text(window, cx, &font_bold, lbl_sz, pal.accent, "L", cx_l, cy_l - 6.0, true);
                paint_text(window, cx, &font_bold, lbl_sz, pal.accent, "R", cx_r, cy_r - 6.0, true);

                let side_lbl_col = pal.amber.alpha(lerp_f32(0.80, 0.72, d));
                paint_text(
                    window,
                    cx,
                    &font,
                    lbl_sz - 1.0,
                    side_lbl_col,
                    "-S",
                    center_x - r_max - 10.0,
                    center_y - 6.0,
                    true,
                );
                paint_text(
                    window,
                    cx,
                    &font,
                    lbl_sz - 1.0,
                    side_lbl_col,
                    "+S",
                    center_x + r_max + 10.0,
                    center_y - 6.0,
                    true,
                );

                // Subtle ring scale hint on the right baseline in Full mode (synced to active range)
                if !compact && r_max >= 110.0 {
                    let eff_floor = if state.db_floor <= -90.0 {
                        -84.0_f32
                    } else if state.db_floor >= -64.0 {
                        -56.0_f32
                    } else {
                        -66.0_f32
                    };
                    let eff_ceil = -4.0_f32;
                    let db_at = |rf: f32| -> i32 {
                        (eff_floor + rf.powf(1.0 / 1.12) * (eff_ceil - eff_floor)).round() as i32
                    };
                    let lbl_50 = format!("{}", db_at(0.50));
                    let lbl_75 = format!("{}", db_at(0.75));
                    for (rf, txt) in [
                        (0.50_f32, lbl_50.as_str()),
                        (0.75_f32, lbl_75.as_str()),
                        (1.00_f32, "-4dB"),
                    ] {
                        paint_text(
                            window,
                            cx,
                            &font,
                            8.5,
                            pal.muted.alpha(0.65),
                            txt,
                            center_x + r_max * rf - 2.0,
                            center_y + 3.0,
                            true,
                        );
                    }
                }
            }

            // 4. Compute smoothed display radii for Total, High, Mid, Low, and Peak contour
            let floor = state.db_floor;
            let mut raw_tot = [0.0_f32; STEREO_BINS];
            let mut raw_hi = [0.0_f32; STEREO_BINS];
            let mut raw_mid = [0.0_f32; STEREO_BINS];
            let mut raw_lo = [0.0_f32; STEREO_BINS];
            let mut raw_pk = [0.0_f32; STEREO_BINS];

            for i in 0..STEREO_BINS {
                raw_tot[i] = polar_db_to_radius(state.total[i], floor, 0.0);
                // Gentle perceptual visual balance for the 3 band overlays (pink-spectrum tilt compensation)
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

            // 4a. Unified translucent total stereo energy aura
            if let Some((fan, _)) = build_polar_fan_path(center_x, center_y, r_max, &r_tot) {
                let grad = linear_gradient(
                    180.0,
                    linear_color_stop(pal.accent.alpha(lerp_f32(0.16, 0.18, d)), 0.0),
                    linear_color_stop(pal.accent_dim.alpha(lerp_f32(0.03, 0.04, d)), 1.0),
                );
                window.paint_path(fan, grad);
            }

            // 4b. High-band crystal bloom (widest airy sheen, drawn beneath Mid/Low)
            if let Some((fan, pts)) = build_polar_fan_path(center_x, center_y, r_max, &r_hi) {
                window.paint_path(fan, high_col.alpha(lerp_f32(0.16, 0.18, d)));
                let mut stroke = PathBuilder::fill();
                push_polyline_ribbon(&mut stroke, &pts, 0.65);
                if let Ok(sp) = stroke.build() {
                    window.paint_path(sp, high_col.alpha(lerp_f32(0.62, 0.68, d)));
                }
            }

            // 4c. Mid-band glacial frost cyan petal (primary melodic soundstage)
            if let Some((fan, pts)) = build_polar_fan_path(center_x, center_y, r_max, &r_mid) {
                window.paint_path(fan, mid_col.alpha(lerp_f32(0.24, 0.28, d)));
                let mut stroke = PathBuilder::fill();
                push_polyline_ribbon(&mut stroke, &pts, 0.80);
                if let Ok(sp) = stroke.build() {
                    window.paint_path(sp, mid_col.alpha(lerp_f32(0.84, 0.90, d)));
                }
            }

            // 4d. Low-band concert amber anchor (bass & foundation)
            if let Some((fan, pts)) = build_polar_fan_path(center_x, center_y, r_max, &r_lo) {
                window.paint_path(fan, low_col.alpha(lerp_f32(0.24, 0.26, d)));
                let mut stroke = PathBuilder::fill();
                push_polyline_ribbon(&mut stroke, &pts, 0.82);
                if let Ok(sp) = stroke.build() {
                    window.paint_path(sp, low_col.alpha(lerp_f32(0.86, 0.90, d)));
                }
            }

            // 4e. Crisp peak-hold outer contour (frost-white inside ±45°, amber if peaking outside ±45°)
            if let Some((_, pk_pts)) = build_polar_fan_path(center_x, center_y, r_max, &r_pk) {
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
                        push_line_ribbon(&mut outer_pk, x0, y0, x1, y1, 0.78);
                        has_outer = true;
                    } else {
                        push_line_ribbon(&mut inner_pk, x0, y0, x1, y1, 0.72);
                        has_inner = true;
                    }
                }
                let pk_cool = lerp_color(pal.accent, rgb(0xeafcff).into(), lerp_f32(0.18, 0.72, d));
                if has_inner {
                    if let Ok(p) = inner_pk.build() {
                        window.paint_path(p, pk_cool.alpha(lerp_f32(0.75, 0.84, d)));
                    }
                }
                if has_outer {
                    if let Ok(p) = outer_pk.build() {
                        window.paint_path(p, pal.amber.alpha(lerp_f32(0.82, 0.88, d)));
                    }
                }
            }

            // 4f. Instantaneous directional centroid compass needle (shows dominant L..R pull)
            if state.rms > 2e-4 {
                let dir_angle = state.balance.clamp(-1.0, 1.0) * (FRAC_PI_2 * 0.5);
                let rms_db = 20.0 * (state.rms + 1e-9).log10();
                let needle_r = r_max * polar_db_to_radius(rms_db, floor, 4.0).clamp(0.18, 0.96);
                let (nx, ny) = polar_xy(center_x, center_y, needle_r, dir_angle);
                let mut needle = PathBuilder::fill();
                push_line_ribbon(&mut needle, center_x, center_y, nx, ny, 0.75);
                if let Ok(p) = needle.build() {
                    let ncol = lerp_color(pal.accent, Hsla::white(), lerp_f32(0.10, 0.45, d));
                    window.paint_path(p, ncol.alpha(lerp_f32(0.55, 0.65, d)));
                }
                let tip_col = lerp_color(pal.accent, Hsla::white(), lerp_f32(0.20, 0.65, d));
                window.paint_quad(PaintQuad {
                    bounds: Bounds::new(point(px(nx - 2.5), px(ny - 2.5)), size(px(5.0), px(5.0))),
                    corner_radii: Corners::all(px(2.5)),
                    background: tip_col.into(),
                    border_widths: Edges::default(),
                    border_color: transparent_black(),
                    border_style: BorderStyle::Solid,
                });
            }

            // Center origin pivot jewel
            window.paint_quad(PaintQuad {
                bounds: Bounds::new(
                    point(px(center_x - 2.5), px(center_y - 2.5)),
                    size(px(5.0), px(5.0)),
                ),
                corner_radii: Corners::all(px(2.5)),
                background: pal.accent.alpha(0.85).into(),
                border_widths: Edges::default(),
                border_color: transparent_black(),
                border_style: BorderStyle::Solid,
            });

            // 5. Idle watermark when no track is loaded (Full mode only; Split has spectrum watermark)
            if !state.has_content && !compact {
                paint_text(
                    window,
                    cx,
                    &font,
                    11.5,
                    pal.muted.alpha(0.65),
                    "AWAITING STEREO SIGNAL",
                    center_x,
                    center_y - r_max * 0.48,
                    true,
                );
            }

            // 6. Interactive hover azimuth probe inside the polar semicircle
            if let Some(hp) = hover_pos {
                let mx: f32 = hp.x.into();
                let my: f32 = hp.y.into();
                let dx = mx - center_x;
                let dy = center_y - my; // positive upward
                let dist = (dx * dx + dy * dy).sqrt();
                if dy >= -6.0 && dist >= 8.0 && dist <= r_max + 14.0 {
                    let ang = dx.atan2(dy.max(0.001)).clamp(-FRAC_PI_2, FRAC_PI_2);
                    let bin_f = ((ang + FRAC_PI_2) / PI) * ((STEREO_BINS - 1) as f32);
                    let bin_idx = (bin_f.round() as isize).clamp(0, (STEREO_BINS - 1) as isize) as usize;
                    let snapped_ang = stereo_bin_angle_rad(bin_idx);
                    let (rx, ry) = polar_xy(center_x, center_y, r_max, snapped_ang);

                    let mut ray = PathBuilder::fill();
                    push_line_ribbon(&mut ray, center_x, center_y, rx, ry, 0.55);
                    if let Ok(p) = ray.build() {
                        window.paint_path(p, pal.accent.alpha(lerp_f32(0.55, 0.65, d)));
                    }

                    let (px_pt, py_pt) = polar_xy(center_x, center_y, r_tot[bin_idx] * r_max, snapped_ang);
                    window.paint_quad(PaintQuad {
                        bounds: Bounds::new(point(px(px_pt - 2.5), px(py_pt - 2.5)), size(px(5.0), px(5.0))),
                        corner_radii: Corners::all(px(2.5)),
                        background: lerp_color(pal.accent, Hsla::white(), 0.45).into(),
                        border_widths: Edges::default(),
                        border_color: transparent_black(),
                        border_style: BorderStyle::Solid,
                    });

                    let deg = snapped_ang.to_degrees();
                    let az_str = format_azimuth_deg(deg);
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
                        font: font_bold.clone(),
                        color: pal.text,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let shaped = window
                        .text_system()
                        .shape_line(readout.into(), px(10.0), &[run], None);
                    let tw: f32 = shaped.width.into();
                    let pill_w = tw + 14.0;
                    let pill_h = 19.0_f32;
                    let pill_x = (center_x - pill_w * 0.5)
                        .clamp(radar_x + 2.0, radar_x + radar_w - pill_w - 2.0);
                    let pill_y = oy + 2.0;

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
                        point(px(pill_x + 7.0), px(pill_y + 3.0)),
                        px(13.0),
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                }
            }

            // 7. Telemetry & Phase Correlation Metering
            let sig_active = state.rms > 2e-4;
            if show_sidebar {
                // Dedicated Studio Telemetry Panel on the right (Full Stereo Field mode)
                let sx = radar_x + radar_w + sidebar_gap;
                let sw = sidebar_w - 8.0;
                // Subtle icy vertical divider
                window.paint_quad(fill(
                    Bounds::new(point(px(sx - sidebar_gap * 0.5), px(oy + 6.0)), size(px(1.0), px(h - 12.0))),
                    pal.line.alpha(lerp_f32(0.65, 0.55, d)),
                ));

                let tight = h < 270.0;
                let sec_gap = if tight { 10.0 } else { 15.0 };
                let mut y = oy + if tight { 6.0 } else { 10.0 };

                // Section 1: PHASE CORRELATION (-1 .. 0 .. +1)
                let corr_val = state.correlation;
                let corr_col = if sig_active { corr_color(corr_val, pal) } else { pal.muted };
                let corr_str = if sig_active { format!("{corr_val:+.2}") } else { "—".to_string() };
                paint_text(window, cx, &font_bold, 9.5, pal.muted, "PHASE CORRELATION", sx, y, false);
                paint_text_right(window, cx, &font_bold, 10.5, corr_col, &corr_str, sx + sw, y - 0.5);
                y += 15.0;
                paint_bipolar_bar(window, sx, y, sw, 9.0, corr_val, sig_active, corr_col, pal);
                y += 12.0;
                paint_text(window, cx, &font, 8.5, pal.danger.alpha(0.75), "-1", sx, y, false);
                paint_text(window, cx, &font, 8.5, pal.muted, "0", sx + sw * 0.5, y, true);
                paint_text_right(window, cx, &font, 8.5, pal.accent.alpha(0.85), "+1", sx + sw, y);
                y += 11.0 + sec_gap;

                // Section 2: L / R BALANCE
                let bal_str = if sig_active { format_balance_label(state.balance) } else { "—".to_string() };
                paint_text(window, cx, &font_bold, 9.5, pal.muted, "L / R BALANCE", sx, y, false);
                paint_text_right(window, cx, &font_bold, 10.0, pal.accent, &bal_str, sx + sw, y - 0.5);
                y += 15.0;
                paint_bipolar_bar(window, sx, y, sw, 8.0, state.balance, sig_active, pal.accent, pal);
                y += 11.0;
                paint_text(window, cx, &font, 8.5, pal.muted, "L", sx, y, false);
                paint_text(window, cx, &font, 8.5, pal.muted, "C", sx + sw * 0.5, y, true);
                paint_text_right(window, cx, &font, 8.5, pal.muted, "R", sx + sw, y);
                y += 11.0 + sec_gap;

                // Section 3: STEREO WIDTH & M/S ENERGY
                let wid_pct = (state.width * 100.0).round() as i32;
                let wid_col = if !sig_active {
                    pal.muted
                } else if state.width > 1.15 {
                    pal.amber
                } else {
                    pal.accent
                };
                let wid_tag = if !sig_active {
                    "—".to_string()
                } else if wid_pct <= 6 {
                    format!("{wid_pct}% MONO")
                } else if wid_pct > 115 {
                    format!("{wid_pct}% WIDE")
                } else {
                    format!("{wid_pct}%")
                };
                paint_text(window, cx, &font_bold, 9.5, pal.muted, "STEREO WIDTH", sx, y, false);
                paint_text_right(window, cx, &font_bold, 10.0, wid_col, &wid_tag, sx + sw, y - 0.5);
                y += 15.0;
                paint_unipolar_bar(
                    window,
                    sx,
                    y,
                    sw,
                    8.0,
                    if sig_active { (state.width / 1.5).clamp(0.0, 1.0) } else { 0.0 },
                    pal.accent_dim,
                    wid_col,
                    pal,
                );
                y += if tight { 14.0 } else { 16.0 };

                // Mid vs Side dB bars (flush right-aligned to `sx + sw`)
                let m_db = 20.0 * (state.rms_m + 1e-9).log10();
                let s_db = 20.0 * (state.rms_s + 1e-9).log10();
                let m_frac = if sig_active { ((m_db + 54.0) / 54.0).clamp(0.0, 1.0) } else { 0.0 };
                let s_frac = if sig_active { ((s_db + 54.0) / 54.0).clamp(0.0, 1.0) } else { 0.0 };
                let ms_bar_w = (sw - 30.0).max(40.0);

                paint_text(window, cx, &font_bold, 9.0, pal.muted, "MID", sx, y, false);
                paint_unipolar_bar(window, sx + 30.0, y + 2.0, ms_bar_w, 7.0, m_frac, pal.accent_dim, pal.accent, pal);
                y += if tight { 14.0 } else { 15.0 };
                paint_text(window, cx, &font_bold, 9.0, pal.muted, "SIDE", sx, y, false);
                paint_unipolar_bar(window, sx + 30.0, y + 2.0, ms_bar_w, 7.0, s_frac, pal.amber.alpha(0.65), pal.amber, pal);
                // Advance past full SIDE text height (12px) + clean breathing room before divider
                y += 12.0 + if tight { 7.0 } else { 10.0 };

                // Section 4: 3-BAND PHASE COHERENCE & LEGEND (only if vertical height permits)
                let band_row_h = if tight { 13.5 } else { 15.5 };
                let div_pad_below = if tight { 7.0 } else { 9.0 };
                if y + 1.0 + div_pad_below + 14.0 + band_row_h * 3.0 <= oy + h + 2.0 {
                    window.paint_quad(fill(
                        Bounds::new(point(px(sx), px(y)), size(px(sw), px(1.0))),
                        pal.line.alpha(0.55),
                    ));
                    y += 1.0 + div_pad_below;
                    paint_text(window, cx, &font_bold, 9.0, pal.muted, "BAND PHASE", sx, y, false);
                    y += 15.0;

                    for (lbl, band_col, cval) in [
                        ("LOW   20–250 Hz", low_col, state.corr_low),
                        ("MID  250–2.5 kHz", mid_col, state.corr_mid),
                        ("HIGH 2.5–20 kHz", high_col, state.corr_high),
                    ] {
                        if y + 11.0 > oy + h {
                            break;
                        }
                        window.paint_quad(PaintQuad {
                            bounds: Bounds::new(point(px(sx), px(y + 2.5)), size(px(7.0), px(7.0))),
                            corner_radii: Corners::all(px(3.5)),
                            background: band_col.into(),
                            border_widths: Edges::default(),
                            border_color: transparent_black(),
                            border_style: BorderStyle::Solid,
                        });
                        paint_text(window, cx, &font, 9.0, pal.muted, lbl, sx + 12.0, y, false);
                        let c_txt = if sig_active { format!("{cval:+.2}") } else { "—".to_string() };
                        let cc = if sig_active { corr_color(cval, pal) } else { pal.muted };
                        paint_text_right(window, cx, &font_bold, 9.5, cc, &c_txt, sx + sw, y);
                        y += band_row_h;
                    }
                }
            } else {
                // Compact Split-mode footer: Phase Correlation bar (-1..0..+1) + concise CORR / WIDTH / BAL readouts
                let bar_x = ox + 22.0;
                let bar_w = (w - 44.0).max(60.0);
                let bar_y = oy + h - 38.0;
                let corr_val = state.correlation;
                let corr_col = if sig_active { corr_color(corr_val, pal) } else { pal.muted };

                paint_text(window, cx, &font, 8.5, pal.danger.alpha(0.8), "-1", ox + 6.0, bar_y - 1.0, false);
                paint_bipolar_bar(window, bar_x, bar_y, bar_w, 8.5, corr_val, sig_active, corr_col, pal);
                paint_text_right(window, cx, &font, 8.5, pal.accent.alpha(0.85), "+1", ox + w - 4.0, bar_y - 1.0);

                let row_y = bar_y + 15.0;
                let c_str = if sig_active { format!("Φ {corr_val:+.2}") } else { "Φ —".to_string() };
                let w_str = if sig_active {
                    format!("W {}%", (state.width * 100.0).round() as i32)
                } else {
                    "W —".to_string()
                };
                let b_str = if sig_active {
                    format!("BAL {}", format_balance_label(state.balance))
                } else {
                    "BAL —".to_string()
                };
                paint_text(window, cx, &font_bold, 9.5, corr_col, &c_str, ox + 8.0, row_y, false);
                paint_text(
                    window,
                    cx,
                    &font_bold,
                    9.5,
                    if sig_active && state.width > 1.15 { pal.amber } else { pal.text.alpha(0.85) },
                    &w_str,
                    ox + w * 0.5,
                    row_y,
                    true,
                );
                paint_text_right(window, cx, &font_bold, 9.5, pal.muted, &b_str, ox + w - 8.0, row_y);
            }
        },
    )
    .size_full()
}

#[cfg(test)]
mod tests {
    use super::{AnalyzerViewMode, StereoFrame, StereoState, stereo_bin_angle_rad};

    #[test]
    fn analyzer_view_mode_roundtrip_and_cycle() {
        assert_eq!(AnalyzerViewMode::default(), AnalyzerViewMode::Spectrum);
        assert_eq!(AnalyzerViewMode::from_str("unknown"), AnalyzerViewMode::Spectrum);
        for &mode in &AnalyzerViewMode::ALL {
            assert_eq!(AnalyzerViewMode::from_str(mode.as_str()), mode);
            assert!(!mode.label().is_empty());
            assert!(!mode.short_label().is_empty());
        }
        assert_eq!(AnalyzerViewMode::Spectrum.next(), AnalyzerViewMode::Split);
        assert_eq!(AnalyzerViewMode::Split.next(), AnalyzerViewMode::Stereo);
        assert_eq!(AnalyzerViewMode::Stereo.next(), AnalyzerViewMode::Spectrum);
        assert!(AnalyzerViewMode::Spectrum.shows_spectrum());
        assert!(!AnalyzerViewMode::Spectrum.shows_stereo());
        assert!(AnalyzerViewMode::Split.shows_spectrum());
        assert!(AnalyzerViewMode::Split.shows_stereo());
        assert!(!AnalyzerViewMode::Stereo.shows_spectrum());
        assert!(AnalyzerViewMode::Stereo.shows_stereo());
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
    fn stereo_state_rises_holds_peaks_and_settles_to_zero_cpu_when_stopped() {
        let mut st = StereoState::new(-72.0);
        assert!(st.settled);

        let mut frame = StereoFrame::default();
        frame.total_db[32] = -6.0;
        frame.mid_db[32] = -6.0;
        frame.correlation = 0.95;
        frame.balance = 0.0;
        frame.width = 0.25;
        frame.rms_m = 0.5;
        frame.rms_s = 0.07;

        for _ in 0..8 {
            st.step(1.0 / 60.0, true, true, &frame, 0.35);
        }
        assert!(!st.settled);
        assert!(st.total[32] > -12.0, "center total should rise cleanly: {}", st.total[32]);
        assert!(st.peak[32] >= st.total[32]);
        assert!(st.correlation > 0.6);

        // Stop playback and advance 3 seconds -> must decay completely and set settled = true
        for _ in 0..240 {
            st.step(1.0 / 60.0, false, true, &StereoFrame::default(), 0.0);
        }
        assert!(st.settled, "StereoState must settle to 0% CPU idle after playback stops");
        assert_eq!(st.total[32], -72.0);
        assert_eq!(st.peak[32], -72.0);
        assert_eq!(st.correlation, 0.0);
    }
}

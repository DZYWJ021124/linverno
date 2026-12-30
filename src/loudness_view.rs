use std::cell::RefCell;
use std::sync::Arc;

use gpui_kit::*;

use crate::audio::loudness::{
    LUFS_HISTORY_LEN, LUFS_POINT_SECS, LiveLoudnessSnapshot, LoudnessPoint,
};
use crate::fonts::{mono_canvas_font, shape_canvas_line};
use crate::i18n::Lang;
use crate::stereo::high_band_color;
use crate::theme::{Palette, lerp_color};
use crate::ui::{
    MonoAlign as TextAlignH, lerp_f32, paint_3d_unipolar_meter, paint_circle, paint_hover_pill,
    paint_mono_text as draw_mono, pal_darkness,
};

const LUFS_MIN_DB: f32 = -42.0;
const LUFS_MAX_DB: f32 = 0.0;

#[inline]
fn finite_or(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

/// Computes Fritsch-Carlson monotone cubic Hermite tangents directly into `out` (zero temporary
/// heap allocations) for strictly increasing `x` points (`dy/dx`), guaranteeing exact extrema
/// with zero overshoot (`out[i] = 0` at every peak and valley).
fn compute_monotone_tangents_into(pts: &[(f32, f32)], out: &mut [f32]) {
    let n = pts.len();
    debug_assert!(out.len() >= n);
    if n < 2 {
        for v in out.iter_mut().take(n) {
            *v = 0.0;
        }
        return;
    }
    let secant = |a: (f32, f32), b: (f32, f32)| -> f32 {
        let dx = b.0 - a.0;
        if dx.abs() > 1e-5 {
            (b.1 - a.1) / dx
        } else {
            0.0
        }
    };
    let mut prev_s = secant(pts[0], pts[1]);
    out[0] = prev_s;
    for i in 1..n - 1 {
        let next_s = secant(pts[i], pts[i + 1]);
        out[i] = if prev_s * next_s > 0.0 {
            (2.0 * prev_s * next_s) / (prev_s + next_s)
        } else {
            0.0
        };
        prev_s = next_s;
    }
    out[n - 1] = prev_s;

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

/// Traces either a monotone cubic Hermite curve (when points are spaced `>= 2.5 px`) or direct
/// segments (when dense `720`-point rolling history is sub-pixel spaced).
fn trace_loudness_curve(
    pb: &mut PathBuilder,
    pts: &[(f32, f32)],
    tangents: &[f32],
    smooth_k: f32,
    use_bezier: bool,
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
    if !use_bezier || n <= 2 {
        for &(x, y) in &pts[1..] {
            pb.line_to(point(px(x), px(y)));
        }
        return;
    }
    let k = smooth_k.clamp(0.0, 1.0);
    for i in 0..n - 1 {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[i + 1];
        let h = ((x1 - x0) / 3.0) * k;
        pb.cubic_bezier_to(
            point(px(x1), px(y1)),
            point(px(x0 + h), px(y0 + tangents[i] * h)),
            point(px(x1 - h), px(y1 - tangents[i + 1] * h)),
        );
    }
}

#[derive(Default)]
struct LoudnessScratch {
    st_pts: Vec<(f32, f32)>,
    mom_pts: Vec<(f32, f32)>,
    tp_pts: Vec<(f32, f32)>,
    tp_over: Vec<bool>,
    tan_buf: Vec<f32>,
    ref_line_key: (u32, u32, u32),
    ref_line_path: Option<gpui_kit::Path>,
}

thread_local! {
    static LOUDNESS_SCRATCH: RefCell<LoudnessScratch> = RefCell::new(LoudnessScratch::default());
}

#[inline]
fn static_lufs_tick_label(db: i32) -> SharedString {
    match db {
        0 => " 0dB".into(),
        -6 => "-6".into(),
        -12 => "-12".into(),
        -14 => "-14".into(),
        -18 => "-18".into(),
        -24 => "-24".into(),
        -28 => "-28".into(),
        -30 => "-30".into(),
        -36 => "-36".into(),
        -42 => "-42".into(),
        _ => format!("{db}").into(),
    }
}

/// UI-side frame-rate-matched loudness display state (mirroring `SpectrumState` and `StereoState`).
/// Stepped on every display VSync frame in `on_animation_frame(dt)` so the 36 s scrolling curve,
/// 3D telemetry meters, and live numeric readouts track the active Refresh Rate (`30 / 60 / 90 /
/// 120 / MAX` up to 240+ FPS) smoothly with zero 10 Hz / 60 Hz stairstepping.
#[derive(Clone)]
pub struct LoudnessState {
    pub st_lufs: f32,
    pub mom_lufs: f32,
    pub int_lufs: f32,
    pub lra_lu: f32,
    pub cur_tp_dbtp: f32,
    pub max_tp_dbtp: f32,
    pub psr_lu: f32,
    pub sub_phase: f32,
    pub has_signal: bool,
    pub has_integrated: bool,
    pub has_lra: bool,
    pub history: Arc<Vec<LoudnessPoint>>,
    last_history_ver: u64,
}

impl Default for LoudnessState {
    fn default() -> Self {
        Self::new()
    }
}

impl LoudnessState {
    pub fn new() -> Self {
        Self {
            st_lufs: -70.0,
            mom_lufs: -70.0,
            int_lufs: -70.0,
            lra_lu: 0.0,
            cur_tp_dbtp: -96.0,
            max_tp_dbtp: -96.0,
            psr_lu: 0.0,
            sub_phase: 0.0,
            has_signal: false,
            has_integrated: false,
            has_lra: false,
            history: Arc::new(Vec::new()),
            last_history_ver: 0,
        }
    }

    pub fn step(&mut self, dt: f32, playing: bool, src: &LiveLoudnessSnapshot) {
        // Hard reset (Stop / Load / Seek / Gapless track change)
        if !src.has_signal && src.history.is_empty() {
            if self.has_signal || !self.history.is_empty() || self.last_history_ver != src.history_ver
            {
                *self = Self::new();
                self.last_history_ver = src.history_ver;
            }
            return;
        }

        let was_signal = self.has_signal;
        self.has_signal = src.has_signal;
        self.has_integrated = src.has_integrated;
        self.has_lra = src.has_lra;
        self.int_lufs = finite_or(src.int_lufs, -70.0);
        self.lra_lu = finite_or(src.lra_lu, 0.0).max(0.0);
        self.max_tp_dbtp = finite_or(src.max_tp_dbtp, -96.0);

        let src_st = finite_or(src.st_lufs, -70.0);
        let src_mom = finite_or(src.mom_lufs, -70.0);
        let src_tp = finite_or(src.cur_tp_dbtp, -96.0);
        let src_psr = finite_or(src.psr_lu, 0.0).max(0.0);
        let src_phase = finite_or(src.sub_phase, 0.0).clamp(0.0, 0.999);

        let dt_c = finite_or(dt, 1.0 / 60.0).clamp(0.001, 0.1);
        let ver_changed = src.history_ver != self.last_history_ver;
        if ver_changed {
            self.last_history_ver = src.history_ver;
            self.history = Arc::clone(&src.history);
            self.sub_phase = src_phase;
        } else if playing {
            // Advance scroll phase smoothly every VSync frame, phase-locked to the audio clock
            // without ever stepping backward within the same `history_ver`.
            let step_p = dt_c / LUFS_POINT_SECS;
            let cur_phase = finite_or(self.sub_phase, 0.0).clamp(0.0, 0.999);
            let pred = (cur_phase + step_p).clamp(0.0, 0.999);
            let target = src_phase;
            self.sub_phase = if target >= pred {
                pred + (target - pred) * 0.35
            } else if (pred - target) > 0.25 {
                cur_phase + step_p * 0.35
            } else {
                pred
            }
            .clamp(0.0, 0.999);
        }

        if !was_signal && src.has_signal {
            // Snap cleanly on first audible signal (no slow ramp up from -70 LUFS)
            self.st_lufs = src_st;
            self.mom_lufs = src_mom;
            self.cur_tp_dbtp = src_tp;
            self.psr_lu = src_psr;
        } else if playing {
            if !self.st_lufs.is_finite() {
                self.st_lufs = src_st;
            }
            if !self.mom_lufs.is_finite() {
                self.mom_lufs = src_mom;
            }
            if !self.psr_lu.is_finite() {
                self.psr_lu = src_psr;
            }
            if !self.cur_tp_dbtp.is_finite() {
                self.cur_tp_dbtp = src_tp;
            }
            // Ultra-responsive frame-rate-independent tracking of 300 Hz audio updates
            let k_fast = 1.0 - (-dt_c / 0.016).exp();
            self.st_lufs += (src_st - self.st_lufs) * k_fast;
            self.mom_lufs += (src_mom - self.mom_lufs) * k_fast;
            self.psr_lu += (src_psr - self.psr_lu) * k_fast;

            // Instant peak attack + smooth 120 ms ballistic release for live True Peak readout
            if src_tp >= self.cur_tp_dbtp {
                self.cur_tp_dbtp = src_tp;
            } else {
                let k_rel = 1.0 - (-dt_c / 0.12).exp();
                self.cur_tp_dbtp += (src_tp - self.cur_tp_dbtp) * k_rel;
            }
        }
    }
}

/// Renders the `LUFS` Analyzer view:
/// - **Left (~73%)**: Rolling 36-second EBU R128 Short-Term (3s), Momentary (400ms), and 4×
///   True Peak trajectory against the user's configured target loudness reference line, with
///   hover timeline inspection.
/// - **Right (`216 px`)**: Sculpted 3D studio telemetry sidebar (`SHORT-TERM`, `MOMENTARY`,
///   `INTEGRATED`, `LRA RANGE`, `DYNAMICS (PSR)`, and `TRUE PEAK`).
pub fn render_loudness_canvas(
    snap: LoudnessState,
    target_lufs: f32,
    has_content: bool,
    hover_pos: Option<Point<Pixels>>,
    lang: Lang,
    pal: Palette,
) -> impl IntoElement {
    canvas(
        move |bounds, _window, _cx| bounds,
        move |bounds, _, window, cx| {
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            if w <= 80.0 || h <= 60.0 {
                return;
            }

            let d = pal_darkness(pal);
            let scale = window.scale_factor();
            let line_w_phys = scale.round().max(1.0);
            let line_w = line_w_phys / scale;
            let ox: f32 = bounds.origin.x.into();
            let oy: f32 = bounds.origin.y.into();

            let font = mono_canvas_font(window, FontWeight::NORMAL);
            let font_bold = mono_canvas_font(window, FontWeight::BOLD);

            let side_by_side = w >= 540.0;
            let side_w = if side_by_side {
                (w * 0.25).clamp(206.0, 244.0)
            } else {
                w
            };
            let graph_zone_w = if side_by_side {
                (w - side_w).max(160.0)
            } else {
                w
            };
            let graph_zone_h = if side_by_side {
                h
            } else {
                (h - 134.0).max(96.0)
            };

            let pad_left = 12.0_f32;
            let pad_right = 44.0_f32;
            let pad_top = 14.0_f32;
            let pad_bottom = 24.0_f32;
            let gx0 = ox + pad_left;
            let gy0 = oy + pad_top;
            let gw = (graph_zone_w - pad_left - pad_right).max(40.0);
            let gh = (graph_zone_h - pad_top - pad_bottom).max(40.0);
            let g_bot = gy0 + gh;

            let y_for_db = |db: f32| -> f32 {
                let db = finite_or(db, LUFS_MIN_DB);
                let t = ((db.clamp(LUFS_MIN_DB, LUFS_MAX_DB) - LUFS_MIN_DB)
                    / (LUFS_MAX_DB - LUFS_MIN_DB))
                    .clamp(0.0, 1.0);
                gy0 + (1.0 - t) * gh
            };

            // 1. Horizontal LUFS dB grid + right-side scale ticks (always includes 0 & -42 baseline)
            let ticks: &[i32] = if gh < 95.0 {
                &[0, -14, -28, -42]
            } else if gh < 140.0 {
                &[0, -12, -24, -36, -42]
            } else {
                &[0, -6, -12, -18, -24, -30, -36, -42]
            };
            for &db in ticks {
                let gy = (y_for_db(db as f32) * scale).round() / scale;
                let major = db == 0 || db == -18 || db == -42;
                window.paint_quad(fill(
                    Bounds::new(point(px(gx0), px(gy)), size(px(gw), px(line_w))),
                    if major { pal.grid_major } else { pal.grid },
                ));
                draw_mono(
                    window,
                    cx,
                    &font,
                    9.5,
                    pal.muted,
                    static_lufs_tick_label(db),
                    gx0 + gw + 7.0,
                    gy - 5.5,
                    TextAlignH::Left,
                );
            }

            // 2. Vertical time grid (`-36s`, `-24s`, `-12s`, `NOW`)
            for (u, lbl, align) in [
                (0.0_f32, "-36s", TextAlignH::Left),
                (1.0 / 3.0, "-24s", TextAlignH::Center),
                (2.0 / 3.0, "-12s", TextAlignH::Center),
                (1.0_f32, lang.pick("NOW", "当前"), TextAlignH::Right),
            ] {
                let gx = ((gx0 + u * gw) * scale).round() / scale;
                window.paint_quad(fill(
                    Bounds::new(point(px(gx), px(gy0)), size(px(line_w), px(gh))),
                    pal.grid,
                ));
                draw_mono(
                    window,
                    cx,
                    &font,
                    9.5,
                    if u > 0.99 { pal.accent } else { pal.muted },
                    lbl,
                    gx0 + u * gw,
                    g_bot + 6.0,
                    align,
                );
            }

            // 3. Target Loudness Reference Line (cached static dashed path)
            let target_clamped = finite_or(target_lufs, -18.0).clamp(LUFS_MIN_DB + 2.0, -6.0);
            let y_ref = (y_for_db(target_clamped) * scale).round() / scale;
            let ref_key = (gx0.to_bits(), gw.to_bits(), y_ref.to_bits());
            let ref_path = LOUDNESS_SCRATCH.with(|cell| {
                let mut sc = cell.borrow_mut();
                if sc.ref_line_key != ref_key || sc.ref_line_path.is_none() {
                    let mut ref_pb = PathBuilder::stroke(px(1.25)).dash_array(&[px(4.5), px(4.0)]);
                    ref_pb.move_to(point(px(gx0), px(y_ref)));
                    ref_pb.line_to(point(px(gx0 + gw), px(y_ref)));
                    sc.ref_line_key = ref_key;
                    sc.ref_line_path = ref_pb.build().ok();
                }
                sc.ref_line_path.clone()
            });
            if let Some(path) = ref_path {
                window.paint_path(path, pal.amber.alpha(lerp_f32(0.70, 0.72, d)));
            }
            draw_mono(
                window,
                cx,
                &font_bold,
                9.5,
                pal.amber.alpha(lerp_f32(0.90, 0.88, d)),
                format!("{} {:.0} LUFS", lang.pick("TARGET", "目标"), target_clamped),
                gx0 + 5.0,
                (y_ref - 13.0).max(gy0 + 2.0),
                TextAlignH::Left,
            );

            // 4. Rolling EBU R128 curves (`history` committed at 50 ms / 20 Hz, shifted left on
            //    every display frame by `snap.sub_phase`, with live 300 Hz head pinned at `NOW`)
            let hist = &snap.history;
            let high_col = high_band_color(pal);
            let n_hist = hist.len();
            if n_hist >= 1 {
                let max_slots = (LUFS_HISTORY_LEN - 1) as f32;
                let phase = finite_or(snap.sub_phase, 0.0).clamp(0.0, 0.999);

                LOUDNESS_SCRATCH.with(|cell| {
                    let mut sc = cell.borrow_mut();
                    let LoudnessScratch {
                        st_pts,
                        mom_pts,
                        tp_pts,
                        tp_over,
                        tan_buf,
                        ..
                    } = &mut *sc;
                    st_pts.clear();
                    mom_pts.clear();
                    tp_pts.clear();
                    tp_over.clear();

                    for (i, pt) in hist.iter().enumerate() {
                        let age = (n_hist - 1 - i) as f32 + phase;
                        if age > max_slots {
                            // Interpolate exact clip crossing at the left boundary (`x = gx0`) so
                            // the curve glides smoothly out the left wall with zero jitter.
                            if let Some(next_pt) = hist.get(i + 1) {
                                let next_age = (n_hist - 1 - (i + 1)) as f32 + phase;
                                if next_age <= max_slots {
                                    let t = ((age - max_slots) / (age - next_age).max(1e-4))
                                        .clamp(0.0, 1.0);
                                    let st_c = pt.st_lufs + (next_pt.st_lufs - pt.st_lufs) * t;
                                    let mom_c = pt.mom_lufs + (next_pt.mom_lufs - pt.mom_lufs) * t;
                                    let tp_c = pt.tp_dbtp + (next_pt.tp_dbtp - pt.tp_dbtp) * t;
                                    st_pts.push((gx0, y_for_db(st_c)));
                                    mom_pts.push((gx0, y_for_db(mom_c)));
                                    tp_pts.push((gx0, y_for_db(tp_c)));
                                    tp_over.push(tp_c > -1.0);
                                }
                            }
                            continue;
                        }
                        let x = gx0 + gw * (1.0 - age / max_slots);
                        st_pts.push((x, y_for_db(pt.st_lufs)));
                        mom_pts.push((x, y_for_db(pt.mom_lufs)));
                        tp_pts.push((x, y_for_db(pt.tp_dbtp)));
                        tp_over.push(pt.tp_dbtp > -1.0);
                    }

                    // Always pin live right-edge head smoothly to `NOW` without creating degenerate slivers
                    let x_now = gx0 + gw;
                    let live_st = (x_now, y_for_db(snap.st_lufs));
                    let live_mom = (x_now, y_for_db(snap.mom_lufs));
                    let live_tp = (x_now, y_for_db(snap.cur_tp_dbtp));
                    let live_over = snap.cur_tp_dbtp > -1.0;
                    if let Some(last) = st_pts.last_mut() {
                        if (x_now - last.0) < 0.35 {
                            *last = live_st;
                            if let Some(m) = mom_pts.last_mut() {
                                *m = live_mom;
                            }
                            if let Some(t) = tp_pts.last_mut() {
                                *t = live_tp;
                            }
                            if let Some(f) = tp_over.last_mut() {
                                *f = *f || live_over;
                            }
                        } else {
                            st_pts.push(live_st);
                            mom_pts.push(live_mom);
                            tp_pts.push(live_tp);
                            tp_over.push(live_over);
                        }
                    }

                    let n_pts = st_pts.len();
                    if n_pts >= 2 {
                        // Use monotone cubic Bezier interpolation while points are spaced >= 2.5 px;
                        // switch to crisp direct polylines once dense 720-pt history is sub-pixel spaced.
                        let use_bezier = (gw / n_pts as f32) >= 2.5;
                        if use_bezier {
                            tan_buf.resize(n_pts, 0.0);
                        }

                        // 4a. True Peak top ridge + batched red danger markers (> -1.0 dBTP)
                        if use_bezier {
                            compute_monotone_tangents_into(tp_pts, tan_buf);
                        }
                        let mut tp_pb = PathBuilder::stroke(px(1.15));
                        trace_loudness_curve(&mut tp_pb, tp_pts, tan_buf, 0.68, use_bezier, true);
                        if let Ok(path) = tp_pb.build() {
                            window.paint_path(path, pal.amber.alpha(lerp_f32(0.45, 0.48, d)));
                        }
                        let mut over_pb = PathBuilder::fill();
                        let mut any_over = false;
                        for (i, &over) in tp_over.iter().enumerate() {
                            if over {
                                let (px_x, px_y) = tp_pts[i];
                                over_pb.move_to(point(px(px_x - 1.25), px(px_y - 1.5)));
                                over_pb.line_to(point(px(px_x + 1.25), px(px_y - 1.5)));
                                over_pb.line_to(point(px(px_x + 1.25), px(px_y + 1.5)));
                                over_pb.line_to(point(px(px_x - 1.25), px(px_y + 1.5)));
                                over_pb.close();
                                any_over = true;
                            }
                        }
                        if any_over {
                            if let Ok(path) = over_pb.build() {
                                window.paint_path(path, pal.danger.alpha(0.92));
                            }
                        }

                        // 4b. Short-Term glacial fill + prebuilt crisp stroke (sharing ONE tangent pass)
                        if use_bezier {
                            compute_monotone_tangents_into(st_pts, tan_buf);
                        }
                        let mut area_pb = PathBuilder::fill();
                        area_pb.move_to(point(px(st_pts[0].0), px(g_bot)));
                        trace_loudness_curve(&mut area_pb, st_pts, tan_buf, 0.72, use_bezier, false);
                        area_pb.line_to(point(px(st_pts[n_pts - 1].0), px(g_bot)));
                        area_pb.close();
                        if let Ok(path) = area_pb.build() {
                            let grad = linear_gradient(
                                180.0,
                                linear_color_stop(pal.accent.alpha(lerp_f32(0.24, 0.28, d)), 0.0),
                                linear_color_stop(pal.accent_dim.alpha(0.02), 1.0),
                            );
                            window.paint_path(path, grad);
                        }
                        let mut st_pb = PathBuilder::stroke(px(2.0));
                        trace_loudness_curve(&mut st_pb, st_pts, tan_buf, 0.72, use_bezier, true);
                        let st_stroke_path = st_pb.build().ok();

                        // 4c. Momentary agile trace (400 ms) reusing `tan_buf`
                        if use_bezier {
                            compute_monotone_tangents_into(mom_pts, tan_buf);
                        }
                        let mut mom_pb = PathBuilder::stroke(px(1.25));
                        trace_loudness_curve(&mut mom_pb, mom_pts, tan_buf, 0.60, use_bezier, true);
                        if let Ok(path) = mom_pb.build() {
                            window.paint_path(path, high_col.alpha(lerp_f32(0.62, 0.56, d)));
                        }

                        // 4d. Short-Term crisp primary curve (3.0 s) painted above Momentary
                        if let Some(path) = st_stroke_path {
                            window.paint_path(path, pal.accent);
                        }

                        // Live head dot at `NOW`
                        let (hx, hy) = st_pts[n_pts - 1];
                        let head_col = if snap.st_lufs > -9.0 {
                            pal.amber
                        } else {
                            pal.accent
                        };
                        paint_circle(
                            window,
                            hx,
                            hy,
                            3.2,
                            lerp_color(head_col, Hsla::white(), lerp_f32(0.15, 0.35, d)),
                        );

                        // 4e. Studio timeline hover probe
                        if let Some(hp) = hover_pos {
                            let mx: f32 = hp.x.into();
                            let my: f32 = hp.y.into();
                            if mx >= gx0 - 2.0
                                && mx <= gx0 + gw + 2.0
                                && my >= gy0 - 2.0
                                && my <= g_bot + 2.0
                            {
                                let frac_from_right = ((gx0 + gw - mx) / gw).clamp(0.0, 1.0);
                                let age_f = frac_from_right * max_slots;
                                let age_slots = (age_f - phase).round().max(0.0) as usize;
                                if age_slots < n_hist {
                                    let idx = n_hist - 1 - age_slots;
                                    let pt = hist[idx];
                                    let px_x = (gx0
                                        + gw * (1.0 - (age_slots as f32 + phase) / max_slots))
                                        .clamp(gx0, gx0 + gw);
                                    let px_y = y_for_db(pt.st_lufs);
                                    let gx = (px_x * scale).round() / scale;
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(px(gx), px(gy0)),
                                            size(px(line_w), px(gh)),
                                        ),
                                        pal.accent.alpha(lerp_f32(0.48, 0.62, d)),
                                    ));
                                    paint_circle(window, px_x, px_y, 2.8, pal.accent);

                                    let age_s = (age_slots as f32 + phase) * LUFS_POINT_SECS;
                                    let readout = format!(
                                        "-{age_s:.1}s  ·  ST {:.1}  ·  MOM {:.1}  ·  TP {:+.1}  ·  PSR {:.1} LU",
                                        pt.st_lufs, pt.mom_lufs, pt.tp_dbtp, pt.psr_lu
                                    );
                                    let shaped =
                                        shape_canvas_line(window, readout, 10.0, &font_bold, pal.text);
                                    let tw: f32 = shaped.width.into();
                                    let pill_w = tw + 14.0;
                                    let pill_x = (px_x - pill_w * 0.5)
                                        .clamp(gx0 + 4.0, (gx0 + gw - pill_w - 4.0).max(gx0 + 4.0));
                                    paint_hover_pill(
                                        window,
                                        cx,
                                        &shaped,
                                        pill_x,
                                        gy0 + 4.0,
                                        7.0,
                                        19.0,
                                        4.5,
                                        3.0,
                                        pal,
                                        d,
                                    );
                                }
                            }
                        }
                    }
                });
            } else {
                let msg = if has_content {
                    lang.measuring_r128_watermark()
                } else {
                    lang.awaiting_signal_watermark()
                };
                draw_mono(
                    window,
                    cx,
                    &font,
                    11.0,
                    pal.muted.alpha(0.65),
                    msg,
                    gx0 + gw * 0.5,
                    gy0 + gh * 0.5 - 6.0,
                    TextAlignH::Center,
                );
            }

            // 5. Right (or Bottom) Sculpted 3D Telemetry Sidebar
            let active = snap.has_signal;
            let st_col = if !active {
                pal.muted
            } else if snap.st_lufs > -9.0 {
                pal.amber
            } else {
                pal.accent
            };
            let psr_col = if !active {
                pal.muted
            } else if snap.psr_lu < 7.0 {
                pal.amber
            } else {
                pal.accent
            };
            let tp_col = if !active {
                pal.muted
            } else if snap.max_tp_dbtp > -1.0 {
                pal.danger
            } else if snap.max_tp_dbtp > -2.0 {
                pal.amber
            } else {
                pal.text
            };

            let pct_lufs = |v: f32| -> f32 {
                if !active {
                    0.0
                } else {
                    ((v - LUFS_MIN_DB) / (LUFS_MAX_DB - LUFS_MIN_DB)).clamp(0.0, 1.0)
                }
            };
            let pct_psr = if active {
                (snap.psr_lu / 18.0).clamp(0.0, 1.0)
            } else {
                0.0
            };

            if side_by_side {
                let div_x = (ox + graph_zone_w).round();
                window.paint_quad(fill(
                    Bounds::new(point(px(div_x), px(oy + 8.0)), size(px(1.0), px(h - 16.0))),
                    pal.line.alpha(lerp_f32(0.75, 0.70, d)),
                ));

                let sx = div_x + 14.0;
                let sw = (side_w - 26.0).max(120.0);
                let total_h = 198.0_f32;
                let mut cy = oy + ((h - total_h) * 0.5).max(12.0);

                // Block 1: SHORT-TERM (3s)
                draw_mono(
                    window,
                    cx,
                    &font_bold,
                    9.5,
                    pal.muted,
                    lang.pick("SHORT-TERM (3s)", "短期响度 (3s)"),
                    sx,
                    cy,
                    TextAlignH::Left,
                );
                draw_mono(
                    window,
                    cx,
                    &font_bold,
                    11.5,
                    st_col,
                    if active { format!("{:.1} LUFS", snap.st_lufs) } else { "—".into() },
                    sx + sw,
                    cy - 1.5,
                    TextAlignH::Right,
                );
                paint_3d_unipolar_meter(
                    window,
                    pal,
                    d,
                    sx,
                    cy + 16.0,
                    sw,
                    9.0,
                    pct_lufs(snap.st_lufs),
                    if snap.st_lufs > -9.0 { pal.amber.alpha(0.75) } else { pal.accent_dim },
                    st_col,
                );
                cy += 36.0;

                // Block 2: MOMENTARY (400ms)
                draw_mono(
                    window,
                    cx,
                    &font_bold,
                    9.5,
                    pal.muted,
                    lang.pick("MOMENTARY (400ms)", "瞬时响度 (400ms)"),
                    sx,
                    cy,
                    TextAlignH::Left,
                );
                draw_mono(
                    window,
                    cx,
                    &font_bold,
                    10.5,
                    if active { pal.text } else { pal.muted },
                    if active { format!("{:.1} LUFS", snap.mom_lufs) } else { "—".into() },
                    sx + sw,
                    cy - 0.5,
                    TextAlignH::Right,
                );
                paint_3d_unipolar_meter(
                    window,
                    pal,
                    d,
                    sx,
                    cy + 15.0,
                    sw,
                    8.5,
                    pct_lufs(snap.mom_lufs),
                    high_col.alpha(0.70),
                    high_col,
                );
                cy += 34.0;

                // Hairline divider
                window.paint_quad(fill(
                    Bounds::new(point(px(sx), px(cy)), size(px(sw), px(1.0))),
                    pal.line.alpha(lerp_f32(0.65, 0.60, d)),
                ));
                cy += 10.0;

                // Block 3: INTEGRATED + LRA 2-column readout
                let half_w = sw * 0.5;
                draw_mono(
                    window,
                    cx,
                    &font_bold,
                    9.0,
                    pal.muted,
                    lang.pick("INTEGRATED", "综合响度"),
                    sx,
                    cy,
                    TextAlignH::Left,
                );
                draw_mono(
                    window,
                    cx,
                    &font_bold,
                    9.0,
                    pal.muted,
                    lang.pick("LRA RANGE", "响度范围 LRA"),
                    sx + half_w + 4.0,
                    cy,
                    TextAlignH::Left,
                );
                draw_mono(
                    window,
                    cx,
                    &font_bold,
                    11.5,
                    if snap.has_integrated { pal.text } else { pal.muted },
                    if snap.has_integrated { format!("{:.1} LUFS", snap.int_lufs) } else { "—".into() },
                    sx,
                    cy + 14.0,
                    TextAlignH::Left,
                );
                draw_mono(
                    window,
                    cx,
                    &font_bold,
                    11.5,
                    if snap.has_lra { pal.accent } else { pal.muted },
                    if snap.has_lra { format!("{:.1} LU", snap.lra_lu) } else { "—".into() },
                    sx + half_w + 4.0,
                    cy + 14.0,
                    TextAlignH::Left,
                );
                cy += 38.0;

                // Hairline divider
                window.paint_quad(fill(
                    Bounds::new(point(px(sx), px(cy)), size(px(sw), px(1.0))),
                    pal.line.alpha(lerp_f32(0.65, 0.60, d)),
                ));
                cy += 10.0;

                // Block 4: DYNAMICS (PSR)
                let psr_tag = if !active {
                    "—".to_string()
                } else if snap.psr_lu < 7.0 {
                    format!("{:.1} LU {}", snap.psr_lu, lang.pick("DENSE", "偏紧"))
                } else {
                    format!("{:.1} LU", snap.psr_lu)
                };
                draw_mono(
                    window,
                    cx,
                    &font_bold,
                    9.5,
                    pal.muted,
                    lang.pick("DYNAMICS (PSR)", "动态余量 (PSR)"),
                    sx,
                    cy,
                    TextAlignH::Left,
                );
                draw_mono(window, cx, &font_bold, 10.5, psr_col, psr_tag, sx + sw, cy - 0.5, TextAlignH::Right);
                paint_3d_unipolar_meter(
                    window,
                    pal,
                    d,
                    sx,
                    cy + 15.0,
                    sw,
                    9.0,
                    pct_psr,
                    if snap.psr_lu < 7.0 { pal.amber.alpha(0.72) } else { pal.accent_dim },
                    psr_col,
                );
                cy += 34.0;

                // Block 5: TRUE PEAK (MAX + live)
                draw_mono(
                    window,
                    cx,
                    &font_bold,
                    9.5,
                    pal.muted,
                    lang.pick("TRUE PEAK MAX", "真峰值 MAX"),
                    sx,
                    cy,
                    TextAlignH::Left,
                );
                draw_mono(
                    window,
                    cx,
                    &font_bold,
                    11.0,
                    tp_col,
                    if active { format!("{:+.1} dBTP", snap.max_tp_dbtp) } else { "—".into() },
                    sx + sw,
                    cy - 0.5,
                    TextAlignH::Right,
                );
                if active {
                    draw_mono(
                        window,
                        cx,
                        &font,
                        9.0,
                        pal.muted,
                        format!(
                            "{}  {:+.1} dBTP",
                            lang.pick("CURRENT", "当前"),
                            snap.cur_tp_dbtp
                        ),
                        sx + sw,
                        cy + 15.0,
                        TextAlignH::Right,
                    );
                }
            } else {
                // Stacked compact telemetry deck for narrow windows
                let div_y = (oy + graph_zone_h).round();
                window.paint_quad(fill(
                    Bounds::new(point(px(ox + 10.0), px(div_y)), size(px(w - 20.0), px(1.0))),
                    pal.line.alpha(lerp_f32(0.75, 0.70, d)),
                ));
                let col_gap = 16.0_f32;
                let col_w = ((w - 28.0 - col_gap) * 0.5).max(100.0);
                let c0 = ox + 14.0;
                let c1 = c0 + col_w + col_gap;
                let ty = div_y + 12.0;

                draw_mono(
                    window,
                    cx,
                    &font_bold,
                    9.0,
                    pal.muted,
                    lang.pick("SHORT-TERM", "短期响度"),
                    c0,
                    ty,
                    TextAlignH::Left,
                );
                draw_mono(
                    window, cx, &font_bold, 10.0, st_col,
                    if active { format!("{:.1} LUFS", snap.st_lufs) } else { "—".into() },
                    c0 + col_w, ty, TextAlignH::Right,
                );
                paint_3d_unipolar_meter(window, pal, d, c0, ty + 14.0, col_w, 8.5, pct_lufs(snap.st_lufs), pal.accent_dim, st_col);

                draw_mono(
                    window,
                    cx,
                    &font_bold,
                    9.0,
                    pal.muted,
                    lang.pick("DYNAMICS (PSR)", "动态余量 (PSR)"),
                    c1,
                    ty,
                    TextAlignH::Left,
                );
                draw_mono(
                    window, cx, &font_bold, 10.0, psr_col,
                    if active { format!("{:.1} LU", snap.psr_lu) } else { "—".into() },
                    c1 + col_w, ty, TextAlignH::Right,
                );
                paint_3d_unipolar_meter(window, pal, d, c1, ty + 14.0, col_w, 8.5, pct_psr, pal.accent_dim, psr_col);

                let ty2 = ty + 34.0;
                draw_mono(
                    window, cx, &font_bold, 9.5, pal.text,
                    if snap.has_integrated { format!("INT {:.1} LUFS", snap.int_lufs) } else { "INT —".into() },
                    c0, ty2, TextAlignH::Left,
                );
                draw_mono(
                    window, cx, &font_bold, 9.5, pal.accent,
                    if snap.has_lra { format!("LRA {:.1} LU", snap.lra_lu) } else { "LRA —".into() },
                    c0 + col_w, ty2, TextAlignH::Right,
                );
                draw_mono(
                    window, cx, &font_bold, 9.5, pal.muted,
                    if active { format!("MOM {:.1}", snap.mom_lufs) } else { "MOM —".into() },
                    c1, ty2, TextAlignH::Left,
                );
                draw_mono(
                    window, cx, &font_bold, 9.5, tp_col,
                    if active { format!("TP {:+.1} dBTP", snap.max_tp_dbtp) } else { "TP —".into() },
                    c1 + col_w, ty2, TextAlignH::Right,
                );
            }
        },
    )
    .size_full()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{LoudnessState, compute_monotone_tangents_into};
    use crate::audio::loudness::{LiveLoudnessSnapshot, LoudnessPoint};

    #[test]
    fn monotone_hermite_preserves_exact_extrema() {
        let pts = [(0.0_f32, 0.0), (1.0, 0.0), (2.0, 20.0), (3.0, 0.0), (4.0, 0.0)];
        let mut m = [0.0_f32; 5];
        compute_monotone_tangents_into(&pts, &mut m);
        assert_eq!(m[1], 0.0);
        assert_eq!(m[2], 0.0, "peak tangent must be zero to prevent overshoot");
        assert_eq!(m[3], 0.0);

        let pts_mono = [(0.0_f32, 0.0), (1.0, 2.0), (2.0, 12.0), (3.0, 14.0), (4.0, 14.0)];
        let mut m_mono = [0.0_f32; 5];
        compute_monotone_tangents_into(&pts_mono, &mut m_mono);
        assert!(m_mono[1] > 0.0 && m_mono[2] > 0.0);
        assert_eq!(m_mono[3], 0.0);
    }

    #[test]
    fn loudness_state_advances_smoothly_at_high_refresh_and_resets_cleanly() {
        let mut st = LoudnessState::new();
        let pt = LoudnessPoint {
            st_lufs: -18.0,
            mom_lufs: -16.0,
            tp_dbtp: -2.0,
            psr_lu: 14.0,
        };
        let mut src = LiveLoudnessSnapshot {
            st_lufs: -18.0,
            mom_lufs: -16.0,
            int_lufs: -18.0,
            lra_lu: 6.5,
            cur_tp_dbtp: -2.0,
            max_tp_dbtp: -1.5,
            psr_lu: 14.0,
            sub_phase: 0.0,
            history_ver: 1,
            has_signal: true,
            has_integrated: true,
            has_lra: true,
            history: Arc::new(vec![pt]),
        };

        // First frame snaps cleanly to live audio signal (no ramp up from -70 LUFS)
        st.step(1.0 / 144.0, true, &src);
        assert!((st.st_lufs - (-18.0)).abs() < 1e-4);
        assert_eq!(st.sub_phase, 0.0);

        // Consecutive 240 Hz frames advance `sub_phase` monotonically even between engine hops
        let mut prev_phase = st.sub_phase;
        for _ in 0..6 {
            st.step(1.0 / 240.0, true, &src);
            assert!(
                st.sub_phase > prev_phase,
                "240 Hz frame must advance sub_phase smoothly: {prev_phase} -> {}",
                st.sub_phase
            );
            prev_phase = st.sub_phase;
        }

        // Instant peak attack + smooth ballistic decay
        src.cur_tp_dbtp = -0.3;
        st.step(1.0 / 144.0, true, &src);
        assert!((st.cur_tp_dbtp - (-0.3)).abs() < 1e-4);
        src.cur_tp_dbtp = -12.0;
        st.step(1.0 / 144.0, true, &src);
        assert!(st.cur_tp_dbtp < -0.3 && st.cur_tp_dbtp > -6.0);

        // Reset snapshot clears display cleanly
        let reset_snap = LiveLoudnessSnapshot {
            history_ver: 2,
            ..LiveLoudnessSnapshot::default()
        };
        st.step(1.0 / 144.0, false, &reset_snap);
        assert!(!st.has_signal);
        assert!(st.history.is_empty());
    }
}

use std::sync::Arc;

use gpui_kit::*;

use crate::audio::loudness::{
    LUFS_HISTORY_LEN, LUFS_POINT_SECS, LiveLoudnessSnapshot, LoudnessPoint,
};
use crate::fonts::mono_canvas_font;
use crate::i18n::Lang;
use crate::spectrum::{compute_monotone_tangents_into, trace_exact_curve_with_tangents};
use crate::stereo::high_band_color;
use crate::theme::{Palette, lerp_color};
use crate::ui::{
    MonoAlign as TextAlignH, lerp_f32, paint_3d_unipolar_meter, paint_mono_text as draw_mono,
    pal_darkness,
};

const LUFS_MIN_DB: f32 = -42.0;
const LUFS_MAX_DB: f32 = 0.0;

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
        self.int_lufs = src.int_lufs;
        self.lra_lu = src.lra_lu;
        self.max_tp_dbtp = src.max_tp_dbtp;

        let dt_c = dt.clamp(0.001, 0.1);
        let ver_changed = src.history_ver != self.last_history_ver;
        if ver_changed {
            self.last_history_ver = src.history_ver;
            self.history = Arc::clone(&src.history);
            self.sub_phase = src.sub_phase.clamp(0.0, 0.999);
        } else if playing {
            // Advance scroll phase smoothly every VSync frame, phase-locked to the audio clock
            // without ever stepping backward within the same `history_ver`.
            let step_p = dt_c / LUFS_POINT_SECS;
            let pred = (self.sub_phase + step_p).clamp(0.0, 0.999);
            let target = src.sub_phase.clamp(0.0, 0.999);
            self.sub_phase = if target >= pred {
                pred + (target - pred) * 0.35
            } else if (pred - target) > 0.25 {
                self.sub_phase + step_p * 0.35
            } else {
                pred
            }
            .clamp(0.0, 0.999);
        }

        if !was_signal && src.has_signal {
            // Snap cleanly on first audible signal (no slow ramp up from -70 LUFS)
            self.st_lufs = src.st_lufs;
            self.mom_lufs = src.mom_lufs;
            self.cur_tp_dbtp = src.cur_tp_dbtp;
            self.psr_lu = src.psr_lu;
        } else if playing {
            // Ultra-responsive frame-rate-independent tracking of 300 Hz audio updates
            let k_fast = 1.0 - (-dt_c / 0.016).exp();
            self.st_lufs += (src.st_lufs - self.st_lufs) * k_fast;
            self.mom_lufs += (src.mom_lufs - self.mom_lufs) * k_fast;
            self.psr_lu += (src.psr_lu - self.psr_lu) * k_fast;

            // Instant peak attack + smooth 120 ms ballistic release for live True Peak readout
            if src.cur_tp_dbtp >= self.cur_tp_dbtp {
                self.cur_tp_dbtp = src.cur_tp_dbtp;
            } else {
                let k_rel = 1.0 - (-dt_c / 0.12).exp();
                self.cur_tp_dbtp += (src.cur_tp_dbtp - self.cur_tp_dbtp) * k_rel;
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
                let t = ((db.clamp(LUFS_MIN_DB, LUFS_MAX_DB) - LUFS_MIN_DB)
                    / (LUFS_MAX_DB - LUFS_MIN_DB))
                    .clamp(0.0, 1.0);
                gy0 + (1.0 - t) * gh
            };

            // 1. Horizontal LUFS dB grid + right-side scale ticks
            let ticks: &[i32] = if gh < 140.0 {
                &[0, -12, -24, -36]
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
                let lbl = if db == 0 {
                    " 0dB".to_string()
                } else {
                    format!("{db}")
                };
                draw_mono(
                    window,
                    cx,
                    &font,
                    9.5,
                    pal.muted,
                    lbl,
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

            // 3. Target Loudness Reference Line (automatically tracks Loudness Norm target)
            let target_clamped = target_lufs.clamp(LUFS_MIN_DB + 2.0, -6.0);
            let y_ref = (y_for_db(target_clamped) * scale).round() / scale;
            let mut ref_pb = PathBuilder::stroke(px(1.25)).dash_array(&[px(4.5), px(4.0)]);
            ref_pb.move_to(point(px(gx0), px(y_ref)));
            ref_pb.line_to(point(px(gx0 + gw), px(y_ref)));
            if let Ok(path) = ref_pb.build() {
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
                let phase = snap.sub_phase.clamp(0.0, 0.999);

                let mut st_pts = Vec::with_capacity(n_hist + 1);
                let mut mom_pts = Vec::with_capacity(n_hist + 1);
                let mut tp_pts = Vec::with_capacity(n_hist + 1);
                let mut tp_over_flags = Vec::with_capacity(n_hist + 1);

                for (i, pt) in hist.iter().enumerate() {
                    let age = (n_hist - 1 - i) as f32 + phase;
                    if age > max_slots {
                        // Interpolate exact clip crossing at the left boundary (`x = gx0`) so
                        // the curve glides smoothly out the left wall with zero jitter.
                        if let Some(next_pt) = hist.get(i + 1) {
                            let next_age = (n_hist - 1 - (i + 1)) as f32 + phase;
                            if next_age <= max_slots {
                                let t = ((age - max_slots) / (age - next_age).max(1e-4)).clamp(0.0, 1.0);
                                let st_c = pt.st_lufs + (next_pt.st_lufs - pt.st_lufs) * t;
                                let mom_c = pt.mom_lufs + (next_pt.mom_lufs - pt.mom_lufs) * t;
                                let tp_c = pt.tp_dbtp + (next_pt.tp_dbtp - pt.tp_dbtp) * t;
                                st_pts.push((gx0, y_for_db(st_c)));
                                mom_pts.push((gx0, y_for_db(mom_c)));
                                tp_pts.push((gx0, y_for_db(tp_c)));
                                tp_over_flags.push(tp_c > -1.0);
                            }
                        }
                        continue;
                    }
                    let x = gx0 + gw * (1.0 - age / max_slots);
                    st_pts.push((x, y_for_db(pt.st_lufs)));
                    mom_pts.push((x, y_for_db(pt.mom_lufs)));
                    tp_pts.push((x, y_for_db(pt.tp_dbtp)));
                    tp_over_flags.push(pt.tp_dbtp > -1.0);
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
                        if let Some(f) = tp_over_flags.last_mut() {
                            *f = *f || live_over;
                        }
                    } else {
                        st_pts.push(live_st);
                        mom_pts.push(live_mom);
                        tp_pts.push(live_tp);
                        tp_over_flags.push(live_over);
                    }
                }

                let n_pts = st_pts.len();
                if n_pts >= 2 {
                    // Single reusable tangent buffer shared across all 4 curve paths
                    // (Short-Term fill & stroke reuse one tangent pass -> 16 allocs/frame down to 1!)
                    let mut tan_buf = vec![0.0_f32; n_pts];

                    // 4a. True Peak top ridge (subtle warm amber) + red danger markers > -1.0 dBTP
                    compute_monotone_tangents_into(&tp_pts, false, &mut tan_buf);
                    let mut tp_pb = PathBuilder::stroke(px(1.15));
                    trace_exact_curve_with_tangents(&mut tp_pb, &tp_pts, &tan_buf, None, 0.68, false, true);
                    if let Ok(path) = tp_pb.build() {
                        window.paint_path(path, pal.amber.alpha(lerp_f32(0.45, 0.48, d)));
                    }
                    for (i, &over) in tp_over_flags.iter().enumerate() {
                        if over {
                            let (px_x, px_y) = tp_pts[i];
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(px(px_x - 1.25), px(px_y - 1.5)),
                                    size(px(2.5), px(3.0)),
                                ),
                                pal.danger.alpha(0.92),
                            ));
                        }
                    }

                    // 4b. Short-Term glacial fill + prebuilt crisp stroke (sharing ONE tangent pass)
                    compute_monotone_tangents_into(&st_pts, false, &mut tan_buf);
                    let mut area_pb = PathBuilder::fill();
                    area_pb.move_to(point(px(st_pts[0].0), px(g_bot)));
                    trace_exact_curve_with_tangents(&mut area_pb, &st_pts, &tan_buf, None, 0.72, false, false);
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
                    trace_exact_curve_with_tangents(&mut st_pb, &st_pts, &tan_buf, None, 0.72, false, true);
                    let st_stroke_path = st_pb.build().ok();

                    // 4c. Momentary agile trace (400 ms) reusing `tan_buf`
                    compute_monotone_tangents_into(&mom_pts, false, &mut tan_buf);
                    let mut mom_pb = PathBuilder::stroke(px(1.25));
                    trace_exact_curve_with_tangents(&mut mom_pb, &mom_pts, &tan_buf, None, 0.60, false, true);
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
                    window.paint_quad(PaintQuad {
                        bounds: Bounds::new(
                            point(px(hx - 3.2), px(hy - 3.2)),
                            size(px(6.4), px(6.4)),
                        ),
                        corner_radii: Corners::all(px(3.2)),
                        background: lerp_color(head_col, Hsla::white(), lerp_f32(0.15, 0.35, d))
                            .into(),
                        border_widths: Edges::default(),
                        border_color: transparent_black(),
                        border_style: BorderStyle::Solid,
                    });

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
                                let px_x = (gx0 + gw * (1.0 - (age_slots as f32 + phase) / max_slots))
                                    .clamp(gx0, gx0 + gw);
                                let px_y = y_for_db(pt.st_lufs);
                                let gx = (px_x * scale).round() / scale;
                                window.paint_quad(fill(
                                    Bounds::new(point(px(gx), px(gy0)), size(px(line_w), px(gh))),
                                    pal.accent.alpha(lerp_f32(0.48, 0.62, d)),
                                ));
                                window.paint_quad(PaintQuad {
                                    bounds: Bounds::new(
                                        point(px(px_x - 2.8), px(px_y - 2.8)),
                                        size(px(5.6), px(5.6)),
                                    ),
                                    corner_radii: Corners::all(px(2.8)),
                                    background: pal.accent.into(),
                                    border_widths: Edges::default(),
                                    border_color: transparent_black(),
                                    border_style: BorderStyle::Solid,
                                });

                                let age_s = (age_slots as f32 + phase) * LUFS_POINT_SECS;
                                let readout = format!(
                                    "-{age_s:.1}s  ·  ST {:.1}  ·  MOM {:.1}  ·  TP {:+.1}  ·  PSR {:.1} LU",
                                    pt.st_lufs, pt.mom_lufs, pt.tp_dbtp, pt.psr_lu
                                );
                                let run = TextRun {
                                    len: readout.len(),
                                    font: font_bold.clone(),
                                    color: pal.text,
                                    background_color: None,
                                    underline: None,
                                    strikethrough: None,
                                };
                                let shaped = window.text_system().shape_line(
                                    readout.into(),
                                    px(10.0),
                                    &[run],
                                    None,
                                );
                                let tw: f32 = shaped.width.into();
                                let pill_w = tw + 14.0;
                                let pill_h = 19.0_f32;
                                let pill_x = (px_x - pill_w * 0.5)
                                    .clamp(gx0 + 4.0, (gx0 + gw - pill_w - 4.0).max(gx0 + 4.0));
                                let pill_y = gy0 + 4.0;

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
                    }
                }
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

    use super::LoudnessState;
    use crate::audio::loudness::{LiveLoudnessSnapshot, LoudnessPoint};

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

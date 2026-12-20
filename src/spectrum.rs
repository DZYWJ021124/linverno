use gpui_kit::*;
use std::sync::Arc;

use crate::theme::Palette;

pub const BAND_N: usize = 160;
pub const DB_CEIL: f32 = 0.0;

const F_MIN: f32 = 20.0;
const F_MAX: f32 = 24_000.0;

#[inline]
pub fn f_to_x(f: f32) -> f32 {
    ((f / F_MIN).ln() / (F_MAX / F_MIN).ln()).clamp(0.0, 1.0)
}

#[derive(Clone)]
pub struct SpectrumState {
    pub disp: [f32; BAND_N],
    pub peak: [f32; BAND_N],
    pub peak_hold: [f32; BAND_N],
    pub db_floor: f32,
    pub level: f32,
    pub meter_db: f32,
    pub rms: f32,
    pub clipped: bool,
    pub frozen: bool,
    pub has_content: bool,
    pub settled: bool,
}

impl SpectrumState {
    pub fn new(db_floor: f32) -> Self {
        let floor = if (db_floor - (-60.0)).abs() < 1.0 {
            -60.0
        } else if (db_floor - (-96.0)).abs() < 1.0 {
            -96.0
        } else {
            -72.0
        };
        Self {
            disp: [floor; BAND_N],
            peak: [floor; BAND_N],
            peak_hold: [0.0; BAND_N],
            db_floor: floor,
            level: 0.0,
            meter_db: floor,
            rms: 0.0,
            clipped: false,
            frozen: false,
            has_content: false,
            settled: true,
        }
    }

    pub fn set_db_floor(&mut self, floor: f32) {
        self.db_floor = floor;
        for i in 0..BAND_N {
            if self.disp[i] < floor {
                self.disp[i] = floor;
            }
            if self.peak[i] < floor {
                self.peak[i] = floor;
            }
        }
        self.settled = false;
    }

    /// Advances display smoothing & peak hold from zero-phase multi-resolution FFT band dB values.
    /// When `playing` is false and bars/peaks finish decaying to `db_floor`, sets `settled = true`
    /// so the animation loop stops completely (0% CPU/GPU idle).
    pub fn step(
        &mut self,
        dt: f32,
        playing: bool,
        has_content: bool,
        target_bands: &[f32; BAND_N],
        rms: f32,
        clipped: bool,
    ) {
        let dt = dt.clamp(0.001, 0.1);
        let floor = self.db_floor;
        self.has_content = has_content;
        self.rms = if playing { rms } else { 0.0 };
        self.clipped = playing && clipped;

        if self.frozen && playing {
            return;
        }

        // Ultra-fast attack (snaps to transient peak on the exact beat) + silky smooth release
        let k_atk = 1.0 - (1.0 - 0.94_f32).powf(dt * 60.0);
        let k_rel = 1.0 - (1.0 - 0.14_f32).powf(dt * 60.0);
        let k_ma = 1.0 - (1.0 - 0.88_f32).powf(dt * 60.0);
        let k_mr = 1.0 - (1.0 - 0.13_f32).powf(dt * 60.0);

        let has_signal = playing || rms > 1e-6;
        if has_signal {
            self.settled = false;
        }

        // Real-time RMS level meter smoothing
        let rms_db = 20.0 * (self.rms + 1e-9).log10();
        let km = if rms_db > self.meter_db { k_ma } else { k_mr };
        self.meter_db += (rms_db - self.meter_db) * km;
        if !has_signal && self.meter_db < -60.0 {
            self.meter_db = floor;
        }
        self.level = ((self.meter_db + 54.0) / 54.0).clamp(0.0, 1.0);

        let mut all_at_floor = !has_signal && self.level <= 0.001;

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

            if self.disp[i] >= self.peak[i] {
                self.peak[i] = self.disp[i];
                self.peak_hold[i] = 3.5;
            } else if self.peak_hold[i] > 0.0 {
                self.peak_hold[i] -= dt;
            } else {
                self.peak[i] = (self.peak[i] - 22.0 * dt).max(self.disp[i]);
            }

            if all_at_floor && (self.disp[i] > floor + 0.05 || self.peak[i] > floor + 0.05) {
                all_at_floor = false;
            }
        }

        if all_at_floor {
            self.level = 0.0;
            self.settled = true;
        }
    }
}

fn freq_grid() -> &'static [(f32, Option<&'static str>, bool)] {
    static GRID: std::sync::OnceLock<Vec<(f32, Option<&'static str>, bool)>> =
        std::sync::OnceLock::new();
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
                out.push((f, label, m == 1));
            }
        }
        out
    })
}

/// Computes Fritsch-Carlson monotone cubic Hermite tangents for `pts`.
/// Guarantees C1-smooth Catmull-Rom-style curves with strictly zero ringing or overshoot
/// below the dB floor or above 0 dB.
fn compute_monotone_tangents(pts: &[(f32, f32)], tangents: &mut [f32]) {
    let n = pts.len();
    if n < 2 {
        if n == 1 {
            tangents[0] = 0.0;
        }
        return;
    }
    let mut prev_m = (pts[1].1 - pts[0].1) / (pts[1].0 - pts[0].0).max(1e-4);
    tangents[0] = prev_m;
    for i in 1..(n - 1) {
        let next_m = (pts[i + 1].1 - pts[i].1) / (pts[i + 1].0 - pts[i].0).max(1e-4);
        if prev_m * next_m <= 0.0 {
            tangents[i] = 0.0;
        } else {
            tangents[i] = 2.0 * prev_m * next_m / (prev_m + next_m);
        }
        prev_m = next_m;
    }
    tangents[n - 1] = prev_m;
}

/// Appends forward cubic Bézier spline segments through `pts[0..n]` (caller starts at `pts[0]`).
fn append_smooth_spline_forward(
    pb: &mut PathBuilder,
    pts: &[(f32, f32)],
    tangents: &[f32],
    y_min: f32,
    y_max: f32,
) {
    for i in 0..pts.len().saturating_sub(1) {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[i + 1];
        let dx = x1 - x0;
        let c1x = x0 + dx / 3.0;
        let c1y = (y0 + tangents[i] * dx / 3.0).clamp(y_min, y_max);
        let c2x = x1 - dx / 3.0;
        let c2y = (y1 - tangents[i + 1] * dx / 3.0).clamp(y_min, y_max);
        pb.cubic_bezier_to(
            point(px(x1), px(y1)),
            point(px(c1x), px(c1y)),
            point(px(c2x), px(c2y)),
        );
    }
}

/// Appends reverse cubic Bézier spline segments from `pts[n-1]` back to `pts[0]`
/// (exact geometric inverse of `append_smooth_spline_forward`, for closed envelope paths).
fn append_smooth_spline_reverse(
    pb: &mut PathBuilder,
    pts: &[(f32, f32)],
    tangents: &[f32],
    y_min: f32,
    y_max: f32,
) {
    for i in (0..pts.len().saturating_sub(1)).rev() {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[i + 1];
        let dx = x1 - x0;
        let c1x = x0 + dx / 3.0;
        let c1y = (y0 + tangents[i] * dx / 3.0).clamp(y_min, y_max);
        let c2x = x1 - dx / 3.0;
        let c2y = (y1 - tangents[i + 1] * dx / 3.0).clamp(y_min, y_max);
        pb.cubic_bezier_to(
            point(px(x0), px(y0)),
            point(px(c2x), px(c2y)),
            point(px(c1x), px(c1y)),
        );
    }
}

/// Renders the Analyzer card spectrum purely as a precision continuous cubic Bézier spline curve
/// with translucent area fill, subtle peak-hold envelope, and luminous primary stroke (zero bars).
pub fn render_spectrum_canvas(state: Arc<SpectrumState>, pal: Palette) -> impl IntoElement {
    let db_floor = state.db_floor;

    canvas(
        move |bounds, _window, _cx| bounds,
        move |bounds, _, window, cx| {
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            if w <= 24.0 || h <= 24.0 {
                return;
            }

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

            let db_to_y = |db: f32| -> f32 {
                let t = ((db - db_floor) / (DB_CEIL - db_floor)).clamp(0.0, 1.0);
                y0 + (1.0 - t) * area_h
            };

            let mut font = window.text_style().font();
            font.family = crate::fonts::FONT_MONO.into();
            let axis_font_size = px(10.0);
            let axis_color = pal.muted;

            // 1. Vertical logarithmic frequency grid + labels
            for &(f, label, major) in freq_grid() {
                let gx = (x0 + f_to_x(f) * area_w).floor();
                window.paint_quad(fill(
                    Bounds::new(point(px(gx), px(y0)), size(px(1.0), px(area_h + 4.0))),
                    if major { pal.grid_major } else { pal.grid },
                ));
                if let Some(lbl) = label {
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
                    let tx = (gx - tw * 0.5).clamp(x0 - 2.0, x0 + area_w - tw + 4.0);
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
                let gy = db_to_y(db as f32).floor();
                window.paint_quad(fill(
                    Bounds::new(point(px(x0), px(gy)), size(px(area_w + 4.0), px(1.0))),
                    if db == 0 { pal.grid_major } else { pal.grid },
                ));
                let txt = if db == 0 {
                    "-00dB".to_string()
                } else {
                    format!("{db}dB")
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
                        .shape_line(txt.into(), axis_font_size, &[run], None);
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
            let gy = base_y.floor();
            window.paint_quad(fill(
                Bounds::new(point(px(x0), px(gy)), size(px(area_w + 4.0), px(1.0))),
                pal.grid_major,
            ));
            let floor_txt = format!("{}dB", db_floor as i32);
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
                    .shape_line(floor_txt.into(), axis_font_size, &[run], None);
            let _ = shaped.paint(
                point(px(x0 + area_w + 10.0), px(gy - 6.0)),
                px(12.0),
                TextAlign::Left,
                None,
                window,
                cx,
            );

            // 3. Build 160-point smooth display & peak-hold trajectories spanning [x0, x0 + area_w]
            let mut disp_pts = [(0.0_f32, 0.0_f32); BAND_N];
            let mut peak_pts = [(0.0_f32, 0.0_f32); BAND_N];
            let mut any_disp = false;
            let mut any_peak = false;
            let denom = (BAND_N - 1) as f32;
            for i in 0..BAND_N {
                let px_x = x0 + area_w * (i as f32 / denom);
                let d_db = state.disp[i];
                let p_db = state.peak[i];
                if d_db > db_floor + 0.08 {
                    any_disp = true;
                }
                if p_db > db_floor + 0.08 {
                    any_peak = true;
                }
                disp_pts[i] = (px_x, db_to_y(d_db));
                peak_pts[i] = (px_x, db_to_y(p_db));
            }

            let mut disp_tan = [0.0_f32; BAND_N];
            let mut peak_tan = [0.0_f32; BAND_N];
            compute_monotone_tangents(&disp_pts, &mut disp_tan);
            if any_peak {
                compute_monotone_tangents(&peak_pts, &mut peak_tan);
            }

            let clip_bounds = Bounds::new(
                point(px(x0 - 2.0), px(y0 - 3.0)),
                size(px(area_w + 4.0), px(area_h + 6.0)),
            );

            window.with_content_mask(Some(ContentMask { bounds: clip_bounds }), |window| {
                // 4. Translucent peak-hold envelope between peak spline and live spline
                if any_peak {
                    let mut env = PathBuilder::fill();
                    env.move_to(point(px(peak_pts[0].0), px(peak_pts[0].1)));
                    append_smooth_spline_forward(&mut env, &peak_pts, &peak_tan, y0, base_y);
                    env.line_to(point(px(disp_pts[BAND_N - 1].0), px(disp_pts[BAND_N - 1].1)));
                    append_smooth_spline_reverse(&mut env, &disp_pts, &disp_tan, y0, base_y);
                    env.close();
                    if let Ok(path) = env.build() {
                        window.paint_path(
                            path,
                            pal.accent.alpha(if pal.dark { 0.11 } else { 0.10 }),
                        );
                    }
                }

                // 5. Main smooth curve area fill (vertical glacial gradient)
                if any_disp {
                    let mut fill_pb = PathBuilder::fill();
                    fill_pb.move_to(point(px(x0), px(base_y)));
                    fill_pb.line_to(point(px(disp_pts[0].0), px(disp_pts[0].1)));
                    append_smooth_spline_forward(&mut fill_pb, &disp_pts, &disp_tan, y0, base_y);
                    fill_pb.line_to(point(px(x0 + area_w), px(base_y)));
                    fill_pb.close();
                    if let Ok(path) = fill_pb.build() {
                        let fill_grad = linear_gradient(
                            180.0,
                            linear_color_stop(
                                pal.accent.alpha(if pal.dark { 0.36 } else { 0.26 }),
                                0.0,
                            ),
                            linear_color_stop(
                                pal.accent_dim.alpha(if pal.dark { 0.03 } else { 0.02 }),
                                1.0,
                            ),
                        );
                        window.paint_path(path, fill_grad);
                    }
                }

                // 6. Peak-hold delicate hairline spline
                if any_peak {
                    let mut pk_pb = PathBuilder::stroke(px(1.15)).with_style(PathStyle::Stroke(
                        StrokeOptions {
                            line_width: 1.15,
                            line_cap: LineCap::Round,
                            line_join: LineJoin::Round,
                            ..Default::default()
                        },
                    ));
                    pk_pb.move_to(point(px(peak_pts[0].0), px(peak_pts[0].1)));
                    append_smooth_spline_forward(&mut pk_pb, &peak_pts, &peak_tan, y0, base_y);
                    if let Ok(path) = pk_pb.build() {
                        let pk_col = if pal.dark {
                            Hsla::from(rgb(0xdff8fb)).alpha(0.48)
                        } else {
                            pal.amber.alpha(0.58)
                        };
                        window.paint_path(path, pk_col);
                    }
                }

                // 7. Primary live spline: soft outer halo + razor-crisp luminous stroke
                if any_disp {
                    let mut glow_pb = PathBuilder::stroke(px(4.5)).with_style(PathStyle::Stroke(
                        StrokeOptions {
                            line_width: 4.5,
                            line_cap: LineCap::Round,
                            line_join: LineJoin::Round,
                            ..Default::default()
                        },
                    ));
                    glow_pb.move_to(point(px(disp_pts[0].0), px(disp_pts[0].1)));
                    append_smooth_spline_forward(&mut glow_pb, &disp_pts, &disp_tan, y0, base_y);
                    if let Ok(path) = glow_pb.build() {
                        window.paint_path(
                            path,
                            pal.accent.alpha(if pal.dark { 0.22 } else { 0.14 }),
                        );
                    }
                }

                let mut line_pb = PathBuilder::stroke(px(2.0)).with_style(PathStyle::Stroke(
                    StrokeOptions {
                        line_width: 2.0,
                        line_cap: LineCap::Round,
                        line_join: LineJoin::Round,
                        ..Default::default()
                    },
                ));
                line_pb.move_to(point(px(disp_pts[0].0), px(disp_pts[0].1)));
                append_smooth_spline_forward(&mut line_pb, &disp_pts, &disp_tan, y0, base_y);
                if let Ok(path) = line_pb.build() {
                    let stroke_bg: Background = if any_disp && pal.dark {
                        linear_gradient(
                            180.0,
                            linear_color_stop(Hsla::from(rgb(0xa8faff)), 0.0),
                            linear_color_stop(pal.accent, 1.0),
                        )
                    } else if any_disp {
                        pal.accent.into()
                    } else {
                        pal.accent.alpha(if pal.dark { 0.50 } else { 0.42 }).into()
                    };
                    window.paint_path(path, stroke_bg);
                }
            });

            // 8. Idle watermark when no track is loaded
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
                let cx_pos = x0 + f_to_x(1000.0) * area_w - tw * 0.5;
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

            // 9. HOLD badge when frozen
            if state.frozen && state.has_content {
                let bx = x0 + 6.0;
                let by = y0 + 6.0;
                window.paint_quad(PaintQuad {
                    bounds: Bounds::new(point(px(bx), px(by)), size(px(44.0), px(20.0))),
                    corner_radii: Corners::all(px(3.0)),
                    background: pal.amber_soft.into(),
                    border_widths: Edges::all(px(1.0)),
                    border_color: pal.amber,
                    border_style: BorderStyle::Solid,
                });
                let run = TextRun {
                    len: 4,
                    font,
                    color: pal.amber,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let shaped =
                    window
                        .text_system()
                        .shape_line("HOLD".into(), px(10.0), &[run], None);
                let _ = shaped.paint(
                    point(px(bx + 8.0), px(by + 4.0)),
                    px(12.0),
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
        },
    )
    .size_full()
}

/// Exact integer physical-pixel horizontal grid for ambient background spectrum bars.
/// Every bar has identical physical width `bw_phys` and identical physical gap `gap_phys`
/// across all DPI scales (`100%`, `125%`, `150%`, `175%`, `200%`), completely eliminating
/// subpixel rounding Moiré artifacts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlignedBarLayout {
    pub x0_phys: f32,
    pub step_phys: f32,
    pub bw_phys: f32,
    pub gap_phys: f32,
    pub count: usize,
    pub scale: f32,
}

pub fn compute_aligned_bar_layout(
    ox: f32,
    w: f32,
    scale: f32,
    target_logical_pitch: f32,
) -> Option<AlignedBarLayout> {
    let scale = if scale.is_finite() && scale > 0.25 {
        scale
    } else {
        1.0
    };
    let total_w_phys = (w * scale).floor();
    if total_w_phys < 32.0 {
        return None;
    }
    let step_phys = (target_logical_pitch * scale).round().max(4.0);
    let gap_phys = (step_phys * 0.26).round().max(1.0).min(step_phys - 2.0);
    let bw_phys = step_phys - gap_phys;
    let avail_phys = (total_w_phys - 2.0 * gap_phys).max(step_phys);
    let count = ((avail_phys + gap_phys) / step_phys).floor() as usize;
    if count < 4 {
        return None;
    }
    let used_phys = count as f32 * step_phys - gap_phys;
    let x0_phys = (ox * scale).round() + ((total_w_phys - used_phys) * 0.5).floor();
    Some(AlignedBarLayout {
        x0_phys,
        step_phys,
        bw_phys,
        gap_phys,
        count,
        scale,
    })
}

#[inline]
fn sample_band_norm(disp: &[f32; BAND_N], db_floor: f32, u: f32) -> f32 {
    let f = (u.clamp(0.0, 1.0)) * (BAND_N - 1) as f32;
    let i0 = (f.floor() as usize).min(BAND_N - 1);
    let i1 = (i0 + 1).min(BAND_N - 1);
    let frac = f - i0 as f32;
    let db = disp[i0] + (disp[i1] - disp[i0]) * frac;
    ((db - db_floor) / (DB_CEIL - db_floor)).clamp(0.0, 1.0)
}

/// Full-window ambient spectrum bars rendered on the base window layer behind frosted cards.
/// Every bar edge and gap snaps to exact integer physical pixels for razor-uniform spacing.
pub fn render_window_bg_bars(state: Arc<SpectrumState>, pal: Palette) -> impl IntoElement {
    canvas(
        move |bounds, _window, _cx| bounds,
        move |bounds, _, window, _cx| {
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            if w <= 32.0 || h <= 48.0 {
                return;
            }
            let scale = window.scale_factor();
            let ox: f32 = bounds.origin.x.into();
            let oy: f32 = bounds.origin.y.into();

            let Some(layout) = compute_aligned_bar_layout(ox, w, scale, 7.0) else {
                return;
            };

            let db_floor = state.db_floor;
            let base_y_phys = ((oy + h) * layout.scale).round();
            // Rise gently from window bottom up to ~78% window height (staying cleanly below titlebar)
            let max_h_phys = ((h * 0.78) * layout.scale).floor().max(16.0);
            let bw = layout.bw_phys / layout.scale;
            let top_radius = if bw >= 3.5 { px(1.5) } else { px(0.0) };

            let top_alpha_max = if pal.dark { 0.30 } else { 0.24 };
            let bot_alpha = if pal.dark { 0.04 } else { 0.03 };
            let bright_tip = if pal.dark {
                Hsla::from(rgb(0x88f4fa))
            } else {
                pal.accent
            };

            let denom = (layout.count - 1).max(1) as f32;
            for k in 0..layout.count {
                let u = k as f32 / denom;
                let norm = sample_band_norm(&state.disp, db_floor, u);
                if norm <= 0.004 {
                    continue;
                }
                // Subtle perceptual curve so quiet passages breathe softly while strong peaks rise smoothly
                let shaped = norm.powf(1.12);
                let bh_phys = (shaped * max_h_phys).round().max(1.0);
                let bx_phys = layout.x0_phys + k as f32 * layout.step_phys;
                let by_phys = base_y_phys - bh_phys;

                let bx = bx_phys / layout.scale;
                let by = by_phys / layout.scale;
                let bh = bh_phys / layout.scale;

                let top_col = if norm > 0.72 && pal.dark {
                    let t = ((norm - 0.72) / 0.28).clamp(0.0, 1.0);
                    let ar = pal.accent.to_rgb();
                    let br = bright_tip.to_rgb();
                    Hsla::from(Rgba {
                        r: ar.r + (br.r - ar.r) * t,
                        g: ar.g + (br.g - ar.g) * t,
                        b: ar.b + (br.b - ar.b) * t,
                        a: top_alpha_max * (0.45 + 0.55 * norm),
                    })
                } else {
                    pal.accent.alpha(top_alpha_max * (0.45 + 0.55 * norm))
                };

                let bar_grad = linear_gradient(
                    180.0,
                    linear_color_stop(top_col, 0.0),
                    linear_color_stop(pal.accent_dim.alpha(bot_alpha), 1.0),
                );
                window.paint_quad(PaintQuad {
                    bounds: Bounds::new(point(px(bx), px(by)), size(px(bw), px(bh))),
                    corner_radii: Corners {
                        top_left: top_radius,
                        top_right: top_radius,
                        bottom_right: px(0.0),
                        bottom_left: px(0.0),
                    },
                    background: bar_grad,
                    border_widths: Edges::default(),
                    border_color: transparent_black(),
                    border_style: BorderStyle::Solid,
                });
            }
        },
    )
    .size_full()
}

#[cfg(test)]
mod tests {
    use super::{compute_aligned_bar_layout, compute_monotone_tangents};

    #[test]
    fn aligned_bg_bars_have_zero_subpixel_drift_across_dpi_scales() {
        for &scale in &[1.0_f32, 1.25, 1.5, 1.75, 2.0] {
            for &width in &[900.0_f32, 1100.0, 1440.0, 1920.0] {
                let lay = compute_aligned_bar_layout(0.0, width, scale, 7.0)
                    .expect("valid layout");
                assert_eq!(lay.step_phys.fract(), 0.0, "step must be integer physical px");
                assert_eq!(lay.bw_phys.fract(), 0.0, "width must be integer physical px");
                assert_eq!(lay.gap_phys.fract(), 0.0, "gap must be integer physical px");
                assert_eq!(lay.x0_phys.fract(), 0.0, "origin must be integer physical px");
                assert_eq!(lay.bw_phys + lay.gap_phys, lay.step_phys);

                // Verify every single adjacent bar gap is bit-for-bit identical in physical pixels
                let mut prev_right = lay.x0_phys + lay.bw_phys;
                for k in 1..lay.count {
                    let left = lay.x0_phys + k as f32 * lay.step_phys;
                    let gap = left - prev_right;
                    assert!(
                        (gap - lay.gap_phys).abs() < 1e-5,
                        "bar {k} gap drift at scale={scale} w={width}: got {gap}, expected {}",
                        lay.gap_phys
                    );
                    prev_right = left + lay.bw_phys;
                }
            }
        }
    }

    #[test]
    fn monotone_tangents_have_zero_slope_at_isolated_peak_and_flat_floor() {
        let pts = [
            (0.0_f32, 100.0_f32),
            (10.0, 100.0),
            (20.0, 20.0),
            (30.0, 100.0),
            (40.0, 100.0),
        ];
        let mut tan = [0.0_f32; 5];
        compute_monotone_tangents(&pts, &mut tan);
        assert_eq!(tan[1], 0.0, "valley before peak must not dip below floor");
        assert_eq!(tan[2], 0.0, "peak crest must have horizontal tangent");
        assert_eq!(tan[3], 0.0, "valley after peak must not dip below floor");
    }
}

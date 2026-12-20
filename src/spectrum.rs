use gpui_kit::*;
use std::sync::Arc;

use crate::theme::Palette;

pub const BAND_N: usize = 160;
pub const DB_CEIL: f32 = 0.0;

const F_MIN: f32 = 20.0;
const F_MAX: f32 = 24_000.0;

/// Beat-length peak freeze duration (seconds) before gravity drop begins.
const PEAK_HOLD_SECS: f32 = 0.55;
/// Ballistic downward acceleration (dB / s²) for crisp, rhythmic node drops.
const PEAK_GRAVITY_DB_S2: f32 = 155.0;
const PEAK_MAX_VEL_DB_S: f32 = 190.0;

#[inline]
pub fn f_to_x(f: f32) -> f32 {
    ((f / F_MIN).ln() / (F_MAX / F_MIN).ln()).clamp(0.0, 1.0)
}

#[derive(Clone)]
pub struct SpectrumState {
    pub disp: [f32; BAND_N],
    pub peak: [f32; BAND_N],
    pub peak_hold: [f32; BAND_N],
    pub peak_vel: [f32; BAND_N],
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
            peak_vel: [0.0; BAND_N],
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
                self.peak_vel[i] = 0.0;
            }
        }
        self.settled = false;
    }

    /// Advances punchy display ballistics & gravity-accelerated peak-hold nodes from zero-phase
    /// multi-resolution FFT band dB values. Sets `settled = true` once fully decayed (0% CPU/GPU idle).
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

        // Instant transient attack (explosive snap on kicks/snares) + brisk release to open clear
        // separation beneath the frozen peak-hold nodes.
        let k_atk = 1.0 - (1.0 - 0.97_f32).powf(dt * 60.0);
        let k_rel = 1.0 - (1.0 - 0.22_f32).powf(dt * 60.0);
        let k_ma = 1.0 - (1.0 - 0.90_f32).powf(dt * 60.0);
        let k_mr = 1.0 - (1.0 - 0.16_f32).powf(dt * 60.0);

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

#[inline]
fn lerp_hsla_s(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let ar = a.to_rgb();
    let br = b.to_rgb();
    let t = t.clamp(0.0, 1.0);
    Rgba {
        r: ar.r + (br.r - ar.r) * t,
        g: ar.g + (br.g - ar.g) * t,
        b: ar.b + (br.b - ar.b) * t,
        a: ar.a + (br.a - ar.a) * t,
    }
    .into()
}

/// Exact integer physical-pixel horizontal grid for spectrum bars & peak-hold caps.
/// Every bar has identical physical width `bw_phys` and identical physical gap `gap_phys`
/// across all DPI scales (`100%`, `125%`, `150%`, `175%`, `200%`), completely eliminating
/// periodic subpixel rounding Moiré gaps.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlignedBarLayout {
    pub x0_phys: f32,
    pub step_phys: f32,
    pub bw_phys: f32,
    pub gap_phys: f32,
    pub used_phys: f32,
    pub count: usize,
    pub scale: f32,
}

/// Computes an exact integer physical-pixel grid for a FIXED number of bars (`count`, e.g. 160)
/// inside `[ox, ox + w]`, centered horizontally with zero subpixel drift.
pub fn compute_fixed_count_bar_layout(
    ox: f32,
    w: f32,
    scale: f32,
    count: usize,
) -> Option<AlignedBarLayout> {
    if count == 0 {
        return None;
    }
    let scale = if scale.is_finite() && scale > 0.25 {
        scale
    } else {
        1.0
    };
    let total_w_phys = (w * scale).floor();
    if total_w_phys < (count as f32 * 2.0) {
        return None;
    }
    let step_phys = (total_w_phys / count as f32).floor().max(2.0);
    let gap_phys = (step_phys * 0.24)
        .round()
        .max(1.0)
        .min((step_phys - 1.0).max(1.0));
    let bw_phys = (step_phys - gap_phys).max(1.0);
    let used_phys = count as f32 * step_phys - gap_phys;
    let x0_phys = (ox * scale).round() + ((total_w_phys - used_phys) * 0.5).floor();
    Some(AlignedBarLayout {
        x0_phys,
        step_phys,
        bw_phys,
        gap_phys,
        used_phys,
        count,
        scale,
    })
}

/// Computes an edge-to-edge integer physical-pixel grid filling `[ox, ox + w]` at approximately
/// `target_logical_pitch` logical pixels per bar (used for the full-window ambient background).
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
        used_phys,
        count,
        scale,
    })
}

/// Renders the Analyzer card with 160 integer-physical-pixel-aligned spectrum bars (zero periodic
/// 4-bar Moiré gap at any DPI) paired with crisp 1:1 discrete peak-hold nodes that freeze on beats
/// and accelerate downward under gravity.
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

            let scale = window.scale_factor();
            let pad_top = 14.0_f32;
            let pad_right = 56.0_f32;
            let pad_bottom = 26.0_f32;
            let pad_left = 10.0_f32;

            let ox: f32 = bounds.origin.x.into();
            let oy: f32 = bounds.origin.y.into();
            let avail_w = (w - pad_left - pad_right).max(10.0);
            let area_h = (h - pad_top - pad_bottom).max(10.0);
            let raw_x0 = ox + pad_left;
            let y0 = oy + pad_top;
            let base_y = y0 + area_h;

            // Snap the 160-bar plot box to exact integer physical pixels so bar #0 sits flush on
            // the 20Hz left line, bar #159 sits flush on the right edge, and every single gap is identical.
            let bar_layout = compute_fixed_count_bar_layout(raw_x0, avail_w, scale, BAND_N);
            let (x0, area_w) = if let Some(lay) = bar_layout {
                (lay.x0_phys / lay.scale, lay.used_phys / lay.scale)
            } else {
                (raw_x0, avail_w)
            };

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
                let gx = ((x0 + f_to_x(f) * area_w) * scale).floor() / scale;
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
                let gy = (db_to_y(db as f32) * scale).floor() / scale;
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
            let gy = (base_y * scale).floor() / scale;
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

            let mut any_peak = false;
            for i in 0..BAND_N {
                if state.peak[i] > db_floor + 0.1 {
                    any_peak = true;
                    break;
                }
            }

            if let Some(lay) = bar_layout {
                let bw = lay.bw_phys / lay.scale;
                let base_y_phys = (base_y * lay.scale).round();
                let min_bar_h_phys = (2.0 * lay.scale).round().max(2.0);
                let cap_h_phys = (2.0 * lay.scale).round().max(2.0);
                let cap_h = cap_h_phys / lay.scale;

                // 3. Subtle translucent peak envelope fill between live bar tops and frozen peaks
                if any_peak {
                    let mut env = PathBuilder::fill();
                    let cx_i = |i: usize| -> f32 {
                        (lay.x0_phys + i as f32 * lay.step_phys + lay.bw_phys * 0.5) / lay.scale
                    };
                    env.move_to(point(px(x0), px(db_to_y(state.disp[0]))));
                    for i in 0..BAND_N {
                        env.line_to(point(px(cx_i(i)), px(db_to_y(state.disp[i]))));
                    }
                    env.line_to(point(px(x0 + area_w), px(db_to_y(state.disp[BAND_N - 1]))));
                    env.line_to(point(px(x0 + area_w), px(db_to_y(state.peak[BAND_N - 1]))));
                    for i in (0..BAND_N).rev() {
                        env.line_to(point(px(cx_i(i)), px(db_to_y(state.peak[i]))));
                    }
                    env.line_to(point(px(x0), px(db_to_y(state.peak[0]))));
                    env.close();
                    if let Ok(path) = env.build() {
                        window.paint_path(
                            path,
                            pal.accent.alpha(if pal.dark { 0.10 } else { 0.09 }),
                        );
                    }
                }

                // 4. 160 integer-physical-pixel-aligned spectrum bars (high visual punch, zero Moiré)
                let top_bright = if pal.dark {
                    Hsla::from(rgb(0xa4faff))
                } else {
                    pal.accent
                };
                let bar_bot = pal.accent_dim.alpha(if pal.dark { 0.45 } else { 0.55 });
                let radius = if bw >= 3.0 {
                    px((bw * 0.25).min(1.5))
                } else {
                    px(0.0)
                };

                for i in 0..BAND_N {
                    let db = state.disp[i];
                    let by_raw = db_to_y(db);
                    let bh_phys = ((base_y - by_raw) * lay.scale).round().max(min_bar_h_phys);
                    let by = (base_y_phys - bh_phys) / lay.scale;
                    let bh = bh_phys / lay.scale;
                    let bx = (lay.x0_phys + i as f32 * lay.step_phys) / lay.scale;

                    let norm_h = ((db - db_floor) / (DB_CEIL - db_floor)).clamp(0.0, 1.0);
                    let bar_top = if norm_h > 0.72 && pal.dark {
                        let t = ((norm_h - 0.72) / 0.28).clamp(0.0, 1.0);
                        lerp_hsla_s(pal.accent, top_bright, t)
                    } else {
                        pal.accent
                    };
                    let bar_grad = linear_gradient(
                        180.0,
                        linear_color_stop(bar_top, 0.0),
                        linear_color_stop(bar_bot, 1.0),
                    );
                    window.paint_quad(PaintQuad {
                        bounds: Bounds::new(point(px(bx), px(by)), size(px(bw), px(bh))),
                        corner_radii: Corners {
                            top_left: radius,
                            top_right: radius,
                            bottom_right: px(0.0),
                            bottom_left: px(0.0),
                        },
                        background: bar_grad,
                        border_widths: Edges::default(),
                        border_color: transparent_black(),
                        border_style: BorderStyle::Solid,
                    });
                }

                // 5. 160 discrete peak-hold caps aligned 1:1 over every bar ("节点定格 -> 重力坠落")
                if any_peak {
                    let cool_cap_dark = Hsla::from(rgb(0xe8fcff));
                    for i in 0..BAND_N {
                        let pk_db = state.peak[i];
                        if pk_db <= db_floor + 0.25 {
                            continue;
                        }
                        let py = db_to_y(pk_db);
                        if py >= base_y - 2.0 {
                            continue;
                        }
                        let is_holding = state.peak_hold[i] > 0.001;
                        let norm = ((pk_db - db_floor) / (DB_CEIL - db_floor)).clamp(0.0, 1.0);
                        let hot = ((norm - 0.78) / 0.22).clamp(0.0, 1.0);
                        let alpha = if is_holding {
                            if pal.dark { 0.94 } else { 0.90 }
                        } else if pal.dark {
                            0.66
                        } else {
                            0.64
                        };
                        let col = if pal.dark {
                            lerp_hsla_s(cool_cap_dark, pal.amber, hot).alpha(alpha)
                        } else {
                            pal.amber.alpha(alpha)
                        };
                        let bx = (lay.x0_phys + i as f32 * lay.step_phys) / lay.scale;
                        let py_snap =
                            ((py * lay.scale).round().max(y0 * lay.scale)) / lay.scale;
                        window.paint_quad(fill(
                            Bounds::new(point(px(bx), px(py_snap)), size(px(bw), px(cap_h))),
                            col,
                        ));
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

            // 7. HOLD badge when frozen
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

#[inline]
fn sample_band_norm(disp: &[f32; BAND_N], db_floor: f32, u: f32) -> f32 {
    let f = (u.clamp(0.0, 1.0)) * (BAND_N - 1) as f32;
    let i0 = (f.floor() as usize).min(BAND_N - 1);
    let i1 = (i0 + 1).min(BAND_N - 1);
    let frac = f - i0 as f32;
    let db = disp[i0] + (disp[i1] - disp[i0]) * frac;
    ((db - db_floor) / (DB_CEIL - db_floor)).clamp(0.0, 1.0)
}

/// Full-window ambient spectrum bars (live energy only, no peak-hold caps) rendered on the base
/// window layer behind frosted cards. Every bar edge and gap snaps to exact integer physical pixels.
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
                let shaped = norm.powf(1.08);
                let bh_phys = (shaped * max_h_phys).round().max(1.0);
                let bx_phys = layout.x0_phys + k as f32 * layout.step_phys;
                let by_phys = base_y_phys - bh_phys;

                let bx = bx_phys / layout.scale;
                let by = by_phys / layout.scale;
                let bh = bh_phys / layout.scale;

                let top_col = if norm > 0.72 && pal.dark {
                    let t = ((norm - 0.72) / 0.28).clamp(0.0, 1.0);
                    lerp_hsla_s(pal.accent, bright_tip, t)
                        .alpha(top_alpha_max * (0.45 + 0.55 * norm))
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
    use super::{
        BAND_N, PEAK_HOLD_SECS, SpectrumState, compute_aligned_bar_layout,
        compute_fixed_count_bar_layout,
    };

    #[test]
    fn aligned_bars_have_zero_subpixel_drift_across_dpi_scales() {
        for &scale in &[1.0_f32, 1.25, 1.5, 1.75, 2.0] {
            for &width in &[900.0_f32, 1100.0, 1440.0, 1920.0] {
                let bg_lay =
                    compute_aligned_bar_layout(0.0, width, scale, 7.0).expect("valid bg layout");
                let fg_lay = compute_fixed_count_bar_layout(10.0, width - 118.0, scale, BAND_N)
                    .expect("valid 160-bar fg layout");
                assert_eq!(fg_lay.count, BAND_N);

                for lay in [bg_lay, fg_lay] {
                    assert_eq!(lay.step_phys.fract(), 0.0, "step must be integer physical px");
                    assert_eq!(lay.bw_phys.fract(), 0.0, "width must be integer physical px");
                    assert_eq!(lay.gap_phys.fract(), 0.0, "gap must be integer physical px");
                    assert_eq!(lay.x0_phys.fract(), 0.0, "origin must be integer physical px");
                    assert_eq!(lay.bw_phys + lay.gap_phys, lay.step_phys);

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
    }

    #[test]
    fn peak_hold_freezes_then_accelerates_under_gravity() {
        let mut st = SpectrumState::new(-72.0);
        let mut hit = [-72.0_f32; BAND_N];
        hit[40] = -6.0;
        st.step(1.0 / 60.0, true, true, &hit, 0.5, false);
        let locked_peak = st.peak[40];
        assert!(locked_peak > -9.0, "instant attack should snap peak high");

        let silence = [-72.0_f32; BAND_N];
        let hold_frames = ((PEAK_HOLD_SECS * 60.0) as usize).saturating_sub(2);
        for _ in 0..hold_frames {
            st.step(1.0 / 60.0, false, true, &silence, 0.0, false);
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
            st.step(1.0 / 60.0, false, true, &silence, 0.0, false);
        }
        let p0 = st.peak[40];
        for _ in 0..4 {
            st.step(1.0 / 60.0, false, true, &silence, 0.0, false);
        }
        let p1 = st.peak[40];
        for _ in 0..4 {
            st.step(1.0 / 60.0, false, true, &silence, 0.0, false);
        }
        let p2 = st.peak[40];
        let drop1 = p0 - p1;
        let drop2 = p1 - p2;
        assert!(
            drop1 > 0.2 && drop2 > drop1 * 1.15,
            "peak drop must accelerate under gravity: drop1={drop1:.2}, drop2={drop2:.2}"
        );

        for _ in 0..180 {
            st.step(1.0 / 60.0, false, true, &silence, 0.0, false);
        }
        assert!(st.settled, "spectrum must settle cleanly to 0 FPS idle");
    }
}

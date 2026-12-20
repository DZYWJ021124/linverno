use gpui_kit::*;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use crate::theme::{Palette, WaveField};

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

pub fn render_spectrum_canvas(
    state: Arc<SpectrumState>,
    pal: Palette,
    bounds_slot: Rc<Cell<Option<Bounds<Pixels>>>>,
) -> impl IntoElement {
    let db_floor = state.db_floor;

    canvas(
        move |bounds, _window, _cx| {
            bounds_slot.set(Some(bounds));
            bounds
        },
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

            // 3. Peak envelope translucent fill
            let step = area_w / BAND_N as f32;
            let gap = (step * 0.22).max(0.75);
            let bw = (step - gap).max(1.0);
            let inset = (step - bw) * 0.5;

            let mut any_peak = false;
            for i in 0..BAND_N {
                if state.peak[i] > db_floor + 0.1 {
                    any_peak = true;
                    break;
                }
            }

            if any_peak {
                let mut env = PathBuilder::fill();
                env.move_to(point(px(x0), px(db_to_y(state.disp[0]))));
                for i in 1..BAND_N {
                    env.line_to(point(
                        px(x0 + step * (i as f32 + 0.5)),
                        px(db_to_y(state.disp[i])),
                    ));
                }
                env.line_to(point(px(x0 + area_w), px(db_to_y(state.disp[BAND_N - 1]))));
                env.line_to(point(px(x0 + area_w), px(db_to_y(state.peak[BAND_N - 1]))));
                for i in (0..BAND_N).rev() {
                    env.line_to(point(
                        px(x0 + step * (i as f32 + 0.5)),
                        px(db_to_y(state.peak[i])),
                    ));
                }
                env.line_to(point(px(x0), px(db_to_y(state.peak[0]))));
                env.close();
                if let Ok(path) = env.build() {
                    window.paint_path(path, pal.accent.alpha(if pal.dark { 0.13 } else { 0.12 }));
                }
            }

            // 4. 160 GPU-batched spectrum bars — unified cohesive glacial frost-cyan vertical gradient
            // (zero abrupt orange color cliffs between adjacent bars; taller bars gently brighten toward ice white/cyan)
            let top_bright = if pal.dark {
                Hsla::from(rgb(0x8ff5f9))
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
                let by = db_to_y(db);
                let bh = (base_y - by).max(2.0);
                let bx = x0 + step * i as f32 + inset;
                // Smooth height-proportional top luminance (0..1) so peaks naturally feel vivid without any abrupt jump
                let norm_h = ((db - db_floor) / (DB_CEIL - db_floor)).clamp(0.0, 1.0);
                let bar_top = if norm_h > 0.75 {
                    let t = ((norm_h - 0.75) / 0.25).clamp(0.0, 1.0);
                    let a = pal.accent.to_rgb();
                    let b = top_bright.to_rgb();
                    Hsla::from(Rgba {
                        r: a.r + (b.r - a.r) * t,
                        g: a.g + (b.g - a.g) * t,
                        b: a.b + (b.b - a.b) * t,
                        a: 1.0,
                    })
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

            // 5. Peak hold trace + cap dots
            if any_peak {
                let mut pl = PathBuilder::stroke(px(1.15));
                pl.move_to(point(px(x0), px(db_to_y(state.peak[0]))));
                for i in 1..BAND_N {
                    pl.line_to(point(
                        px(x0 + step * (i as f32 + 0.5)),
                        px(db_to_y(state.peak[i])),
                    ));
                }
                pl.line_to(point(px(x0 + area_w), px(db_to_y(state.peak[BAND_N - 1]))));
                if let Ok(path) = pl.build() {
                    window.paint_path(path, pal.text.alpha(if pal.dark { 0.45 } else { 0.35 }));
                }

                let dot_color = if pal.dark {
                    pal.text.alpha(0.85)
                } else {
                    pal.amber.alpha(0.85)
                };
                for i in 0..BAND_N {
                    let py = db_to_y(state.peak[i]);
                    if py < base_y - 2.0 {
                        let bx = x0 + step * i as f32 + inset;
                        window.paint_quad(fill(
                            Bounds::new(point(px(bx), px(py)), size(px(bw), px(1.5))),
                            dot_color,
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

#[inline]
fn bar_colors_for(pal: Palette, norm_h: f32) -> (Hsla, Hsla) {
    let top_bright = if pal.dark {
        Hsla::from(rgb(0x8ff5f9))
    } else {
        pal.accent
    };
    let bar_bot = pal.accent_dim.alpha(if pal.dark { 0.45 } else { 0.55 });
    let bar_top = if norm_h > 0.75 {
        let t = ((norm_h - 0.75) / 0.25).clamp(0.0, 1.0);
        lerp_hsla_s(pal.accent, top_bright, t)
    } else {
        pal.accent
    };
    (bar_top, bar_bot)
}

/// Renders the LIVE real-time 60/120+ FPS spectrum split cleanly across every active circular
/// theme wave in `field` (both inside AND outside all concentric waves keep animating live!).
pub fn paint_spectrum_with_waves(
    bounds: Bounds<Pixels>,
    state: &SpectrumState,
    field: &WaveField,
    window: &mut Window,
    cx: &mut App,
) {
    let w: f32 = bounds.size.width.into();
    let h: f32 = bounds.size.height.into();
    if w <= 24.0 || h <= 24.0 {
        return;
    }

    let db_floor = state.db_floor;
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

    let pal_dark = Palette::dark();
    let pal_light = Palette::light();
    let pal_of = |d: bool| if d { pal_dark } else { pal_light };

    // 0. Circularly-split panel background matching the Spectrum card interior 1:1
    field.paint_clipped_bg(bounds, window, |p| p.panel);

    let mut font = window.text_style().font();
    font.family = crate::fonts::FONT_MONO.into();
    let axis_font_size = px(10.0);
    let mut segs: Vec<(f32, f32, bool)> = Vec::with_capacity(8);

    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        // 1. Vertical logarithmic frequency grid + labels
        for &(f, label, major) in freq_grid() {
            let gx = (x0 + f_to_x(f) * area_w).floor();
            field.split_vertical(gx + 0.5, y0, y0 + area_h + 4.0, &mut segs);
            for &(sy0, sy1, is_dark) in &segs {
                let p = pal_of(is_dark);
                window.paint_quad(fill(
                    Bounds::new(point(px(gx), px(sy0)), size(px(1.0), px(sy1 - sy0))),
                    if major { p.grid_major } else { p.grid },
                ));
            }
            if let Some(lbl) = label {
                let tx_est = (gx - 10.0).clamp(x0 - 2.0, x0 + area_w - 16.0);
                let axis_color = field.palette_at(tx_est + 8.0, base_y + 13.0).muted;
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
            field.split_horizontal(gy + 0.5, x0, x0 + area_w + 4.0, &mut segs);
            for &(sx0, sx1, is_dark) in &segs {
                let p = pal_of(is_dark);
                window.paint_quad(fill(
                    Bounds::new(point(px(sx0), px(gy)), size(px(sx1 - sx0), px(1.0))),
                    if db == 0 { p.grid_major } else { p.grid },
                ));
            }
            let txt = if db == 0 {
                "-00dB".to_string()
            } else {
                format!("{db}dB")
            };
            let axis_color = field.palette_at(x0 + area_w + 24.0, gy).muted;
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
        field.split_horizontal(gy + 0.5, x0, x0 + area_w + 4.0, &mut segs);
        for &(sx0, sx1, is_dark) in &segs {
            let p = pal_of(is_dark);
            window.paint_quad(fill(
                Bounds::new(point(px(sx0), px(gy)), size(px(sx1 - sx0), px(1.0))),
                p.grid_major,
            ));
        }
        let floor_txt = format!("{}dB", db_floor as i32);
        let floor_col = field.palette_at(x0 + area_w + 24.0, gy).muted;
        let run = TextRun {
            len: floor_txt.len(),
            font: font.clone(),
            color: floor_col,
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

        let step = area_w / BAND_N as f32;
        let gap = (step * 0.22).max(0.75);
        let bw = (step - gap).max(1.0);
        let inset = (step - bw) * 0.5;

        let mut any_peak = false;
        for i in 0..BAND_N {
            if state.peak[i] > db_floor + 0.1 {
                any_peak = true;
                break;
            }
        }

        // 3. Live peak envelope translucent fill — column strips split accurately along every wave
        if any_peak {
            let col_dark = pal_dark.accent.alpha(0.13);
            let col_light = pal_light.accent.alpha(0.12);
            for i in 0..BAND_N {
                let py = db_to_y(state.peak[i]);
                let dy = db_to_y(state.disp[i]);
                if dy > py + 0.5 {
                    let sx = x0 + step * i as f32;
                    field.split_vertical(sx + step * 0.5, py, dy, &mut segs);
                    for &(sy0, sy1, is_dark) in &segs {
                        window.paint_quad(fill(
                            Bounds::new(point(px(sx), px(sy0)), size(px(step + 0.35), px(sy1 - sy0))),
                            if is_dark { col_dark } else { col_light },
                        ));
                    }
                }
            }
        }

        // 4. 160 LIVE spectrum bars — split cleanly per-wave with continuous vertical gradients
        let radius = if bw >= 3.0 {
            px((bw * 0.25).min(1.5))
        } else {
            px(0.0)
        };

        for i in 0..BAND_N {
            let db = state.disp[i];
            let by = db_to_y(db);
            let bh = (base_y - by).max(2.0);
            let bot_y = by + bh;
            let bx = x0 + step * i as f32 + inset;
            let norm_h = ((db - db_floor) / (DB_CEIL - db_floor)).clamp(0.0, 1.0);

            field.split_vertical(bx + bw * 0.5, by, bot_y, &mut segs);
            for &(sy0, sy1, is_dark) in &segs {
                let (bar_top, bar_bot) = bar_colors_for(pal_of(is_dark), norm_h);
                let f0 = ((sy0 - by) / bh).clamp(0.0, 1.0);
                let f1 = ((sy1 - by) / bh).clamp(0.0, 1.0);
                let c0 = lerp_hsla_s(bar_top, bar_bot, f0);
                let c1 = lerp_hsla_s(bar_top, bar_bot, f1);
                let is_top = (sy0 - by).abs() < 0.5;
                let r_top = if is_top { radius } else { px(0.0) };
                window.paint_quad(PaintQuad {
                    bounds: Bounds::new(point(px(bx), px(sy0)), size(px(bw), px(sy1 - sy0))),
                    corner_radii: Corners {
                        top_left: r_top,
                        top_right: r_top,
                        bottom_right: px(0.0),
                        bottom_left: px(0.0),
                    },
                    background: linear_gradient(
                        180.0,
                        linear_color_stop(c0, 0.0),
                        linear_color_stop(c1, 1.0),
                    ),
                    border_widths: Edges::default(),
                    border_color: transparent_black(),
                    border_style: BorderStyle::Solid,
                });
            }
        }

        // 5. LIVE peak hold trace (batched per-theme runs) + peak cap ticks
        if any_peak {
            let mut pts = [(0.0_f32, 0.0_f32); BAND_N + 2];
            pts[0] = (x0, db_to_y(state.peak[0]));
            for i in 0..BAND_N {
                pts[i + 1] = (x0 + step * (i as f32 + 0.5), db_to_y(state.peak[i]));
            }
            pts[BAND_N + 1] = (x0 + area_w, db_to_y(state.peak[BAND_N - 1]));

            let mut seg_start = 0_usize;
            while seg_start + 1 < pts.len() {
                let mx = (pts[seg_start].0 + pts[seg_start + 1].0) * 0.5;
                let my = (pts[seg_start].1 + pts[seg_start + 1].1) * 0.5;
                let run_dark = field.is_dark_at(mx, my);
                let mut pl = PathBuilder::stroke(px(1.15));
                pl.move_to(point(px(pts[seg_start].0), px(pts[seg_start].1)));
                let mut k = seg_start + 1;
                while k < pts.len() {
                    let smx = (pts[k - 1].0 + pts[k].0) * 0.5;
                    let smy = (pts[k - 1].1 + pts[k].1) * 0.5;
                    if field.is_dark_at(smx, smy) != run_dark {
                        break;
                    }
                    pl.line_to(point(px(pts[k].0), px(pts[k].1)));
                    k += 1;
                }
                if let Ok(path) = pl.build() {
                    let p = pal_of(run_dark);
                    window.paint_path(path, p.text.alpha(if run_dark { 0.45 } else { 0.35 }));
                }
                seg_start = (k - 1).max(seg_start + 1);
            }

            let dot_dark = pal_dark.text.alpha(0.85);
            let dot_light = pal_light.amber.alpha(0.85);
            for i in 0..BAND_N {
                let py = db_to_y(state.peak[i]);
                if py < base_y - 2.0 {
                    let bx = x0 + step * i as f32 + inset;
                    let is_dark = field.is_dark_at(bx + bw * 0.5, py);
                    window.paint_quad(fill(
                        Bounds::new(point(px(bx), px(py)), size(px(bw), px(1.5))),
                        if is_dark { dot_dark } else { dot_light },
                    ));
                }
            }
        }

        // 6. Idle watermark when no track is loaded
        if !state.has_content {
            let txt = "AWAITING SIGNAL  ·  DROP AUDIO FILES OR OPEN LIBRARY";
            let cx_mid = x0 + f_to_x(1000.0) * area_w;
            let cy_mid = y0 + area_h * 0.5;
            let wm_col = field.palette_at(cx_mid, cy_mid).muted.alpha(0.65);
            let run = TextRun {
                len: txt.len(),
                font: font.clone(),
                color: wm_col,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped = window
                .text_system()
                .shape_line(txt.into(), px(12.0), &[run], None);
            let tw: f32 = shaped.width.into();
            let cx_pos = cx_mid - tw * 0.5;
            let cy_pos = cy_mid - 7.0;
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
            let hp = field.palette_at(bx + 22.0, by + 10.0);
            window.paint_quad(PaintQuad {
                bounds: Bounds::new(point(px(bx), px(by)), size(px(44.0), px(20.0))),
                corner_radii: Corners::all(px(3.0)),
                background: hp.amber_soft.into(),
                border_widths: Edges::all(px(1.0)),
                border_color: hp.amber,
                border_style: BorderStyle::Solid,
            });
            let run = TextRun {
                len: 4,
                font,
                color: hp.amber,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped = window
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
    });
}

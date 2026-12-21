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

/// Two-tier studio warning / overload LED state:
/// - `Off`: normal headroom
/// - `Warn` (Amber): spectrum band or RMS level reached `>= -10 dB`
/// - `Clip` (Red): per-channel 0 dBFS peak (`>= 0.985`) or post-gain output overload (`> 0.999`)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClipLevel {
    Off,
    Warn,
    Clip,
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
    pub clip_level: ClipLevel,
    pub clip_hold: f32,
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
            clip_level: ClipLevel::Off,
            clip_hold: 0.0,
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
        let rms_db = 20.0 * (self.rms + 1e-9).log10();

        if playing && clipped {
            // Crisp 120 ms pulse so single-sample 0 dBFS overs register clearly without lingering
            self.clip_hold = 0.12;
        } else if !playing {
            self.clip_hold = 0.0;
        } else if self.clip_hold > 0.0 {
            self.clip_hold = (self.clip_hold - dt).max(0.0);
        }
        self.clipped = playing && self.clip_hold > 0.0;

        if self.frozen && playing {
            let warn_now = rms_db >= -10.0 || target_bands.iter().any(|&b| b >= -10.0);
            self.clip_level = if self.clipped {
                ClipLevel::Clip
            } else if warn_now {
                ClipLevel::Warn
            } else {
                ClipLevel::Off
            };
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
        let km = if rms_db > self.meter_db { k_ma } else { k_mr };
        self.meter_db += (rms_db - self.meter_db) * km;
        if !has_signal && self.meter_db < -60.0 {
            self.meter_db = floor;
        }
        self.level = ((self.meter_db + 54.0) / 54.0).clamp(0.0, 1.0);

        let mut all_at_floor = !has_signal && self.level <= 0.001;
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
        self.clip_level = if self.clipped {
            ClipLevel::Clip
        } else if warn_now {
            ClipLevel::Warn
        } else {
            ClipLevel::Off
        };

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

/// Renders the Analyzer card with 160 GPU subpixel-anti-aliased spectrum bars (`paint_path` Slug
/// analytical coverage — smooth continuous resize + uniform spacing with zero 4-bar Moiré) paired
/// with 160 matching discrete peak-hold caps that freeze on beats and accelerate under gravity.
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
            let mut max_disp_db = db_floor;
            for i in 0..BAND_N {
                if state.peak[i] > db_floor + 0.1 {
                    any_peak = true;
                }
                if state.disp[i] > max_disp_db {
                    max_disp_db = state.disp[i];
                }
            }

            if let Some(grid) = compute_smooth_bar_grid(x0, area_w, BAND_N, 0.24) {
                let base_y_snap = (base_y * scale).round() / scale;
                let cap_h = 2.0_f32;

                // 3. Subtle translucent peak envelope fill between live bar tops and frozen peaks
                if any_peak {
                    let mut env = PathBuilder::fill();
                    let cx_i = |i: usize| -> f32 { grid.x0 + i as f32 * grid.step + grid.bw * 0.5 };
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

                // 4. All 160 spectrum bars batched into ONE GPU Slug subpixel-AA path!
                //    Exact floating-point width & spacing -> smooth resize + zero 4-bar Moiré.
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
                    let top_bright = if pal.dark {
                        Hsla::from(rgb(0xa8fbff))
                    } else {
                        pal.accent
                    };
                    let bar_top = if max_norm > 0.65 && pal.dark {
                        let t = ((max_norm - 0.65) / 0.35).clamp(0.0, 1.0);
                        lerp_hsla_s(pal.accent, top_bright, t)
                    } else {
                        pal.accent
                    };
                    let bar_bot = pal.accent_dim.alpha(if pal.dark { 0.45 } else { 0.55 });
                    let bar_grad = linear_gradient(
                        180.0,
                        linear_color_stop(bar_top, 0.0),
                        linear_color_stop(bar_bot, 1.0),
                    );
                    window.paint_path(path, bar_grad);
                }

                // 5. All 160 discrete peak-hold caps batched by state with matching exact subpixel X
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
                        let is_hot = pal.dark && norm > 0.80;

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

                    let cool_base = if pal.dark {
                        Hsla::from(rgb(0xe8fcff))
                    } else {
                        pal.amber
                    };
                    if n_fc > 0 {
                        if let Ok(path) = fall_cool.build() {
                            window.paint_path(
                                path,
                                cool_base.alpha(if pal.dark { 0.66 } else { 0.64 }),
                            );
                        }
                    }
                    if n_hc > 0 {
                        if let Ok(path) = hold_cool.build() {
                            window.paint_path(
                                path,
                                cool_base.alpha(if pal.dark { 0.94 } else { 0.90 }),
                            );
                        }
                    }
                    if n_fh > 0 {
                        if let Ok(path) = fall_hot.build() {
                            window.paint_path(path, pal.amber.alpha(0.74));
                        }
                    }
                    if n_hh > 0 {
                        if let Ok(path) = hold_hot.build() {
                            window.paint_path(path, pal.amber.alpha(0.96));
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

/// Full-window ambient 160-bar spectrum (live energy only, no peak-hold caps) rendered on the base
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
            //    glass rather than sharp stripes (1 low-vertex GPU polygon, zero blur pass overhead).
            let mut smooth_h = [0.0_f32; BAND_N];
            for i in 0..BAND_N {
                let mut sum = 0.0_f32;
                let mut wsum = 0.0_f32;
                let lo = i.saturating_sub(4);
                let hi = (i + 4).min(BAND_N - 1);
                for j in lo..=hi {
                    let dist = (j as f32 - i as f32).abs();
                    let wt = (5.0 - dist).max(0.0);
                    sum += heights[j] * wt;
                    wsum += wt;
                }
                smooth_h[i] = if wsum > 0.0 { sum / wsum } else { 0.0 };
            }
            let mut halo = PathBuilder::fill();
            halo.move_to(point(px(ox), px(base_y)));
            halo.line_to(point(px(ox), px((base_y - smooth_h[0] * 1.12).max(oy))));
            for i in (0..BAND_N).step_by(2) {
                let cx_i = grid.x0 + i as f32 * grid.step + grid.bw * 0.5;
                let hy = (base_y - smooth_h[i] * 1.12).max(oy);
                halo.line_to(point(px(cx_i), px(hy)));
            }
            let last_hy = (base_y - smooth_h[BAND_N - 1] * 1.12).max(oy);
            halo.line_to(point(px(ox + w), px(last_hy)));
            halo.line_to(point(px(ox + w), px(base_y)));
            halo.close();
            if let Ok(halo_path) = halo.build() {
                let halo_top_a = if pal.dark { 0.14 } else { 0.11 } * (0.40 + 0.60 * max_norm);
                let halo_grad = linear_gradient(
                    180.0,
                    linear_color_stop(pal.accent.alpha(halo_top_a), 0.0),
                    linear_color_stop(pal.accent_dim.alpha(0.01), 1.0),
                );
                window.paint_path(halo_path, halo_grad);
            }

            // 2. Softened 160-bar background layer batched into ONE Slug subpixel-AA GPU path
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
                let top_alpha_max = if pal.dark { 0.25 } else { 0.20 };
                let bot_alpha = if pal.dark { 0.03 } else { 0.025 };
                let bright_tip = if pal.dark {
                    Hsla::from(rgb(0x88f4fa))
                } else {
                    pal.accent
                };
                let top_col = if max_norm > 0.70 && pal.dark {
                    let t = ((max_norm - 0.70) / 0.30).clamp(0.0, 1.0);
                    lerp_hsla_s(pal.accent, bright_tip, t)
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
    use super::{BAND_N, ClipLevel, PEAK_HOLD_SECS, SpectrumState, compute_smooth_bar_grid};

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

    #[test]
    fn clip_indicator_tiers_off_amber_and_red_priority() {
        let mut st = SpectrumState::new(-72.0);
        let quiet = [-24.0_f32; BAND_N];
        st.step(1.0 / 60.0, true, true, &quiet, 0.06, false);
        assert_eq!(st.clip_level, ClipLevel::Off);

        // Single spectrum band >= -10 dB triggers Amber Warn immediately
        let mut hot_band = [-30.0_f32; BAND_N];
        hot_band[25] = -8.5;
        st.step(1.0 / 60.0, true, true, &hot_band, 0.08, false);
        assert_eq!(st.clip_level, ClipLevel::Warn);

        // Drops below -10 dB -> Amber turns OFF immediately (zero sluggish tail)
        st.step(1.0 / 60.0, true, true, &quiet, 0.06, false);
        assert_eq!(st.clip_level, ClipLevel::Off);

        // 0 dBFS clip triggers Red Clip and overrides Amber Warn
        st.step(1.0 / 60.0, true, true, &hot_band, 0.08, true);
        assert_eq!(st.clip_level, ClipLevel::Clip);

        // High RMS >= -10 dB (rms = 0.35 => -9.1 dB) shows Amber once brief red pulse expires
        for _ in 0..10 {
            st.step(1.0 / 60.0, true, true, &quiet, 0.35, false);
        }
        assert_eq!(st.clip_level, ClipLevel::Warn);

        // Dropping RMS below -10 dB immediately extinguishes Amber
        st.step(1.0 / 60.0, true, true, &quiet, 0.06, false);
        assert_eq!(st.clip_level, ClipLevel::Off);

        // Pausing immediately clears warning/clip LEDs
        st.step(1.0 / 60.0, true, true, &hot_band, 0.35, true);
        st.step(1.0 / 60.0, false, true, &quiet, 0.0, false);
        assert_eq!(st.clip_level, ClipLevel::Off);
    }
}

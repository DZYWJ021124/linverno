use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::*;

use crate::fonts::FONT_MONO;
use crate::spectrum::{
    BAND_HIRES_N, BAND_N, DB_CEIL, SpectrumState, SpectrumStyle, band_curve_smoothness,
    format_probe_freq, freq_grid, trace_exact_curve_y,
};
use crate::theme::{Palette, lerp_color};
use crate::ui::{lerp_f32, mix_col, pal_darkness};

/// Rolling 2D Spectrogram history width: 384 columns @ 32 ms/col = ~12.3 s of continuous history.
pub const SONO_COLS: usize = 384;
pub const SONO_STEP_SECS: f32 = 0.032;

/// Ring-buffered raw dB spectrogram history shared with the live vertical spectrum (`SPEC` view).
/// Stores full floating-point dB values so changing `Spectrum Range` (`-60 / -72 / -96 dB`) or
/// sweeping `Light ↔ Dark` re-renders the entire 12.3 s history instantaneously with zero loss.
pub struct SpectrogramState {
    /// Column-major ring: column `c` occupies `cols_db[c * BAND_HIRES_N .. (c + 1) * BAND_HIRES_N]`.
    cols_db: Vec<f32>,
    /// Index of the most recently written column (`0..SONO_COLS`).
    head: usize,
    /// Number of populated columns (`0..=SONO_COLS`).
    filled: usize,
    accum_dt: f32,
    pub version: u64,
}

impl SpectrogramState {
    pub fn new() -> Self {
        Self {
            cols_db: vec![-120.0; SONO_COLS * BAND_HIRES_N],
            head: 0,
            filled: 0,
            accum_dt: 0.0,
            version: 0,
        }
    }

    pub fn clear(&mut self) {
        self.cols_db.fill(-120.0);
        self.head = 0;
        self.filled = 0;
        self.accum_dt = 0.0;
        self.version = self.version.wrapping_add(1);
    }

    /// Advances the scrolling spectrogram from the live `SpectrumState` at ~31.25 Hz while playing.
    /// Always runs cheaply (~21 KB/s memory writes, 0 allocations) so switching from `SPLIT` or
    /// `LUFS` into `SPEC` shows an already-populated 12 s history flowing out of the seam.
    pub fn step(&mut self, dt: f32, playing: bool, spectrum: &SpectrumState) {
        if !playing {
            self.accum_dt = 0.0;
            return;
        }
        self.accum_dt += dt.clamp(0.001, 0.1);
        if self.accum_dt < SONO_STEP_SECS {
            return;
        }
        // Cap catch-up to 2 columns if the window momentarily hitched
        let steps = ((self.accum_dt / SONO_STEP_SECS).floor() as usize).min(2);
        self.accum_dt -= (steps as f32) * SONO_STEP_SECS;
        if self.accum_dt >= SONO_STEP_SECS {
            self.accum_dt = 0.0;
        }

        for _ in 0..steps {
            self.head = (self.head + 1) % SONO_COLS;
            let base = self.head * BAND_HIRES_N;
            self.cols_db[base..base + BAND_N].copy_from_slice(&spectrum.disp);
            self.cols_db[base + BAND_N..base + BAND_HIRES_N].copy_from_slice(&spectrum.hi_disp);
            if self.filled < SONO_COLS {
                self.filled += 1;
            }
            self.version = self.version.wrapping_add(1);
        }
    }

    /// Returns the stored dB value at `(age_col, band_idx)` where `age_col = 0` is `NOW` (leftmost
    /// pixel glued to the emitting seam) and `age_col = SONO_COLS - 1` is oldest (`PAST`).
    #[inline]
    pub fn sample_db(&self, age_col: usize, band_idx: usize) -> f32 {
        if age_col >= self.filled || band_idx >= BAND_HIRES_N {
            return -120.0;
        }
        let col = (self.head + SONO_COLS - age_col) % SONO_COLS;
        self.cols_db[col * BAND_HIRES_N + band_idx]
    }
}

/// GPU sprite-atlas texture cache for the 2D Spectrogram; calls `window.drop_image` on every
/// texture replacement so VRAM stays strictly constant (~260 KB) across multi-hour playback.
#[derive(Default)]
pub struct SpectrogramTexCache {
    cached_ver: u64,
    cached_dark_q: u8,
    cached_floor: f32,
    cached_hires: bool,
    image: Option<Arc<RenderImage>>,
}

impl SpectrogramTexCache {
    /// Drops any resident spectrogram texture cleanly from the GPU sprite atlas (e.g. when leaving `SPEC`).
    pub fn evict(&mut self, window: &mut Window) {
        if let Some(old) = self.image.take() {
            let _ = window.drop_image(old);
        }
    }
}

/// Evaluates L'inverno's glacial colormap at intensity `u ∈ [0, 1]` and theme darkness `d ∈ [0, 1]`,
/// returning `(B, G, R, A)` directly in GPUI BGRA texture order.
#[inline]
fn glacial_colormap_bgra(u: f32, d: f32) -> [u8; 4] {
    const LIGHT_STOPS: [(f32, [f32; 3]); 6] = [
        (0.00, [243.0, 247.0, 251.0]), // Frosted glacier paper
        (0.24, [212.0, 230.0, 242.0]), // Mist blue
        (0.48, [104.0, 173.0, 194.0]), // Ice teal
        (0.72, [12.0, 107.0, 126.0]),  // Deep glacial accent
        (0.88, [18.0, 62.0, 92.0]),    // Deep fjord indigo
        (1.00, [196.0, 101.0, 6.0]),   // Concert amber crest
    ];
    const DARK_STOPS: [(f32, [f32; 3]); 6] = [
        (0.00, [13.0, 24.0, 38.0]),    // Midnight winter base
        (0.22, [20.0, 44.0, 74.0]),    // Deep navy
        (0.48, [26.0, 104.0, 132.0]),  // Frozen cyan shadow
        (0.72, [92.0, 225.0, 230.0]),  // Frost cyan accent
        (0.88, [215.0, 249.0, 255.0]), // Ice crystal white
        (1.00, [245.0, 166.0, 35.0]),  // Concert amber peak
    ];

    let sample_ramp = |stops: &[(f32, [f32; 3]); 6], t: f32| -> [f32; 3] {
        let t = t.clamp(0.0, 1.0);
        let mut k = 0;
        while k < stops.len() - 2 && t > stops[k + 1].0 {
            k += 1;
        }
        let (u0, c0) = stops[k];
        let (u1, c1) = stops[k + 1];
        let f = ((t - u0) / (u1 - u0 + 1e-6)).clamp(0.0, 1.0);
        [
            c0[0] + (c1[0] - c0[0]) * f,
            c0[1] + (c1[1] - c0[1]) * f,
            c0[2] + (c1[2] - c0[2]) * f,
        ]
    };

    let cl = sample_ramp(&LIGHT_STOPS, u);
    let cd = sample_ramp(&DARK_STOPS, u);
    let r = (cl[0] + (cd[0] - cl[0]) * d).round().clamp(0.0, 255.0) as u8;
    let g = (cl[1] + (cd[1] - cl[1]) * d).round().clamp(0.0, 255.0) as u8;
    let b = (cl[2] + (cd[2] - cl[2]) * d).round().clamp(0.0, 255.0) as u8;
    [b, g, r, 255]
}

fn build_spectrogram_image(
    sono: &SpectrogramState,
    rows: usize,
    db_floor: f32,
    d: f32,
) -> Arc<RenderImage> {
    let mut lut = [[0_u8; 4]; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        *slot = glacial_colormap_bgra(i as f32 / 255.0, d);
    }

    let inv_span = 1.0 / (DB_CEIL - db_floor).max(1.0);
    let mut raw = vec![0_u8; SONO_COLS * rows * 4];
    let bg_px = lut[0];

    for x in 0..SONO_COLS {
        if x >= sono.filled {
            for r in 0..rows {
                let off = (r * SONO_COLS + x) * 4;
                raw[off..off + 4].copy_from_slice(&bg_px);
            }
            continue;
        }
        let col = (sono.head + SONO_COLS - x) % SONO_COLS;
        let col_base = col * BAND_HIRES_N;
        for r in 0..rows {
            // Row 0 = highest frequency band (`rows - 1`), bottom row = 20 Hz (`band 0`)
            let band_idx = rows - 1 - r;
            let db = sono.cols_db[col_base + band_idx];
            let norm = ((db - db_floor) * inv_span).clamp(0.0, 1.0);
            // Gentle perceptual gamma lift so subtle harmonic overtones read cleanly
            let idx = (norm.powf(0.92) * 255.0).round().clamp(0.0, 255.0) as usize;
            let off = (r * SONO_COLS + x) * 4;
            raw[off..off + 4].copy_from_slice(&lut[idx]);
        }
    }

    let rgba = image::RgbaImage::from_raw(SONO_COLS as u32, rows as u32, raw)
        .expect("spectrogram BGRA dimensions match buffer size");
    Arc::new(RenderImage::new(vec![image::Frame::new(rgba)]))
}

#[inline]
fn push_rect(pb: &mut PathBuilder, x: f32, y: f32, w: f32, h: f32) {
    pb.move_to(point(px(x), px(y)));
    pb.line_to(point(px(x + w), px(y)));
    pb.line_to(point(px(x + w), px(y + h)));
    pb.line_to(point(px(x), px(y + h)));
    pb.close();
}

/// Renders the fused `SPEC` Analyzer view:
/// - **Left pane (~23% width)**: Seam-anchored Vertical Real-Time Spectrum whose `-72/-60/-96 dB`
///   baseline sits flush against the emitting seam and whose `0 dB` scale grows **leftward**
///   (supporting both `Bars` and `Smooth Curve` global spectrum styles + peak hold).
/// - **Right pane (~77% width)**: 2D Scrolling Spectrogram emerging directly out of the shared
///   seam (`NOW → PAST`) on a 1:1 pixel-aligned logarithmic frequency Y-axis (`20 Hz–24 kHz`,
///   auto-extending to `48 kHz` for `>48 kHz` Hi-Res playback).
pub fn render_fused_spec_canvas(
    spectrum: Arc<SpectrumState>,
    sono: Rc<RefCell<SpectrogramState>>,
    tex_cache: Rc<RefCell<SpectrogramTexCache>>,
    hover_pos: Option<Point<Pixels>>,
    pal: Palette,
) -> impl IntoElement {
    canvas(
        move |bounds, _window, _cx| bounds,
        move |bounds, _, window, cx| {
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            if w <= 64.0 || h <= 48.0 {
                return;
            }

            let d = pal_darkness(pal);
            let scale = window.scale_factor();
            let db_floor = spectrum.db_floor;
            let hi_res = spectrum.hi_res_active;
            let n_bands = spectrum.active_band_count(); // 155 standard, 170 Hi-Res (>48 kHz)

            let ox: f32 = bounds.origin.x.into();
            let oy: f32 = bounds.origin.y.into();
            let pad_top = 12.0_f32;
            let pad_bottom = 24.0_f32;
            let pad_left = 10.0_f32;
            let pad_right = 46.0_f32;

            let total_w = (w - pad_left - pad_right).max(40.0);
            let area_h = (h - pad_top - pad_bottom).max(32.0);
            let x0 = ox + pad_left;
            let y0 = oy + pad_top;
            let base_y = y0 + area_h;

            let spec_w = (total_w * 0.23).clamp(92.0, 178.0).min(total_w * 0.40);
            let seam_x = (x0 + spec_w).round();
            let sono_w = (x0 + total_w - seam_x).max(20.0);
            let reach = (seam_x - x0 - 3.0).max(8.0);

            let band_to_y = |band_idx: usize| -> f32 {
                // Exact 1:1 row center alignment with spectrogram texture (`n_bands` rows)
                let row = (n_bands - 1 - band_idx.min(n_bands - 1)) as f32 + 0.5;
                y0 + (row / n_bands as f32) * area_h
            };
            let db_to_left_x = |db: f32| -> f32 {
                let norm = ((db - db_floor) / (DB_CEIL - db_floor)).clamp(0.0, 1.0);
                seam_x - norm * reach
            };

            let mut font = window.text_style().font();
            font.family = FONT_MONO.into();
            let axis_font_size = px(10.0);
            let line_w_phys = scale.round().max(1.0);
            let line_w = line_w_phys / scale;

            // 1. Left Vertical SPEC subtle recessed backdrop & vertical dB guide lines (`0dB ← -72dB`)
            let spec_bg = mix_col(pal.panel, pal.bg, lerp_f32(0.28, 0.24, d));
            window.paint_quad(fill(
                Bounds::new(point(px(x0), px(y0)), size(px(seam_x - x0), px(area_h))),
                spec_bg,
            ));

            let mid_db = (db_floor * 0.5).round() as i32;
            let floor_db = db_floor.round() as i32;
            for (u, lbl, align) in [
                (0.0_f32, "0dB".to_string(), 0_u8),
                (0.5_f32, format!("{mid_db}"), 1_u8),
                (1.0_f32, format!("{floor_db}"), 2_u8),
            ] {
                let gx = ((x0 + u * (seam_x - x0)) * scale).round() / scale;
                window.paint_quad(fill(
                    Bounds::new(point(px(gx), px(y0)), size(px(line_w), px(area_h))),
                    pal.grid,
                ));
                let run = TextRun {
                    len: lbl.len(),
                    font: font.clone(),
                    color: pal.muted,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let shaped = window
                    .text_system()
                    .shape_line(lbl.into(), axis_font_size, &[run], None);
                let tw: f32 = shaped.width.into();
                let tx = match align {
                    0 => x0,
                    1 => x0 + (seam_x - x0) * 0.5 - tw * 0.5,
                    _ => (seam_x - tw - 3.0).max(x0),
                };
                let _ = shaped.paint(
                    point(px(tx), px(base_y + 6.0)),
                    px(12.0),
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }

            // 2. Right 2D Scrolling Spectrogram GPU texture (cached & atlas-safe)
            let dark_q = (d * 100.0).round().clamp(0.0, 100.0) as u8;
            let sono_img = {
                let s_ref = sono.borrow();
                let mut cache = tex_cache.borrow_mut();
                let stale = cache.image.is_none()
                    || cache.cached_ver != s_ref.version
                    || cache.cached_dark_q != dark_q
                    || (cache.cached_floor - db_floor).abs() > 0.5
                    || cache.cached_hires != hi_res;
                if stale {
                    if let Some(old) = cache.image.take() {
                        let _ = window.drop_image(old);
                    }
                    let img = build_spectrogram_image(&s_ref, n_bands, db_floor, d);
                    cache.cached_ver = s_ref.version;
                    cache.cached_dark_q = dark_q;
                    cache.cached_floor = db_floor;
                    cache.cached_hires = hi_res;
                    cache.image = Some(img.clone());
                    img
                } else {
                    cache.image.as_ref().unwrap().clone()
                }
            };
            let sono_bounds = Bounds::new(point(px(seam_x), px(y0)), size(px(sono_w), px(area_h)));
            let _ = window.paint_image(
                sono_bounds,
                sono_bounds,
                Corners::default(),
                sono_img,
                0,
                false,
            );

            // 3. Left Seam-Anchored Vertical Spectrum (1:1 frequency row-aligned, growing LEFTWARD)
            let mut any_peak = false;
            let mut max_disp_db = db_floor;
            for i in 0..n_bands {
                if spectrum.band_peak(i) > db_floor + 0.1 {
                    any_peak = true;
                }
                if spectrum.band_disp(i) > max_disp_db {
                    max_disp_db = spectrum.band_disp(i);
                }
            }
            let max_norm = ((max_disp_db - db_floor) / (DB_CEIL - db_floor)).clamp(0.0, 1.0);
            let top_bright = lerp_color(pal.accent, rgb(0xa8fbff).into(), d);
            let live_col = if max_norm > 0.65 {
                let t = ((max_norm - 0.65) / 0.35).clamp(0.0, 1.0) * d;
                lerp_color(pal.accent, top_bright, t)
            } else {
                pal.accent
            };

            if spectrum.style == SpectrumStyle::Curve {
                // Exact 3-band monotone cubic Hermite vertical curve anchored FLUSH along `seam_x`,
                // hitting 100% of every band's exact dB point with zero peak-shaving & zero overshoot.
                let mut live_pts = Vec::with_capacity(n_bands);
                let mut peak_pts = Vec::with_capacity(n_bands);
                let mut band_smooth = Vec::with_capacity(n_bands);
                for r in 0..n_bands {
                    let b = n_bands - 1 - r;
                    let cy = band_to_y(b);
                    live_pts.push((db_to_left_x(spectrum.band_disp(b)), cy));
                    peak_pts.push((db_to_left_x(spectrum.band_peak(b)), cy));
                    band_smooth.push(band_curve_smoothness(b));
                }

                // Peak envelope subtle wash & thin contour to the left
                if any_peak {
                    let mut pk_fill = PathBuilder::fill();
                    pk_fill.move_to(point(px(seam_x), px(y0)));
                    trace_exact_curve_y(&mut pk_fill, &peak_pts, Some(&band_smooth), 0.62, false);
                    pk_fill.line_to(point(px(seam_x), px(base_y)));
                    pk_fill.close();
                    if let Ok(path) = pk_fill.build() {
                        window.paint_path(path, pal.accent.alpha(lerp_f32(0.055, 0.075, d)));
                    }

                    let mut pk_stroke = PathBuilder::stroke(px(0.8));
                    trace_exact_curve_y(&mut pk_stroke, &peak_pts, Some(&band_smooth), 0.22, true);
                    if let Ok(path) = pk_stroke.build() {
                        let pk_col = lerp_color(pal.amber, rgb(0xe8fcff).into(), d)
                            .alpha(lerp_f32(0.56, 0.50, d));
                        window.paint_path(path, pk_col);
                    }
                }

                // Solid-bonded glacier gradient fill from seam (right) to leftward crest (left)
                let mut fill_pb = PathBuilder::fill();
                fill_pb.move_to(point(px(seam_x), px(y0)));
                trace_exact_curve_y(&mut fill_pb, &live_pts, Some(&band_smooth), 0.22, false);
                fill_pb.line_to(point(px(seam_x), px(base_y)));
                fill_pb.close();
                if let Ok(path) = fill_pb.build() {
                    let grad = linear_gradient(
                        90.0,
                        linear_color_stop(live_col.alpha(lerp_f32(0.38, 0.38, d)), 0.0),
                        linear_color_stop(pal.accent_dim.alpha(lerp_f32(0.16, 0.14, d)), 1.0),
                    );
                    window.paint_path(path, grad);
                }

                // Razor-fine 1.0 px live vertical curve edge so high-frequency spikes stay sharp
                let mut crest_pb = PathBuilder::stroke(px(1.0));
                trace_exact_curve_y(&mut crest_pb, &live_pts, Some(&band_smooth), 0.22, true);
                if let Ok(path) = crest_pb.build() {
                    window.paint_path(path, live_col);
                }
            } else {
                // Horizontal bars anchored FLUSH on `seam_x`, growing LEFTWARD toward `0 dB`
                // Group into crisp visual bar slots so vertical bars never become thin Moiré lines
                let n_bars = ((area_h / 3.6).floor() as usize).clamp(48, n_bands);
                let slot_h = area_h / n_bars as f32;
                let bar_h = (slot_h * 0.74).max(1.2);
                let mut bars_pb = PathBuilder::fill();
                let mut hold_cool = PathBuilder::fill();
                let mut hold_hot = PathBuilder::fill();
                let mut n_cool = 0_usize;
                let mut n_hot = 0_usize;

                for slot in 0..n_bars {
                    // slot 0 = top (high freq), slot n_bars-1 = bottom (20 Hz)
                    let r0 = (slot * n_bands) / n_bars;
                    let r1 = (((slot + 1) * n_bands) / n_bars).max(r0 + 1).min(n_bands);
                    let mut max_d = db_floor;
                    let mut max_p = db_floor;
                    for r in r0..r1 {
                        let b = n_bands - 1 - r;
                        let dv = spectrum.band_disp(b);
                        let pv = spectrum.band_peak(b);
                        if dv > max_d {
                            max_d = dv;
                        }
                        if pv > max_p {
                            max_p = pv;
                        }
                    }
                    let norm = ((max_d - db_floor) / (DB_CEIL - db_floor)).clamp(0.0, 1.0);
                    let bw = (norm * reach).max(1.5);
                    let by = y0 + slot as f32 * slot_h + (slot_h - bar_h) * 0.5;
                    push_rect(&mut bars_pb, seam_x - bw, by, bw, bar_h);

                    if max_p > db_floor + 0.3 {
                        let pnorm = ((max_p - db_floor) / (DB_CEIL - db_floor)).clamp(0.0, 1.0);
                        let px_pos = (seam_x - pnorm * reach - 2.0).max(x0 + 1.0);
                        if pnorm > 0.80 {
                            push_rect(&mut hold_hot, px_pos, by, 2.0, bar_h);
                            n_hot += 1;
                        } else {
                            push_rect(&mut hold_cool, px_pos, by, 2.0, bar_h);
                            n_cool += 1;
                        }
                    }
                }

                if let Ok(path) = bars_pb.build() {
                    let grad = linear_gradient(
                        90.0,
                        linear_color_stop(live_col, 0.0),
                        linear_color_stop(pal.accent_dim.alpha(lerp_f32(0.62, 0.52, d)), 1.0),
                    );
                    window.paint_path(path, grad);
                }
                if n_cool > 0 {
                    if let Ok(path) = hold_cool.build() {
                        let col = lerp_color(pal.amber, rgb(0xe8fcff).into(), d)
                            .alpha(lerp_f32(0.84, 0.88, d));
                        window.paint_path(path, col);
                    }
                }
                if n_hot > 0 {
                    if let Ok(path) = hold_hot.build() {
                        window.paint_path(path, pal.amber.alpha(lerp_f32(0.90, 0.94, d)));
                    }
                }
            }

            // 4. Shared continuous horizontal logarithmic frequency grid across BOTH panes
            let sono_grid_col = mix_col(
                pal.text.alpha(0.11),
                rgb(0xe8f0f8).into(),
                d,
            )
            .alpha(lerp_f32(0.11, 0.12, d));

            let mut last_lbl_y = f32::NEG_INFINITY;
            let paint_freq_mark = |window: &mut Window,
                                   cx: &mut App,
                                   band_idx: usize,
                                   lbl: Option<&str>,
                                   major: bool,
                                   is_audible_edge: bool,
                                   last_lbl_y: &mut f32| {
                let cy = band_to_y(band_idx);
                let gy = (cy * scale).round() / scale;

                // Hairline across Left SPEC
                if is_audible_edge {
                    let mut dash = PathBuilder::stroke(px(1.0)).dash_array(&[px(4.0), px(4.0)]);
                    dash.move_to(point(px(x0), px(gy)));
                    dash.line_to(point(px(x0 + total_w), px(gy)));
                    if let Ok(p) = dash.build() {
                        window.paint_path(p, pal.accent.alpha(lerp_f32(0.55, 0.62, d)));
                    }
                } else {
                    window.paint_quad(fill(
                        Bounds::new(point(px(x0), px(gy)), size(px(seam_x - x0), px(line_w))),
                        if major { pal.grid_major } else { pal.grid },
                    ));
                    // Only draw labeled / major ticks over the spectrogram so the heatmap stays crisp
                    if lbl.is_some() || major {
                        window.paint_quad(fill(
                            Bounds::new(point(px(seam_x), px(gy)), size(px(sono_w), px(line_w))),
                            if major {
                                sono_grid_col.alpha(lerp_f32(0.18, 0.19, d))
                            } else {
                                sono_grid_col
                            },
                        ));
                    }
                }

                if let Some(txt) = lbl {
                    // Guard against cramped overlap on very short windows
                    if (gy - *last_lbl_y).abs() >= 13.0 {
                        *last_lbl_y = gy;
                        let col = if is_audible_edge { pal.accent } else { pal.muted };
                        let run = TextRun {
                            len: txt.len(),
                            font: font.clone(),
                            color: col,
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        let shaped = window
                            .text_system()
                            .shape_line(txt.to_string().into(), axis_font_size, &[run], None);
                        let _ = shaped.paint(
                            point(px(x0 + total_w + 7.0), px(gy - 6.0)),
                            px(12.0),
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    }
                }
            };

            // Paint from top (high freq) downward so high-freq ticks (40K / 20K) always get priority
            if hi_res {
                // Exact ISO 40K band index: 10^((65+165)/50) = 39.81 kHz
                paint_freq_mark(window, cx, 165, Some("40K"), true, false, &mut last_lbl_y);
            }
            for mark in freq_grid().iter().rev() {
                let is_20k_hi = hi_res && mark.band_idx == 150;
                paint_freq_mark(
                    window,
                    cx,
                    mark.band_idx,
                    mark.label,
                    mark.major,
                    is_20k_hi,
                    &mut last_lbl_y,
                );
            }

            // 5. Crisp emitting seam + clean outer border
            window.paint_quad(fill(
                Bounds::new(point(px(seam_x - 0.5), px(y0)), size(px(1.5), px(area_h))),
                pal.accent.alpha(lerp_f32(0.50, 0.58, d)),
            ));
            window.paint_quad(PaintQuad {
                bounds: Bounds::new(point(px(x0), px(y0)), size(px(total_w), px(area_h))),
                corner_radii: Corners::default(),
                background: transparent_black().into(),
                border_widths: Edges::all(px(1.0)),
                border_color: pal.line.alpha(lerp_f32(0.85, 0.78, d)),
                border_style: BorderStyle::Solid,
            });

            // 6. Bottom time-flow labels under Spectrogram (`NOW →` ... `PAST (-12s)`)
            let paint_small = |window: &mut Window, cx: &mut App, s: &str, tx: f32, col: Hsla| {
                let run = TextRun {
                    len: s.len(),
                    font: font.clone(),
                    color: col,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let shaped = window
                    .text_system()
                    .shape_line(s.to_string().into(), axis_font_size, &[run], None);
                let _ = shaped.paint(
                    point(px(tx), px(base_y + 6.0)),
                    px(12.0),
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            };
            paint_small(window, cx, "NOW →", seam_x + 4.0, pal.accent);
            let past_s = format!("PAST (-{:.0}s)", (SONO_COLS as f32) * SONO_STEP_SECS);
            let past_run = TextRun {
                len: past_s.len(),
                font: font.clone(),
                color: pal.muted,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let past_sh = window
                .text_system()
                .shape_line(past_s.into(), axis_font_size, &[past_run], None);
            let past_tw: f32 = past_sh.width.into();
            let _ = past_sh.paint(
                point(px((x0 + total_w - past_tw).max(seam_x + 48.0)), px(base_y + 6.0)),
                px(12.0),
                TextAlign::Left,
                None,
                window,
                cx,
            );

            // 7. Idle watermark when no track is loaded
            if !spectrum.has_content {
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
                    .shape_line(txt.into(), px(11.5), &[run], None);
                let tw: f32 = shaped.width.into();
                let tx = (seam_x + (sono_w - tw) * 0.5).clamp(seam_x + 8.0, x0 + total_w - tw - 8.0);
                let _ = shaped.paint(
                    point(px(tx), px(y0 + area_h * 0.5 - 7.0)),
                    px(16.0),
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }

            // 8. Studio hover crosshair + live frequency/dB/time readout across BOTH panes
            if let Some(hp) = hover_pos {
                let mx: f32 = hp.x.into();
                let my: f32 = hp.y.into();
                if mx >= x0 - 2.0
                    && mx <= x0 + total_w + 2.0
                    && my >= y0 - 2.0
                    && my <= base_y + 2.0
                {
                    let row = (((my - y0) / area_h) * n_bands as f32).floor() as isize;
                    let row = row.clamp(0, (n_bands - 1) as isize) as usize;
                    let band_idx = n_bands - 1 - row;
                    let cy = band_to_y(band_idx);
                    let gy = (cy * scale).round() / scale;

                    // Full-width horizontal hairline aligning Left SPEC & Right Spectrogram
                    window.paint_quad(fill(
                        Bounds::new(point(px(x0), px(gy)), size(px(total_w), px(line_w))),
                        pal.accent.alpha(lerp_f32(0.55, 0.68, d)),
                    ));

                    let freq_str = format_probe_freq(band_idx);
                    let readout = if mx >= seam_x {
                        // Inspect historical spectrogram cell (t, f)
                        let frac_x = ((mx - seam_x) / sono_w).clamp(0.0, 1.0);
                        let age_col = ((frac_x * (SONO_COLS - 1) as f32).round() as usize)
                            .min(SONO_COLS - 1);
                        let age_s = age_col as f32 * SONO_STEP_SECS;
                        let hist_db = sono.borrow().sample_db(age_col, band_idx);
                        // Subtle vertical time cursor inside spectrogram
                        let gx = (mx * scale).round() / scale;
                        window.paint_quad(fill(
                            Bounds::new(point(px(gx), px(y0)), size(px(line_w), px(area_h))),
                            pal.accent.alpha(lerp_f32(0.38, 0.48, d)),
                        ));
                        if hist_db > db_floor + 0.5 {
                            format!("{freq_str}  ·  -{age_s:.1}s  ·  {hist_db:.1} dB")
                        } else {
                            format!("{freq_str}  ·  -{age_s:.1}s  ·  <{floor_db} dB")
                        }
                    } else {
                        // Inspect live vertical SPEC band
                        let disp_db = spectrum.band_disp(band_idx);
                        let pk_db = spectrum.band_peak(band_idx);
                        let bx = db_to_left_x(disp_db).clamp(x0, seam_x);
                        window.paint_quad(PaintQuad {
                            bounds: Bounds::new(
                                point(px(bx - 2.5), px(cy - 2.5)),
                                size(px(5.0), px(5.0)),
                            ),
                            corner_radii: Corners::all(px(2.5)),
                            background: lerp_color(pal.accent, Hsla::white(), lerp_f32(0.20, 0.55, d))
                                .into(),
                            border_widths: Edges::default(),
                            border_color: transparent_black(),
                            border_style: BorderStyle::Solid,
                        });
                        if pk_db > disp_db + 0.45 && pk_db > db_floor + 0.25 {
                            format!("{freq_str}  ·  {disp_db:.1} dB  ·  PK {pk_db:.1} dB")
                        } else {
                            format!("{freq_str}  ·  {disp_db:.1} dB")
                        }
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
                    let pill_x = (x0 + total_w - pill_w - 6.0).max(seam_x + 4.0);
                    let pill_y = if cy < y0 + 36.0 {
                        (base_y - pill_h - 6.0).max(y0 + 4.0)
                    } else {
                        y0 + 6.0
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

#[cfg(test)]
mod tests {
    use super::{SONO_COLS, SONO_STEP_SECS, SpectrogramState};
    use crate::spectrum::{BAND_HIRES_EXTRA, BAND_HIRES_N, SpectrumState};

    #[test]
    fn spectrogram_ring_records_newest_at_age_zero_and_wraps_cleanly() {
        let mut sono = SpectrogramState::new();
        let mut spec = SpectrumState::new(-72.0);
        assert_eq!(sono.sample_db(0, 10), -120.0);

        for step_i in 0..(SONO_COLS + 12) {
            spec.disp[10] = -60.0 + (step_i % 50) as f32;
            spec.hi_disp[BAND_HIRES_EXTRA - 1] = -30.0;
            sono.step(SONO_STEP_SECS, true, &spec);
        }

        let last_val = -60.0 + ((SONO_COLS + 11) % 50) as f32;
        assert!((sono.sample_db(0, 10) - last_val).abs() < 1e-4);
        assert!((sono.sample_db(0, BAND_HIRES_N - 1) - (-30.0)).abs() < 1e-4);

        let prev_val = -60.0 + ((SONO_COLS + 10) % 50) as f32;
        assert!((sono.sample_db(1, 10) - prev_val).abs() < 1e-4);

        sono.clear();
        assert_eq!(sono.sample_db(0, 10), -120.0);
    }
}

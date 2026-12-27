use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::*;

use crate::fonts::mono_canvas_font;
use crate::i18n::Lang;
use crate::spectrum::{
    DB_CEIL, HIRES_TOTAL, SpectrumState, fft_hairline_px, format_freq_hz, freq_grid,
    hires_col_freq_bounds,
};
use crate::theme::{Palette, lerp_color};
use crate::ui::{MonoAlign, lerp_f32, mix_col, paint_mono_text, pal_darkness};

/// Rolling 2D Spectrogram history width: 384 columns @ 32 ms/col = ~12.3 s of continuous history.
pub const SONO_COLS: usize = 384;
pub const SONO_STEP_SECS: f32 = 0.032;

/// Ring-buffered raw-bin Hi-Res dB spectrogram history shared with the live vertical FFT curve
/// (`SPEC` view). Stores full floating-point dB values across `HIRES_TOTAL = 680` (`1/60`-octave)
/// columns so changing `Spectrum Range` (`-60 / -72 / -96 dB`) or sweeping `Light ↔ Dark`
/// re-renders the entire 12.3 s needle-sharp history instantaneously with zero loss.
pub struct SpectrogramState {
    /// Column-major ring: column `c` occupies `cols_db[c * HIRES_TOTAL .. (c + 1) * HIRES_TOTAL]`.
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
            cols_db: vec![-120.0; SONO_COLS * HIRES_TOTAL],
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

    /// Advances the scrolling Hi-Res spectrogram from `SpectrumState::hires_disp` at ~31.25 Hz
    /// while playing (single 2.7 KB `memcpy` per tick, zero heap allocations).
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
            let base = self.head * HIRES_TOTAL;
            self.cols_db[base..base + HIRES_TOTAL].copy_from_slice(&spectrum.hires_disp);
            if self.filled < SONO_COLS {
                self.filled += 1;
            }
            self.version = self.version.wrapping_add(1);
        }
    }

    /// Returns the stored dB value at `(age_col, hires_idx)` where `age_col = 0` is `NOW`
    /// (leftmost pixel glued to the emitting seam) and `age_col = SONO_COLS - 1` is oldest (`PAST`).
    #[inline]
    pub fn sample_db(&self, age_col: usize, hires_idx: usize) -> f32 {
        if age_col >= self.filled || hires_idx >= HIRES_TOTAL {
            return -120.0;
        }
        let col = (self.head + SONO_COLS - age_col) % SONO_COLS;
        self.cols_db[col * HIRES_TOTAL + hires_idx]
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
    // Pre-bake perceptual gamma lift (`u^0.88`) straight into the 256-entry BGRA LUT so the
    // 384×680 hot pixel loop performs zero `powf` calls!
    let mut lut = [[0_u8; 4]; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        let u = (i as f32 / 255.0).powf(0.88);
        *slot = glacial_colormap_bgra(u, d);
    }

    let scale_255 = 255.0 / (DB_CEIL - db_floor).max(1.0);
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
        let col_base = col * HIRES_TOTAL;
        for r in 0..rows {
            // Row 0 = highest frequency (`rows - 1`), bottom row = 20 Hz (`col 0`)
            let hi_idx = rows - 1 - r;
            let db = sono.cols_db[col_base + hi_idx];
            let idx = ((db - db_floor) * scale_255).clamp(0.0, 255.0) as usize;
            let off = (r * SONO_COLS + x) * 4;
            raw[off..off + 4].copy_from_slice(&lut[idx]);
        }
    }

    let rgba = image::RgbaImage::from_raw(SONO_COLS as u32, rows as u32, raw)
        .expect("spectrogram BGRA dimensions match buffer size");
    Arc::new(RenderImage::new(vec![image::Frame::new(rgba)]))
}

/// Renders the fused `SPEC` Analyzer view (upgraded to full raw-bin Hi-Res FFT precision):
/// - **Left pane (~23% width)**: Seam-anchored Vertical Real-Time Raw-Bin Hi-Res FFT Curve
///   (`620` standard / `680` Hi-Res columns) whose floor baseline sits flush against the emitting
///   seam and whose `0 dB` scale grows **leftward** (pure live contour, zero peak-hold clutter).
/// - **Right pane (~77% width)**: Needle-sharp 2D Scrolling Hi-Res Spectrogram (`620` / `680` rows)
///   emerging directly out of the shared seam (`NOW → PAST`) on a 1:1 row-aligned logarithmic
///   frequency Y-axis (`20 Hz–24 kHz`, auto-extending to `48 kHz` for `>48 kHz` Hi-Res playback)
///   with clean exterior frequency ticks and zero interior horizontal gridlines.
pub fn render_fused_spec_canvas(
    spectrum: Arc<SpectrumState>,
    sono: Rc<RefCell<SpectrogramState>>,
    tex_cache: Rc<RefCell<SpectrogramTexCache>>,
    hover_pos: Option<Point<Pixels>>,
    lang: Lang,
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
            let n_bands = spectrum.active_band_count(); // 155 standard, 170 Hi-Res (for exterior ticks)
            let n_hires = spectrum.active_hires_count(); // 620 standard, 680 Hi-Res (exact 4:1 alignment)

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
                let row = (n_bands - 1 - band_idx.min(n_bands - 1)) as f32 + 0.5;
                y0 + (row / n_bands as f32) * area_h
            };
            let hires_to_y = |hi_idx: usize| -> f32 {
                // Exact 1:1 row center alignment with Hi-Res spectrogram texture (`n_hires` rows)
                let row = (n_hires - 1 - hi_idx.min(n_hires - 1)) as f32 + 0.5;
                y0 + (row / n_hires as f32) * area_h
            };
            let db_to_left_x = |db: f32| -> f32 {
                let norm = ((db - db_floor) / (DB_CEIL - db_floor)).clamp(0.0, 1.0);
                seam_x - norm * reach
            };

            let font = mono_canvas_font(window, FontWeight::NORMAL);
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
                (0.0_f32, "0dB".to_string(), MonoAlign::Left),
                (0.5_f32, format!("{mid_db}"), MonoAlign::Center),
                (1.0_f32, format!("{floor_db}"), MonoAlign::Right),
            ] {
                let gx = ((x0 + u * (seam_x - x0)) * scale).round() / scale;
                window.paint_quad(fill(
                    Bounds::new(point(px(gx), px(y0)), size(px(line_w), px(area_h))),
                    pal.grid,
                ));
                let anchor_x = match align {
                    MonoAlign::Left => x0,
                    MonoAlign::Center => x0 + (seam_x - x0) * 0.5,
                    MonoAlign::Right => (seam_x - 3.0).max(x0),
                };
                paint_mono_text(window, cx, &font, 10.0, pal.muted, lbl, anchor_x, base_y + 6.0, align);
            }

            // 2. Right 2D Scrolling Hi-Res Spectrogram GPU texture (cached & atlas-safe)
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
                    let img = build_spectrogram_image(&s_ref, n_hires, db_floor, d);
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

            // 3. Left Seam-Anchored Vertical Hi-Res Raw-Bin FFT Curve (620 / 680 exact rows,
            //    growing LEFTWARD, zero intermediate allocs, needle-for-needle locked to seam!)
            let mut max_disp_db = db_floor;
            for i in 0..n_hires {
                if spectrum.hires_disp[i] > max_disp_db {
                    max_disp_db = spectrum.hires_disp[i];
                }
            }
            let max_norm = ((max_disp_db - db_floor) / (DB_CEIL - db_floor)).clamp(0.0, 1.0);
            let stroke_base = lerp_color(pal.accent, rgb(0xbbf6fc).into(), d * 0.55);
            let stroke_col = if max_norm > 0.72 {
                let t = ((max_norm - 0.72) / 0.28).clamp(0.0, 1.0) * d;
                lerp_color(stroke_base, rgb(0xe4fcff).into(), t * 0.65)
            } else {
                stroke_base
            }
            .alpha(lerp_f32(0.88, 0.86, d));

            let top_x = db_to_left_x(spectrum.hires_disp[n_hires - 1]);
            let bot_x = db_to_left_x(spectrum.hires_disp[0]);

            // Airy glacier silhouette fill anchored flush on `seam_x`
            let mut fill_pb = PathBuilder::fill();
            fill_pb.move_to(point(px(seam_x), px(y0)));
            fill_pb.line_to(point(px(top_x), px(y0)));
            for r in 0..n_hires {
                let hi_idx = n_hires - 1 - r;
                fill_pb.line_to(point(
                    px(db_to_left_x(spectrum.hires_disp[hi_idx])),
                    px(hires_to_y(hi_idx)),
                ));
            }
            fill_pb.line_to(point(px(bot_x), px(base_y)));
            fill_pb.line_to(point(px(seam_x), px(base_y)));
            fill_pb.close();
            if let Ok(path) = fill_pb.build() {
                let fill_left = lerp_color(pal.accent, rgb(0x7eeaf4).into(), d * 0.35)
                    .alpha(lerp_f32(0.28, 0.27, d));
                let fill_seam = pal.accent_dim.alpha(lerp_f32(0.05, 0.06, d));
                let grad = linear_gradient(
                    90.0,
                    linear_color_stop(fill_left, 0.0),
                    linear_color_stop(fill_seam, 1.0),
                );
                window.paint_path(path, grad);
            }

            // Ultra-fine DPI-aware hairline vertical raw-bin FFT contour edge
            let mut crest_pb = PathBuilder::stroke(px(fft_hairline_px(scale)));
            crest_pb.move_to(point(px(top_x), px(y0)));
            for r in 0..n_hires {
                let hi_idx = n_hires - 1 - r;
                crest_pb.line_to(point(
                    px(db_to_left_x(spectrum.hires_disp[hi_idx])),
                    px(hires_to_y(hi_idx)),
                ));
            }
            crest_pb.line_to(point(px(bot_x), px(base_y)));
            if let Ok(path) = crest_pb.build() {
                window.paint_path(path, stroke_col);
            }

            // 4. Clean exterior right-side Y-axis frequency scale ticks & labels (no horizontal
            //    logarithmic grid lines drawn across the curve or spectrogram)
            let mut last_lbl_y = f32::NEG_INFINITY;
            let paint_freq_label = |window: &mut Window,
                                    cx: &mut App,
                                    band_idx: usize,
                                    txt: &str,
                                    is_audible_edge: bool,
                                    last_lbl_y: &mut f32| {
                let cy = band_to_y(band_idx);
                let gy = (cy * scale).round() / scale;
                // Guard against cramped overlap on very short windows
                if (gy - *last_lbl_y).abs() < 13.0 {
                    return;
                }
                *last_lbl_y = gy;
                let col = if is_audible_edge { pal.accent } else { pal.muted };
                // Subtle 3 px exterior tick on the right edge of the outer border
                window.paint_quad(fill(
                    Bounds::new(
                        point(px(x0 + total_w), px(gy)),
                        size(px(3.0), px(line_w)),
                    ),
                    if is_audible_edge {
                        pal.accent.alpha(lerp_f32(0.68, 0.78, d))
                    } else {
                        pal.line.alpha(lerp_f32(0.95, 0.85, d))
                    },
                ));
                paint_mono_text(
                    window,
                    cx,
                    &font,
                    10.0,
                    col,
                    txt.to_string(),
                    x0 + total_w + 7.0,
                    gy - 6.0,
                    MonoAlign::Left,
                );
            };

            // Paint from top (high freq) downward so high-freq ticks (40K / 20K) always get priority
            if hi_res {
                // Exact ISO 40K band index: 10^((65+165)/50) = 39.81 kHz
                paint_freq_label(window, cx, 165, "40K", false, &mut last_lbl_y);
            }
            for mark in freq_grid().iter().rev() {
                if let Some(txt) = mark.label {
                    let is_20k_hi = hi_res && mark.band_idx == 150;
                    paint_freq_label(window, cx, mark.band_idx, txt, is_20k_hi, &mut last_lbl_y);
                }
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
            paint_mono_text(
                window,
                cx,
                &font,
                10.0,
                pal.accent,
                lang.pick("NOW →", "当前 →"),
                seam_x + 4.0,
                base_y + 6.0,
                MonoAlign::Left,
            );
            paint_mono_text(
                window,
                cx,
                &font,
                10.0,
                pal.muted,
                format!(
                    "{} (-{:.0}s)",
                    lang.pick("PAST", "过去"),
                    (SONO_COLS as f32) * SONO_STEP_SECS
                ),
                x0 + total_w,
                base_y + 6.0,
                MonoAlign::Right,
            );

            // 7. Idle watermark when no track is loaded
            if !spectrum.has_content {
                paint_mono_text(
                    window,
                    cx,
                    &font,
                    11.5,
                    pal.muted.alpha(0.65),
                    lang.awaiting_signal_watermark(),
                    seam_x + sono_w * 0.5,
                    y0 + area_h * 0.5 - 7.0,
                    MonoAlign::Center,
                );
            }

            // 8. Studio hover crosshair + live raw-bin frequency/dB/time readout across BOTH panes
            if let Some(hp) = hover_pos {
                let mx: f32 = hp.x.into();
                let my: f32 = hp.y.into();
                if mx >= x0 - 2.0
                    && mx <= x0 + total_w + 2.0
                    && my >= y0 - 2.0
                    && my <= base_y + 2.0
                {
                    let row = (((my - y0) / area_h) * n_hires as f32).floor() as isize;
                    let row = row.clamp(0, (n_hires - 1) as isize) as usize;
                    let hi_idx = n_hires - 1 - row;
                    let cy = hires_to_y(hi_idx);
                    let gy = (cy * scale).round() / scale;

                    // Full-width horizontal hairline aligning Left SPEC & Right Spectrogram
                    window.paint_quad(fill(
                        Bounds::new(point(px(x0), px(gy)), size(px(total_w), px(line_w))),
                        pal.accent.alpha(lerp_f32(0.55, 0.68, d)),
                    ));

                    let (_, mid_hz, _) = hires_col_freq_bounds(hi_idx);
                    let freq_str = format_freq_hz(mid_hz);
                    let readout = if mx >= seam_x {
                        // Inspect historical spectrogram cell (t, f)
                        let frac_x = ((mx - seam_x) / sono_w).clamp(0.0, 1.0);
                        let age_col = ((frac_x * (SONO_COLS - 1) as f32).round() as usize)
                            .min(SONO_COLS - 1);
                        let age_s = age_col as f32 * SONO_STEP_SECS;
                        let hist_db = sono.borrow().sample_db(age_col, hi_idx);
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
                        // Inspect live vertical Hi-Res FFT column
                        let disp_db = spectrum.hires_disp[hi_idx];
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
    use crate::spectrum::{HIRES_TOTAL, SpectrumState};

    #[test]
    fn spectrogram_ring_records_newest_at_age_zero_and_wraps_cleanly() {
        let mut sono = SpectrogramState::new();
        let mut spec = SpectrumState::new(-72.0);
        assert_eq!(sono.sample_db(0, 40), -120.0);

        for step_i in 0..(SONO_COLS + 12) {
            spec.hires_disp[40] = -60.0 + (step_i % 50) as f32;
            spec.hires_disp[HIRES_TOTAL - 1] = -30.0;
            sono.step(SONO_STEP_SECS, true, &spec);
        }

        let last_val = -60.0 + ((SONO_COLS + 11) % 50) as f32;
        assert!((sono.sample_db(0, 40) - last_val).abs() < 1e-4);
        assert!((sono.sample_db(0, HIRES_TOTAL - 1) - (-30.0)).abs() < 1e-4);

        let prev_val = -60.0 + ((SONO_COLS + 10) % 50) as f32;
        assert!((sono.sample_db(1, 40) - prev_val).abs() < 1e-4);

        sono.clear();
        assert_eq!(sono.sample_db(0, 40), -120.0);
    }
}

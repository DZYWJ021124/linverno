use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::*;

use crate::Page;
use crate::spectrum::{SpectrumState, paint_spectrum_with_waves};
use crate::theme::{Palette, ThemeWave, WaveField};
use crate::waveform::{WaveformData, paint_level_meter_with_waves, paint_waveform_with_waves};

#[derive(Clone)]
pub struct CachedChrome {
    pub snap_w: u32,
    pub snap_h: u32,
    pub vp_w: i32,
    pub vp_h: i32,
    pub page: Page,
    pub track_seq: Option<usize>,
    pub pixels: Vec<u8>,
}

impl CachedChrome {
    pub fn matches(&self, vp_w: f32, vp_h: f32, page: Page, track_seq: Option<usize>) -> bool {
        self.vp_w == vp_w.round() as i32
            && self.vp_h == vp_h.round() as i32
            && self.page == page
            && self.track_seq == track_seq
    }
}

#[derive(Clone, Copy)]
pub struct ActiveWave {
    pub origin: Point<Pixels>,
    pub progress: f32,
    pub expanding: bool,
    pub to_dark: bool,
    pub prev_r_px: f32,
    pub cur_r_px: f32,
    pub r_logical: f32,
}

pub struct ThemeTransition {
    pub base_dark: bool,
    pub live_dark: bool,
    pub waves: Vec<ActiveWave>,
    pub duration_secs: f32,
    pub snap_w: u32,
    pub snap_h: u32,
    pub work_pixels: Vec<u8>,
    pub cur_img: Option<Arc<RenderImage>>,
}

impl ThemeTransition {
    pub fn ease(t: f32) -> f32 {
        1.0 - (1.0 - t.clamp(0.0, 1.0)).powf(2.2)
    }

    pub fn make_render_image(w: u32, h: u32, bgra: &[u8]) -> Option<Arc<RenderImage>> {
        let img = image::RgbaImage::from_raw(w, h, bgra.to_vec())?;
        Some(Arc::new(RenderImage::new(vec![image::Frame::new(img)])))
    }

    pub fn wave_field(&self) -> WaveField {
        WaveField {
            base_dark: self.base_dark,
            waves: self
                .waves
                .iter()
                .map(|w| ThemeWave {
                    ox: w.origin.x.into(),
                    oy: w.origin.y.into(),
                    r: w.r_logical,
                    to_dark: w.to_dark,
                    progress: w.progress,
                })
                .collect(),
        }
    }

    #[inline]
    fn eval_overlay_alpha(&self, x: f32, y: f32, sx: f32, sy: f32) -> u8 {
        const FEATHER: f32 = 3.0;
        let half_f = FEATHER * 0.5;
        let mut a = if self.base_dark == self.live_dark {
            0.0_f32
        } else {
            1.0_f32
        };
        for w in &self.waves {
            let ox = f32::from(w.origin.x) * sx;
            let oy = f32::from(w.origin.y) * sy;
            let dx = x - ox;
            let dy = y - oy;
            let dist = (dx * dx + dy * dy).sqrt();
            let cov = ((w.cur_r_px + half_f - dist) / FEATHER).clamp(0.0, 1.0);
            if cov > 0.0 {
                let target = if w.to_dark == self.live_dark {
                    0.0_f32
                } else {
                    1.0_f32
                };
                a = a * (1.0 - cov) + target * cov;
            }
        }
        (a * 255.0 + 0.5) as u8
    }

    pub fn rebuild_full_alpha(&mut self, vp_w: f32, vp_h: f32, window: &mut Window) {
        if self.snap_w == 0 || self.snap_h == 0 || self.work_pixels.is_empty() {
            return;
        }
        let w = self.snap_w;
        let h = self.snap_h;
        let sx = w as f32 / vp_w.max(1.0);
        let sy = h as f32 / vp_h.max(1.0);
        let stride = (w as usize) * 4;
        for y in 0..h {
            let py = y as f32 + 0.5;
            let row_off = (y as usize) * stride;
            for x in 0..w {
                let px_x = x as f32 + 0.5;
                self.work_pixels[row_off + (x as usize) * 4 + 3] =
                    self.eval_overlay_alpha(px_x, py, sx, sy);
            }
        }
        if let Some(new_img) = Self::make_render_image(w, h, &self.work_pixels) {
            if let Some(old_img) = self.cur_img.replace(new_img) {
                let _ = window.drop_image(old_img);
            }
        }
    }

    /// Advances all concurrent expanding/retracting waves and incrementally updates only the
    /// thin moved annuli in `work_pixels`. Returns `Some(final_dark)` once all waves finish.
    pub fn step(&mut self, dt: f32, vp_w: f32, vp_h: f32, window: &mut Window) -> Option<bool> {
        let w = self.snap_w;
        let h = self.snap_h;
        let sx = if w > 0 { w as f32 / vp_w.max(1.0) } else { 1.0 };
        let sy = if h > 0 { h as f32 / vp_h.max(1.0) } else { 1.0 };

        let mut changed_annuli: Vec<(f32, f32, f32, f32)> = Vec::with_capacity(self.waves.len());

        for wave in &mut self.waves {
            let speed = if wave.expanding {
                1.0 / self.duration_secs
            } else {
                -1.0 / (self.duration_secs * 0.78)
            };
            wave.progress = (wave.progress + dt * speed).clamp(0.0, 1.0);

            let ox_l: f32 = wave.origin.x.into();
            let oy_l: f32 = wave.origin.y.into();
            let max_r_l =
                (ox_l.max(vp_w - ox_l).powi(2) + oy_l.max(vp_h - oy_l).powi(2)).sqrt() + 4.0;
            wave.r_logical = max_r_l * Self::ease(wave.progress);

            if w > 0 && h > 0 {
                let ox_p = ox_l * sx;
                let oy_p = oy_l * sy;
                let max_r_p =
                    (ox_p.max(w as f32 - ox_p).powi(2) + oy_p.max(h as f32 - oy_p).powi(2)).sqrt()
                        + 4.0;
                wave.prev_r_px = wave.cur_r_px;
                wave.cur_r_px = max_r_p * Self::ease(wave.progress);
                if (wave.cur_r_px - wave.prev_r_px).abs() > 0.25 {
                    changed_annuli.push((ox_p, oy_p, wave.prev_r_px, wave.cur_r_px));
                }
            }
        }

        while let Some(first) = self.waves.first() {
            if first.expanding && first.progress >= 1.0 {
                self.base_dark = first.to_dark;
                self.waves.remove(0);
            } else {
                break;
            }
        }
        if self.waves.len() == 1 && !self.waves[0].expanding && self.waves[0].progress <= 0.0 {
            self.waves.clear();
            return Some(self.base_dark);
        }
        if self.waves.is_empty() {
            return Some(self.base_dark);
        }

        if !changed_annuli.is_empty() && w > 0 && h > 0 && !self.work_pixels.is_empty() {
            const FEATHER: f32 = 3.0;
            let half_f = FEATHER * 0.5;
            let stride = (w as usize) * 4;

            for &(ox_p, oy_p, prev_r, cur_r) in &changed_annuli {
                let band_lo = (prev_r.min(cur_r) - half_f - 1.5).max(0.0);
                let band_hi = prev_r.max(cur_r) + half_f + 1.5;
                let band_lo_sq = band_lo * band_lo;
                let band_hi_sq = band_hi * band_hi;

                let y0 = (oy_p - band_hi).floor().max(0.0) as u32;
                let y1 = (oy_p + band_hi).ceil().min(h as f32) as u32;

                for y in y0..y1 {
                    let py = y as f32 + 0.5;
                    let dy = py - oy_p;
                    let dy2 = dy * dy;
                    if dy2 >= band_hi_sq {
                        continue;
                    }
                    let max_dx = (band_hi_sq - dy2).sqrt();
                    let row_x0 = (ox_p - max_dx).floor().max(0.0) as u32;
                    let row_x1 = (ox_p + max_dx).ceil().min(w as f32) as u32;
                    let row_off = (y as usize) * stride;

                    let (skip_l, skip_r_x) = if dy2 < band_lo_sq {
                        let sdx = (band_lo_sq - dy2).sqrt();
                        (
                            (ox_p - sdx).ceil().max(row_x0 as f32) as u32,
                            (ox_p + sdx).floor().min(row_x1 as f32) as u32,
                        )
                    } else {
                        (row_x1, row_x1)
                    };

                    if skip_l < skip_r_x {
                        for x in row_x0..skip_l {
                            self.work_pixels[row_off + (x as usize) * 4 + 3] =
                                self.eval_overlay_alpha(x as f32 + 0.5, py, sx, sy);
                        }
                        for x in skip_r_x..row_x1 {
                            self.work_pixels[row_off + (x as usize) * 4 + 3] =
                                self.eval_overlay_alpha(x as f32 + 0.5, py, sx, sy);
                        }
                    } else {
                        for x in row_x0..row_x1 {
                            self.work_pixels[row_off + (x as usize) * 4 + 3] =
                                self.eval_overlay_alpha(x as f32 + 0.5, py, sx, sy);
                        }
                    }
                }
            }

            if let Some(new_img) = Self::make_render_image(w, h, &self.work_pixels) {
                if let Some(old_img) = self.cur_img.replace(new_img) {
                    let _ = window.drop_image(old_img);
                }
            }
        }

        None
    }
}

pub struct LiveAnalyzerOverlay {
    pub spec: Arc<SpectrumState>,
    pub wave: Arc<WaveformData>,
    pub progress: f32,
    pub has_track: bool,
    pub level: f32,
    pub spec_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub wave_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub meter_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

/// True multi-wave radial View-Transition overlay with 100% REAL-TIME LIVE dual-theme rendering.
pub fn render_theme_transition_overlay(
    field: WaveField,
    chrome_snap: Option<Arc<RenderImage>>,
    live_analyzer: Option<LiveAnalyzerOverlay>,
) -> impl IntoElement {
    div()
        .absolute()
        .inset_0()
        .child(
            canvas(
                move |bounds, _window, _cx| bounds,
                move |bounds, _, window, cx| {
                    if let Some(ref img) = chrome_snap {
                        let _ = window.paint_image(
                            bounds,
                            bounds,
                            Corners::default(),
                            img.clone(),
                            0,
                            false,
                        );
                    }

                    if let Some(ref live) = live_analyzer {
                        if let Some(sb) = live.spec_bounds.get() {
                            paint_spectrum_with_waves(sb, &live.spec, &field, window, cx);
                        }
                        if let Some(wb) = live.wave_bounds.get() {
                            paint_waveform_with_waves(
                                wb,
                                &live.wave,
                                live.progress,
                                live.has_track,
                                &field,
                                window,
                            );
                        }
                        if let Some(mb) = live.meter_bounds.get() {
                            paint_level_meter_with_waves(mb, live.level, &field, window);
                        }
                    }

                    const SEGS: usize = 80;
                    for wave in &field.waves {
                        if wave.progress <= 0.002 || wave.r <= 1.0 {
                            continue;
                        }
                        let accent = Palette::for_mode(wave.to_dark).accent;
                        let fade = (1.0 - wave.progress).powf(0.75);
                        let halo_layers: [(f32, f32, Hsla); 2] = [
                            (16.0, 0.14 * fade, accent),
                            (2.2, 0.52 * fade, accent),
                        ];
                        for (stroke_w, alpha, col) in halo_layers {
                            if alpha <= 0.004 {
                                continue;
                            }
                            let mut ring = PathBuilder::stroke(px(stroke_w));
                            ring.move_to(point(px(wave.ox + wave.r), px(wave.oy)));
                            for k in 1..=SEGS {
                                let a = std::f32::consts::TAU * ((k % SEGS) as f32) / (SEGS as f32);
                                ring.line_to(point(
                                    px(wave.ox + wave.r * a.cos()),
                                    px(wave.oy + wave.r * a.sin()),
                                ));
                            }
                            if let Ok(path) = ring.build() {
                                window.paint_path(path, col.alpha(alpha));
                            }
                        }
                    }
                },
            )
            .size_full(),
        )
}

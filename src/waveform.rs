use gpui_kit::*;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use crate::fonts::FONT_MONO;
use crate::library::fmt_time;
use crate::theme::{Palette, WaveField};

/// High-resolution waveform envelope (2000 bins, matching Avalonia's studio-grade scrub bar).
pub const WAVE_BINS: usize = 2000;

#[derive(Clone)]
pub struct WaveformData {
    pub peak: Vec<f32>,
    pub rms: Vec<f32>,
    pub valid_bins: usize,
}

impl WaveformData {
    pub fn empty() -> Self {
        Self {
            peak: vec![0.0; WAVE_BINS],
            rms: vec![0.0; WAVE_BINS],
            valid_bins: 0,
        }
    }
}

/// High-density 1px-stride symmetric dual-layer waveform scrub bar:
/// - Exact 1-logical-pixel integer column stride (zero uneven spacing / Moiré aliasing)
/// - Smooth vertical gradient (frost cyan center → warm amber tips on high peaks)
/// - Dual-layer outer peak (translucent) + inner RMS core (crisp)
/// - Interactive hover vertical hairline + floating `Roboto Mono` timestamp preview pill
#[allow(clippy::too_many_arguments)]
pub fn render_waveform_canvas(
    data: Arc<WaveformData>,
    progress: f32,
    duration_secs: f32,
    hover_ratio: Option<f32>,
    has_track: bool,
    pal: Palette,
    bounds_slot: Rc<Cell<Option<Bounds<Pixels>>>>,
) -> impl IntoElement {
    let progress = progress.clamp(0.0, 1.0);

    canvas(
        move |bounds, _window, _cx| {
            bounds_slot.set(Some(bounds));
            bounds
        },
        move |bounds, _, window, cx| {
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            if w <= 8.0 || h <= 6.0 {
                return;
            }
            let ox: f32 = bounds.origin.x.into();
            let oy: f32 = bounds.origin.y.into();
            let ox_snap = ox.floor();
            let mid_y = (oy + h * 0.5).floor();
            let max_half = (h * 0.5 - 2.0).max(4.0);

            // Subtle zero centerline
            window.paint_quad(fill(
                Bounds::new(point(px(ox_snap), px(mid_y)), size(px(w), px(1.0))),
                pal.line.alpha(0.65),
            ));

            if !has_track {
                return;
            }

            let total_bins = data.peak.len().min(data.rms.len());
            let valid = data.valid_bins.min(total_bins);
            if total_bins > 0 && valid > 0 {
                let cols = (w.floor() as usize).max(1);
                let play_col = ((progress * cols as f32).round() as usize).min(cols);

                let outer_alpha = if pal.dark { 0.46 } else { 0.44 };
                let core_alpha = if pal.dark { 0.94 } else { 0.92 };
                let un_outer = pal.wave_unplayed.alpha(if pal.dark { 0.45 } else { 0.42 });
                let un_core = pal.wave_unplayed_rms.alpha(if pal.dark { 0.84 } else { 0.80 });

                let played_top_grad = |pk_ratio: f32, alpha: f32| -> Background {
                    if pk_ratio <= 0.72 {
                        pal.accent.alpha(alpha).into()
                    } else {
                        let t = ((pk_ratio - 0.72) / 0.28).clamp(0.0, 1.0);
                        let tip = lerp_hsla(pal.accent, pal.amber, t * 0.85).alpha(alpha);
                        let base = pal.accent.alpha(alpha);
                        linear_gradient(
                            180.0,
                            linear_color_stop(tip, 0.0),
                            linear_color_stop(base, 0.48),
                        )
                    }
                };

                let played_bot_grad = |pk_ratio: f32, alpha: f32| -> Background {
                    if pk_ratio <= 0.72 {
                        pal.accent.alpha(alpha).into()
                    } else {
                        let t = ((pk_ratio - 0.72) / 0.28).clamp(0.0, 1.0);
                        let tip = lerp_hsla(pal.accent, pal.amber, t * 0.85).alpha(alpha);
                        let base = pal.accent.alpha(alpha);
                        linear_gradient(
                            180.0,
                            linear_color_stop(base, 0.52),
                            linear_color_stop(tip, 1.0),
                        )
                    }
                };

                for k in 0..cols {
                    let b0 = (k * total_bins) / cols;
                    let mut b1 = ((k + 1) * total_bins) / cols;
                    if b1 <= b0 {
                        b1 = (b0 + 1).min(total_bins);
                    }
                    if b0 >= valid {
                        continue;
                    }
                    let b_end = b1.min(valid);
                    let mut pk = 0.0_f32;
                    let mut sum_sq = 0.0_f64;
                    for b in b0..b_end {
                        let bp = data.peak[b];
                        let br = data.rms[b];
                        if bp > pk {
                            pk = bp;
                        }
                        sum_sq += (br as f64) * (br as f64);
                    }
                    let rm = (sum_sq / (b_end - b0).max(1) as f64).sqrt() as f32;
                    let pk_h = (pk * max_half).max(1.0);
                    let rm_h = (rm * max_half * 1.15).min(pk_h).max(0.75);
                    let bx = ox_snap + k as f32;
                    let played = k < play_col;

                    if played {
                        window.paint_quad(fill(
                            Bounds::new(point(px(bx), px(mid_y - pk_h)), size(px(1.0), px(pk_h))),
                            played_top_grad(pk, outer_alpha),
                        ));
                        window.paint_quad(fill(
                            Bounds::new(point(px(bx), px(mid_y)), size(px(1.0), px(pk_h))),
                            played_bot_grad(pk, outer_alpha),
                        ));
                        let rm_ratio = (rm * 1.15).min(pk);
                        window.paint_quad(fill(
                            Bounds::new(point(px(bx), px(mid_y - rm_h)), size(px(1.0), px(rm_h))),
                            played_top_grad(rm_ratio, core_alpha),
                        ));
                        window.paint_quad(fill(
                            Bounds::new(point(px(bx), px(mid_y)), size(px(1.0), px(rm_h))),
                            played_bot_grad(rm_ratio, core_alpha),
                        ));
                    } else {
                        window.paint_quad(fill(
                            Bounds::new(
                                point(px(bx), px(mid_y - pk_h)),
                                size(px(1.0), px(pk_h * 2.0)),
                            ),
                            un_outer,
                        ));
                        window.paint_quad(fill(
                            Bounds::new(
                                point(px(bx), px(mid_y - rm_h)),
                                size(px(1.0), px(rm_h * 2.0)),
                            ),
                            un_core,
                        ));
                    }
                }

                // Crisp 2px playhead needle
                let play_x = (ox_snap + play_col as f32).clamp(ox_snap, ox_snap + w - 2.0);
                window.paint_quad(fill(
                    Bounds::new(point(px(play_x), px(oy + 1.0)), size(px(2.0), px(h - 2.0))),
                    pal.amber,
                ));
            }

            // Hover / drag hairline + floating Roboto Mono timestamp preview pill
            if let Some(hr) = hover_ratio {
                let hr = hr.clamp(0.0, 1.0);
                let hx = (ox_snap + hr * w).round().clamp(ox_snap, ox_snap + w - 1.0);
                window.paint_quad(fill(
                    Bounds::new(point(px(hx), px(oy + 1.0)), size(px(1.0), px(h - 2.0))),
                    pal.text.alpha(if pal.dark { 0.72 } else { 0.62 }),
                ));

                if duration_secs > 0.0 {
                    let preview_txt = fmt_time(duration_secs * hr);
                    let mut font = window.text_style().font();
                    font.family = FONT_MONO.into();
                    font.weight = FontWeight::BOLD;
                    let run = TextRun {
                        len: preview_txt.len(),
                        font,
                        color: pal.text,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let shaped =
                        window
                            .text_system()
                            .shape_line(preview_txt.into(), px(10.5), &[run], None);
                    let tw: f32 = shaped.width.into();
                    let pill_w = tw + 10.0;
                    let pill_h = 16.0_f32;
                    let pill_x = (hx - pill_w * 0.5).clamp(ox + 2.0, ox + w - pill_w - 2.0);
                    let pill_y = oy + 2.0;

                    window.paint_quad(PaintQuad {
                        bounds: Bounds::new(
                            point(px(pill_x), px(pill_y)),
                            size(px(pill_w), px(pill_h)),
                        ),
                        corner_radii: Corners::all(px(3.0)),
                        background: pal.panel.alpha(0.94).into(),
                        border_widths: Edges::all(px(1.0)),
                        border_color: pal.accent.alpha(0.55),
                        border_style: BorderStyle::Solid,
                    });
                    let _ = shaped.paint(
                        point(px(pill_x + 5.0), px(pill_y + 1.5)),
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

fn lerp_hsla(a: Hsla, b: Hsla, t: f32) -> Hsla {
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

pub fn render_level_meter(
    level: f32,
    pal: Palette,
    bounds_slot: Rc<Cell<Option<Bounds<Pixels>>>>,
) -> impl IntoElement {
    let level = level.clamp(0.0, 1.0);
    canvas(
        move |bounds, _window, _cx| {
            bounds_slot.set(Some(bounds));
            bounds
        },
        move |bounds, _, window, _cx| {
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            if w <= 2.0 || h <= 2.0 {
                return;
            }
            let r = px(h * 0.5);
            window.paint_quad(PaintQuad {
                bounds,
                corner_radii: Corners::all(r),
                background: pal.track_bg.into(),
                border_widths: Edges::default(),
                border_color: transparent_black(),
                border_style: BorderStyle::Solid,
            });
            if level > 0.002 {
                let fw = (w * level).max(h * 0.5).min(w);
                let end_col = if level > 0.78 {
                    let t = ((level - 0.78) / 0.22).clamp(0.0, 1.0);
                    lerp_hsla(pal.accent, pal.amber, t * 0.85)
                } else {
                    pal.accent
                };
                let grad = linear_gradient(
                    90.0,
                    linear_color_stop(pal.accent_dim, 0.0),
                    linear_color_stop(end_col, 1.0),
                );
                window.paint_quad(PaintQuad {
                    bounds: Bounds::new(bounds.origin, size(px(fw), px(h))),
                    corner_radii: Corners::all(r),
                    background: grad,
                    border_widths: Edges::default(),
                    border_color: transparent_black(),
                    border_style: BorderStyle::Solid,
                });
            }
        },
    )
    .h(px(8.0))
    .w_full()
}

/// Renders the LIVE waveform scrub bar & moving playhead split across every active circular wave.
pub fn paint_waveform_with_waves(
    bounds: Bounds<Pixels>,
    data: &WaveformData,
    progress: f32,
    has_track: bool,
    field: &WaveField,
    window: &mut Window,
) {
    let w: f32 = bounds.size.width.into();
    let h: f32 = bounds.size.height.into();
    if w <= 8.0 || h <= 6.0 {
        return;
    }
    let progress = progress.clamp(0.0, 1.0);
    let ox: f32 = bounds.origin.x.into();
    let oy: f32 = bounds.origin.y.into();
    let ox_snap = ox.floor();
    let mid_y = (oy + h * 0.5).floor();
    let max_half = (h * 0.5 - 2.0).max(4.0);

    let pal_dark = Palette::dark();
    let pal_light = Palette::light();
    let pal_of = |d: bool| if d { pal_dark } else { pal_light };

    field.paint_clipped_bg(bounds, window, |p| p.panel_alt);

    let mut segs: Vec<(f32, f32, bool)> = Vec::with_capacity(8);

    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        field.split_horizontal(mid_y + 0.5, ox_snap, ox_snap + w, &mut segs);
        for &(sx0, sx1, is_dark) in &segs {
            window.paint_quad(fill(
                Bounds::new(point(px(sx0), px(mid_y)), size(px(sx1 - sx0), px(1.0))),
                pal_of(is_dark).line.alpha(0.65),
            ));
        }

        if !has_track {
            return;
        }
        let total_bins = data.peak.len().min(data.rms.len());
        let valid = data.valid_bins.min(total_bins);
        if total_bins == 0 || valid == 0 {
            return;
        }

        let cols = (w.floor() as usize).max(1);
        let play_col = ((progress * cols as f32).round() as usize).min(cols);

        let paint_played_half = |bx: f32,
                                 y_top: f32,
                                 y_bot: f32,
                                 is_upper: bool,
                                 pk_ratio: f32,
                                 window: &mut Window,
                                 segs: &mut Vec<(f32, f32, bool)>,
                                 is_core: bool| {
            let span = (y_bot - y_top).max(0.5);
            field.split_vertical(bx + 0.5, y_top, y_bot, segs);
            for &(sy0, sy1, is_dark) in segs.iter() {
                let p = pal_of(is_dark);
                let alpha = if is_core {
                    if is_dark { 0.94 } else { 0.92 }
                } else if is_dark {
                    0.46
                } else {
                    0.44
                };
                let bg: Background = if pk_ratio <= 0.72 {
                    p.accent.alpha(alpha).into()
                } else {
                    let t = ((pk_ratio - 0.72) / 0.28).clamp(0.0, 1.0);
                    let tip = lerp_hsla(p.accent, p.amber, t * 0.85).alpha(alpha);
                    let base = p.accent.alpha(alpha);
                    let f0 = ((sy0 - y_top) / span).clamp(0.0, 1.0);
                    let f1 = ((sy1 - y_top) / span).clamp(0.0, 1.0);
                    let sample = |f: f32| -> Hsla {
                        if is_upper {
                            lerp_hsla(tip, base, (f / 0.48).clamp(0.0, 1.0))
                        } else {
                            lerp_hsla(base, tip, ((f - 0.52) / 0.48).clamp(0.0, 1.0))
                        }
                    };
                    linear_gradient(
                        180.0,
                        linear_color_stop(sample(f0), 0.0),
                        linear_color_stop(sample(f1), 1.0),
                    )
                };
                window.paint_quad(fill(
                    Bounds::new(point(px(bx), px(sy0)), size(px(1.0), px(sy1 - sy0))),
                    bg,
                ));
            }
        };

        for k in 0..cols {
            let b0 = (k * total_bins) / cols;
            let mut b1 = ((k + 1) * total_bins) / cols;
            if b1 <= b0 {
                b1 = (b0 + 1).min(total_bins);
            }
            if b0 >= valid {
                continue;
            }
            let b_end = b1.min(valid);
            let mut pk = 0.0_f32;
            let mut sum_sq = 0.0_f64;
            for b in b0..b_end {
                let bp = data.peak[b];
                let br = data.rms[b];
                if bp > pk {
                    pk = bp;
                }
                sum_sq += (br as f64) * (br as f64);
            }
            let rm = (sum_sq / (b_end - b0).max(1) as f64).sqrt() as f32;
            let pk_h = (pk * max_half).max(1.0);
            let rm_h = (rm * max_half * 1.15).min(pk_h).max(0.75);
            let bx = ox_snap + k as f32;
            let played = k < play_col;

            if played {
                paint_played_half(bx, mid_y - pk_h, mid_y, true, pk, window, &mut segs, false);
                paint_played_half(bx, mid_y, mid_y + pk_h, false, pk, window, &mut segs, false);
                let rm_ratio = (rm * 1.15).min(pk);
                paint_played_half(bx, mid_y - rm_h, mid_y, true, rm_ratio, window, &mut segs, true);
                paint_played_half(bx, mid_y, mid_y + rm_h, false, rm_ratio, window, &mut segs, true);
            } else {
                field.split_vertical(bx + 0.5, mid_y - pk_h, mid_y + pk_h, &mut segs);
                for &(sy0, sy1, is_dark) in &segs {
                    let p = pal_of(is_dark);
                    let col = p.wave_unplayed.alpha(if is_dark { 0.45 } else { 0.42 });
                    window.paint_quad(fill(
                        Bounds::new(point(px(bx), px(sy0)), size(px(1.0), px(sy1 - sy0))),
                        col,
                    ));
                }
                field.split_vertical(bx + 0.5, mid_y - rm_h, mid_y + rm_h, &mut segs);
                for &(sy0, sy1, is_dark) in &segs {
                    let p = pal_of(is_dark);
                    let col = p.wave_unplayed_rms.alpha(if is_dark { 0.84 } else { 0.80 });
                    window.paint_quad(fill(
                        Bounds::new(point(px(bx), px(sy0)), size(px(1.0), px(sy1 - sy0))),
                        col,
                    ));
                }
            }
        }

        let play_x = (ox_snap + play_col as f32).clamp(ox_snap, ox_snap + w - 2.0);
        field.split_vertical(play_x + 1.0, oy + 1.0, oy + h - 1.0, &mut segs);
        for &(sy0, sy1, is_dark) in &segs {
            window.paint_quad(fill(
                Bounds::new(point(px(play_x), px(sy0)), size(px(2.0), px(sy1 - sy0))),
                pal_of(is_dark).amber,
            ));
        }
    });
}

/// Renders the LIVE RMS level meter split cleanly across every active circular wave.
pub fn paint_level_meter_with_waves(
    bounds: Bounds<Pixels>,
    level: f32,
    field: &WaveField,
    window: &mut Window,
) {
    let w: f32 = bounds.size.width.into();
    let h: f32 = bounds.size.height.into();
    if w <= 2.0 || h <= 2.0 {
        return;
    }
    let level = level.clamp(0.0, 1.0);
    let ox: f32 = bounds.origin.x.into();
    let oy: f32 = bounds.origin.y.into();
    let mid_y = oy + h * 0.5;
    let r = px(h * 0.5);

    let pal_dark = Palette::dark();
    let pal_light = Palette::light();
    let pal_of = |d: bool| if d { pal_dark } else { pal_light };

    let mut segs: Vec<(f32, f32, bool)> = Vec::with_capacity(8);

    field.split_horizontal(mid_y, ox, ox + w, &mut segs);
    let n_bg = segs.len();
    for (idx, &(sx0, sx1, is_dark)) in segs.iter().enumerate() {
        let rl = if idx == 0 { r } else { px(0.0) };
        let rr = if idx + 1 == n_bg { r } else { px(0.0) };
        window.paint_quad(PaintQuad {
            bounds: Bounds::new(point(px(sx0), px(oy)), size(px(sx1 - sx0), px(h))),
            corner_radii: Corners {
                top_left: rl,
                bottom_left: rl,
                top_right: rr,
                bottom_right: rr,
            },
            background: pal_of(is_dark).track_bg.into(),
            border_widths: Edges::default(),
            border_color: transparent_black(),
            border_style: BorderStyle::Solid,
        });
    }

    if level > 0.002 {
        let fw = (w * level).max(h * 0.5).min(w);
        field.split_horizontal(mid_y, ox, ox + fw, &mut segs);
        let n_fg = segs.len();
        for (idx, &(sx0, sx1, is_dark)) in segs.iter().enumerate() {
            let p = pal_of(is_dark);
            let end_col = if level > 0.78 {
                let t = ((level - 0.78) / 0.22).clamp(0.0, 1.0);
                lerp_hsla(p.accent, p.amber, t * 0.85)
            } else {
                p.accent
            };
            let f0 = ((sx0 - ox) / fw).clamp(0.0, 1.0);
            let f1 = ((sx1 - ox) / fw).clamp(0.0, 1.0);
            let c0 = lerp_hsla(p.accent_dim, end_col, f0);
            let c1 = lerp_hsla(p.accent_dim, end_col, f1);
            let rl = if idx == 0 { r } else { px(0.0) };
            let rr = if idx + 1 == n_fg { r } else { px(0.0) };
            window.paint_quad(PaintQuad {
                bounds: Bounds::new(point(px(sx0), px(oy)), size(px(sx1 - sx0), px(h))),
                corner_radii: Corners {
                    top_left: rl,
                    bottom_left: rl,
                    top_right: rr,
                    bottom_right: rr,
                },
                background: linear_gradient(
                    90.0,
                    linear_color_stop(c0, 0.0),
                    linear_color_stop(c1, 1.0),
                ),
                border_widths: Edges::default(),
                border_color: transparent_black(),
                border_style: BorderStyle::Solid,
            });
        }
    }
}

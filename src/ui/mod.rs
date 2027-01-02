mod analyzer;
mod library;
mod titlebar;

use gpui_kit::component::Selectable;
use gpui_kit::*;

use crate::theme::Palette;

pub(crate) use crate::theme::lerp_color as mix_col;

#[inline]
pub(crate) fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0.0, 1.0)
}

/// Continuous `0.0` (Light) .. `1.0` (Dark) factor derived from `pal.bg` luminance so glass
/// highlights, bevels, and shadows interpolate smoothly throughout the 0.44 s theme transition
/// without snapping at `t = 0.5`.
#[inline]
pub(crate) fn pal_darkness(pal: Palette) -> f32 {
    let c = pal.bg.to_rgb();
    let luma = 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
    ((0.92 - luma) / (0.92 - 0.08)).clamp(0.0, 1.0)
}

#[inline]
pub(crate) fn cool_shadow_base(d: f32) -> Hsla {
    mix_col(rgb(0x0d253f).into(), rgb(0x01050c).into(), d)
}

#[inline]
pub(crate) fn ice_highlight_base(d: f32) -> Hsla {
    mix_col(Hsla::white(), rgb(0xdaf8ff).into(), d)
}

/// Top frosted-glass card color matching `glacial_card_bg` (used by marquee edge fade masks so
/// scrolled titles blend seamlessly with zero visible tint seam in both Dark & Light modes).
#[inline]
pub(crate) fn glacial_card_top_color(pal: Palette, base_alpha: f32) -> Hsla {
    let d = pal_darkness(pal);
    let ice = ice_highlight_base(d);
    mix_col(pal.panel, ice, lerp_f32(0.46, 0.06, d)).alpha((base_alpha + 0.04).min(0.95))
}

/// Translucent glacial frosted-glass card fill with subtle top-to-bottom frost sheen.
pub(crate) fn glacial_card_bg(pal: Palette, base_alpha: f32) -> Background {
    let top = glacial_card_top_color(pal, base_alpha);
    let bot = mix_col(pal.panel, pal.bg, 0.14).alpha(base_alpha);
    linear_gradient(
        180.0,
        linear_color_stop(top, 0.0),
        linear_color_stop(bot, 1.0),
    )
}

/// Crisp glacial hairline edge border for outer frosted container cards.
pub(crate) fn glacial_card_border(pal: Palette) -> Hsla {
    let d = pal_darkness(pal);
    mix_col(pal.line, rgb(0x88e6f5).into(), lerp_f32(0.05, 0.16, d))
        .alpha(lerp_f32(0.90, 0.80, d))
}

/// Native GPU analytical drop shadow + soft icy top inset catchlight + subtle upper frost bloom +
/// bottom frost depth rim for frosted glass cards.
pub(crate) fn glacial_card_shadows(pal: Palette) -> Vec<BoxShadow> {
    let d = pal_darkness(pal);
    let sh = cool_shadow_base(d);
    let hi = ice_highlight_base(d);
    vec![
        BoxShadow::new(px(0.0), px(8.0), sh.alpha(lerp_f32(0.10, 0.36, d)))
            .blur_radius(px(20.0))
            .spread_radius(px(-4.0)),
        BoxShadow::new(px(0.0), px(2.0), sh.alpha(lerp_f32(0.07, 0.28, d)))
            .blur_radius(px(5.0))
            .spread_radius(px(-1.0)),
        BoxShadow::new(px(0.0), px(1.0), hi.alpha(lerp_f32(0.88, 0.16, d))).inset(),
        BoxShadow::new(
            px(0.0),
            px(2.0),
            mix_col(Hsla::white(), rgb(0x76e7f7).into(), d).alpha(lerp_f32(0.32, 0.045, d)),
        )
        .blur_radius(px(7.0))
        .spread_radius(px(-2.0))
        .inset(),
        BoxShadow::new(px(0.0), px(-1.0), sh.alpha(lerp_f32(0.10, 0.32, d))).inset(),
    ]
}

/// Elevated opaque frosted-glass popover / dropdown / modal shadow stack (borderless-ready).
pub(crate) fn glacial_popover_shadows(pal: Palette) -> Vec<BoxShadow> {
    let d = pal_darkness(pal);
    let sh = cool_shadow_base(d);
    let hi = ice_highlight_base(d);
    vec![
        BoxShadow::new(px(0.0), px(14.0), sh.alpha(lerp_f32(0.20, 0.62, d)))
            .blur_radius(px(30.0))
            .spread_radius(px(-4.0)),
        BoxShadow::new(px(0.0), px(3.0), sh.alpha(lerp_f32(0.12, 0.42, d)))
            .blur_radius(px(8.0))
            .spread_radius(px(-1.0)),
        BoxShadow::new(px(0.0), px(1.0), hi.alpha(lerp_f32(0.88, 0.18, d)))
            .blur_radius(px(1.5))
            .inset(),
        BoxShadow::new(px(0.0), px(-1.0), sh.alpha(lerp_f32(0.08, 0.35, d)))
            .blur_radius(px(1.5))
            .inset(),
    ]
}

/// Borderless recessed instrument channel fill (used for the waveform window and segmented tab rail).
pub(crate) fn recessed_bay_bg(pal: Palette) -> Background {
    let d = pal_darkness(pal);
    let top = mix_col(
        mix_col(pal.bg, pal.line, 0.24),
        mix_col(pal.bg, rgb(0x02070f).into(), 0.52),
        d,
    )
    .alpha(lerp_f32(0.88, 0.94, d));
    let bot = mix_col(
        mix_col(pal.bg, pal.panel, 0.52),
        mix_col(pal.bg, rgb(0x081322).into(), 0.44),
        d,
    )
    .alpha(lerp_f32(0.84, 0.90, d));
    linear_gradient(
        180.0,
        linear_color_stop(top, 0.0),
        linear_color_stop(bot, 1.0),
    )
}

/// Soft recessed channel shadows (waveform display slot & segmented tab slider rail).
pub(crate) fn recessed_bay_shadows(pal: Palette) -> Vec<BoxShadow> {
    let d = pal_darkness(pal);
    let sh = cool_shadow_base(d);
    let hi = ice_highlight_base(d);
    vec![
        BoxShadow::new(px(0.0), px(2.0), sh.alpha(lerp_f32(0.15, 0.68, d)))
            .blur_radius(px(5.0))
            .inset(),
        BoxShadow::new(px(0.0), px(0.0), sh.alpha(lerp_f32(0.08, 0.36, d)))
            .blur_radius(px(2.5))
            .inset(),
        BoxShadow::new(px(0.0), px(1.0), hi.alpha(lerp_f32(0.86, 0.24, d)))
            .blur_radius(px(1.5)),
    ]
}

/// Borderless recessed search-field shadows with a soft frost-cyan halo while focused.
pub(crate) fn recessed_input_shadows(pal: Palette, focused: bool) -> Vec<BoxShadow> {
    let mut shadows = recessed_bay_shadows(pal);
    if focused {
        let d = pal_darkness(pal);
        shadows.push(
            BoxShadow::new(px(0.0), px(0.0), pal.accent.alpha(lerp_f32(0.28, 0.42, d)))
                .blur_radius(px(9.0))
                .spread_radius(px(0.5)),
        );
        shadows.push(
            BoxShadow::new(px(0.0), px(0.0), pal.accent.alpha(lerp_f32(0.32, 0.48, d)))
                .blur_radius(px(1.5))
                .inset(),
        );
    }
    shadows
}

/// Protruding raised accent pill style shared by the sliding `ANALYZER / LIBRARY` tab thumb.
pub(crate) fn sliding_tab_thumb_style(pal: Palette) -> (Background, Vec<BoxShadow>) {
    let d = pal_darkness(pal);
    let sh = cool_shadow_base(d);
    let cyan_hi = mix_col(Hsla::white(), rgb(0xc8fbff).into(), d);
    let top = mix_col(
        mix_col(Hsla::white(), pal.accent, 0.08),
        mix_col(pal.btn_bg, pal.accent, 0.36),
        d,
    );
    let bot = mix_col(
        mix_col(pal.panel_alt, pal.accent, 0.20),
        mix_col(pal.panel, pal.accent_dim, 0.34),
        d,
    );
    let bg = linear_gradient(
        180.0,
        linear_color_stop(top, 0.0),
        linear_color_stop(bot, 1.0),
    );
    let shadows = vec![
        BoxShadow::new(px(0.0), px(2.0), sh.alpha(lerp_f32(0.16, 0.54, d)))
            .blur_radius(px(5.5))
            .spread_radius(px(-0.8)),
        BoxShadow::new(px(0.0), px(0.8), sh.alpha(lerp_f32(0.14, 0.60, d)))
            .blur_radius(px(1.8)),
        BoxShadow::new(px(0.0), px(0.0), pal.accent.alpha(lerp_f32(0.14, 0.26, d)))
            .blur_radius(px(8.0))
            .spread_radius(px(-1.8)),
        BoxShadow::new(px(0.0), px(1.2), cyan_hi.alpha(lerp_f32(0.95, 0.34, d)))
            .blur_radius(px(2.0))
            .inset(),
        BoxShadow::new(px(0.0), px(-1.2), sh.alpha(lerp_f32(0.10, 0.38, d)))
            .blur_radius(px(1.8))
            .inset(),
    ];
    (bg, shadows)
}

/// Formats a 0..100 software volume slider percentage into a clean dB readout (`"0.0 dB"`, `"-12.4 dB"`, `"-∞ dB"`).
pub(crate) fn format_volume_db(pct: f32) -> String {
    let db = crate::audio::engine::slider_to_db(pct);
    if !db.is_finite() {
        "-∞ dB".to_string()
    } else if db.abs() < 0.05 {
        "0.0 dB".to_string()
    } else {
        format!("{db:.1} dB")
    }
}

/// Geometry specification for a 3D recessed sliding segmented toggle
/// (shared by `ANALYZER | LIBRARY` in the header and `SPLIT | SPEC | LUFS` in the analyzer card).
#[derive(Clone, Copy)]
pub(crate) struct SegmentedToggleSpec {
    pub item_w: f32,
    pub item_h: f32,
    pub gap: f32,
    pub pad: f32,
    pub outer_r: f32,
    pub thumb_r: f32,
    pub font_size: f32,
}

type SegmentedToggleItem = (&'static str, &'static str, Box<dyn Fn(&mut Window, &mut App)>);

fn sliding_segmented_toggle_items(
    spec: SegmentedToggleSpec,
    slide_pos: f32,
    pal: Palette,
    items: Vec<SegmentedToggleItem>,
) -> impl IntoElement {
    let max_pos = items.len().saturating_sub(1) as f32;
    let slide = slide_pos.clamp(0.0, max_pos);
    let (thumb_bg, thumb_shadows) = sliding_tab_thumb_style(pal);
    let thumb_left = spec.pad + slide * (spec.item_w + spec.gap);

    let mut row = gpui_kit::component::h_flex()
        .relative()
        .items_center()
        .gap(px(spec.gap));
    for (idx, (id, lbl, on_click)) in items.into_iter().enumerate() {
        let weight = (1.0 - (slide - idx as f32).abs()).clamp(0.0, 1.0);
        let fg = mix_col(pal.muted, pal.accent, weight);
        let hover_fg = mix_col(pal.text, pal.accent, weight);
        row = row.child(
            div()
                .id(id)
                .w(px(spec.item_w))
                .h(px(spec.item_h))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .rounded(px(spec.thumb_r))
                .text_size(px(spec.font_size))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(fg)
                .hover(move |s| s.text_color(hover_fg))
                .on_click(move |_, win, app| on_click(win, app))
                .child(lbl),
        );
    }

    // Borderless recessed slot with tight concentric micro-gap (`outer_r - pad == thumb_r`)
    div()
        .relative()
        .p(px(spec.pad))
        .rounded(px(spec.outer_r))
        .bg(recessed_bay_bg(pal))
        .shadow(recessed_bay_shadows(pal))
        .child(
            div()
                .absolute()
                .top(px(spec.pad))
                .left(px(thumb_left))
                .w(px(spec.item_w))
                .h(px(spec.item_h))
                .rounded(px(spec.thumb_r))
                .bg(thumb_bg)
                .shadow(thumb_shadows),
        )
        .child(row)
}

/// Builds a 2-option recessed bay with a raised 3D frost-cyan sliding thumb (`0.0` .. `1.0`).
pub(crate) fn sliding_segmented_toggle(
    spec: SegmentedToggleSpec,
    slide_pos: f32,
    pal: Palette,
    left: (&'static str, &'static str, impl Fn(&mut Window, &mut App) + 'static),
    right: (&'static str, &'static str, impl Fn(&mut Window, &mut App) + 'static),
) -> impl IntoElement {
    sliding_segmented_toggle_items(
        spec,
        slide_pos,
        pal,
        vec![
            (left.0, left.1, Box::new(left.2)),
            (right.0, right.1, Box::new(right.2)),
        ],
    )
}

/// Builds a 3-option recessed bay with a raised 3D frost-cyan sliding thumb (`0.0` .. `2.0`).
pub(crate) fn sliding_segmented_toggle_3(
    spec: SegmentedToggleSpec,
    slide_pos: f32,
    pal: Palette,
    opt0: (&'static str, &'static str, impl Fn(&mut Window, &mut App) + 'static),
    opt1: (&'static str, &'static str, impl Fn(&mut Window, &mut App) + 'static),
    opt2: (&'static str, &'static str, impl Fn(&mut Window, &mut App) + 'static),
) -> impl IntoElement {
    sliding_segmented_toggle_items(
        spec,
        slide_pos,
        pal,
        vec![
            (opt0.0, opt0.1, Box::new(opt0.2)),
            (opt1.0, opt1.1, Box::new(opt1.2)),
            (opt2.0, opt2.1, Box::new(opt2.2)),
        ],
    )
}

/// Horizontal text anchor for canvas monospace instrument labels.
#[derive(Clone, Copy)]
pub(crate) enum MonoAlign {
    Left,
    Center,
    Right,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct MonoShapeKey {
    text: SharedString,
    size_bits: u32,
    weight: u16,
    color_rgba: u32,
    scale_bits: u32,
}

/// Shapes and paints a single monospace canvas label anchored at `(x, y)` (shared across
/// `SPEC`, `SPLIT` Polar Stereo Field, and `LUFS` canvas painters), reusing cached `ShapedLine`
/// instances across 60–240+ FPS frames via a bounded thread-local cache.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_mono_text(
    window: &mut Window,
    cx: &mut App,
    font: &Font,
    size_px: f32,
    color: Hsla,
    text: impl Into<SharedString>,
    x: f32,
    y: f32,
    align: MonoAlign,
) {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    const CACHE_CAP: usize = 256;
    thread_local! {
        static MONO_SHAPE_CACHE: RefCell<HashMap<MonoShapeKey, Rc<ShapedLine>>> =
            RefCell::new(HashMap::with_capacity(128));
    }

    let text: SharedString = text.into();
    let rgba = color.to_rgb();
    let color_rgba = (((rgba.r.clamp(0.0, 1.0) * 255.0).round() as u32) << 24)
        | (((rgba.g.clamp(0.0, 1.0) * 255.0).round() as u32) << 16)
        | (((rgba.b.clamp(0.0, 1.0) * 255.0).round() as u32) << 8)
        | ((rgba.a.clamp(0.0, 1.0) * 255.0).round() as u32);
    let key = MonoShapeKey {
        text: text.clone(),
        size_bits: size_px.to_bits(),
        weight: font.weight.0.round() as u16,
        color_rgba,
        scale_bits: window.scale_factor().to_bits(),
    };

    let shaped = MONO_SHAPE_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if let Some(hit) = map.get(&key) {
            return Rc::clone(hit);
        }
        if map.len() >= CACHE_CAP {
            map.clear();
        }
        let line = Rc::new(crate::fonts::shape_canvas_line(
            window, text, size_px, font, color,
        ));
        map.insert(key, Rc::clone(&line));
        line
    });

    let tw: f32 = shaped.width.into();
    let draw_x = match align {
        MonoAlign::Left => x,
        MonoAlign::Center => x - tw * 0.5,
        MonoAlign::Right => x - tw,
    };
    let _ = shaped.paint(
        point(px(draw_x), px(y)),
        px(size_px + 3.0),
        TextAlign::Left,
        None,
        window,
        cx,
    );
}

/// Paints a solid circular dot / jewel centered at `(cx, cy)` with radius `r`.
#[inline]
pub(crate) fn paint_circle(window: &mut Window, cx: f32, cy: f32, r: f32, color: Hsla) {
    window.paint_quad(PaintQuad {
        bounds: Bounds::new(
            point(px(cx - r), px(cy - r)),
            size(px(r * 2.0), px(r * 2.0)),
        ),
        corner_radii: Corners::all(px(r)),
        background: color.into(),
        border_widths: Edges::default(),
        border_color: transparent_black(),
        border_style: BorderStyle::Solid,
    });
}

/// Paints a frosted floating studio tooltip pill containing a pre-shaped canvas text line.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_hover_pill(
    window: &mut Window,
    cx: &mut App,
    shaped: &ShapedLine,
    pill_x: f32,
    pill_y: f32,
    pad_x: f32,
    pill_h: f32,
    radius: f32,
    text_y_off: f32,
    pal: Palette,
    d: f32,
) {
    let tw: f32 = shaped.width.into();
    let pill_w = tw + pad_x * 2.0;
    window.paint_quad(PaintQuad {
        bounds: Bounds::new(
            point(px(pill_x), px(pill_y)),
            size(px(pill_w), px(pill_h)),
        ),
        corner_radii: Corners::all(px(radius)),
        background: pal.panel.alpha(lerp_f32(0.95, 0.93, d)).into(),
        border_widths: Edges::all(px(1.0)),
        border_color: pal.accent.alpha(lerp_f32(0.42, 0.52, d)),
        border_style: BorderStyle::Solid,
    });
    let _ = shaped.paint(
        point(px(pill_x + pad_x), px(pill_y + text_y_off)),
        px(13.0),
        TextAlign::Left,
        None,
        window,
        cx,
    );
}

// ── Physical 3D Recessed Studio Bar Meters (shared by Polar Stereo Field & LUFS Telemetry) ──

/// Paints a sculpted 3D recessed instrument groove (bottom outer catchlight lip + concave shaded
/// track channel + crisp perimeter bevel + upper inner cast shadow).
fn paint_3d_meter_trough(
    window: &mut Window,
    pal: Palette,
    d: f32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) {
    let r = h * 0.5;
    let hi = ice_highlight_base(d);
    let sh = cool_shadow_base(d);

    // 1. Subtle lower outer catch-light rim so the groove reads as carved into the frosted surface
    window.paint_quad(PaintQuad {
        bounds: Bounds::new(point(px(x), px(y + 0.9)), size(px(w), px(h))),
        corner_radii: Corners::all(px(r)),
        background: hi.alpha(lerp_f32(0.84, 0.17, d)).into(),
        border_widths: Edges::default(),
        border_color: transparent_black(),
        border_style: BorderStyle::Solid,
    });

    // 2. Concave recessed channel body + crisp machined rim border
    let trough_top = mix_col(
        mix_col(pal.bg, pal.line, 0.52),
        mix_col(pal.bg, rgb(0x01050c).into(), 0.68),
        d,
    );
    let trough_bot = mix_col(
        mix_col(pal.panel_alt, pal.bg, 0.22),
        mix_col(pal.panel, pal.bg, 0.52),
        d,
    );
    let rim_col = mix_col(
        pal.line.alpha(0.88),
        mix_col(pal.btn_border, rgb(0x78cde2).into(), 0.20).alpha(0.55),
        d,
    );
    window.paint_quad(PaintQuad {
        bounds: Bounds::new(point(px(x), px(y)), size(px(w), px(h))),
        corner_radii: Corners::all(px(r)),
        background: linear_gradient(
            180.0,
            linear_color_stop(trough_top, 0.0),
            linear_color_stop(trough_bot, 1.0),
        ),
        border_widths: Edges::all(px(1.0)),
        border_color: rim_col,
        border_style: BorderStyle::Solid,
    });

    // 3. Soft inner overhead shadow cast along the top wall of the recessed trough
    if h >= 6.0 && w > 4.0 {
        window.paint_quad(PaintQuad {
            bounds: Bounds::new(
                point(px(x + 1.0), px(y + 1.0)),
                size(px((w - 2.0).max(0.0)), px((h * 0.34).max(1.5))),
            ),
            corner_radii: Corners::all(px(r * 0.65)),
            background: linear_gradient(
                180.0,
                linear_color_stop(sh.alpha(lerp_f32(0.18, 0.52, d)), 0.0),
                linear_color_stop(sh.alpha(0.0), 1.0),
            ),
            border_widths: Edges::default(),
            border_color: transparent_black(),
            border_style: BorderStyle::Solid,
        });
    }
}

/// Paints a domed 3D cylindrical enamel/glass capsule bar sitting inside a recessed groove.
fn paint_3d_meter_capsule(
    window: &mut Window,
    d: f32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    col_start: Hsla,
    col_end: Hsla,
) {
    if w <= 0.8 || h <= 1.0 {
        return;
    }
    let r = h * 0.48;
    let sh = cool_shadow_base(d);
    let hi = ice_highlight_base(d);

    // Subtle luminous aura in Dark mode so active meters feel backlit
    if d > 0.25 {
        window.paint_quad(PaintQuad {
            bounds: Bounds::new(
                point(px(x - 0.5), px(y - 0.5)),
                size(px(w + 1.0), px(h + 1.4)),
            ),
            corner_radii: Corners::all(px(r + 0.8)),
            background: col_end.alpha(0.18 * d).into(),
            border_widths: Edges::default(),
            border_color: transparent_black(),
            border_style: BorderStyle::Solid,
        });
    }

    // Contact shadow underneath capsule belly
    window.paint_quad(PaintQuad {
        bounds: Bounds::new(point(px(x), px(y + 0.8)), size(px(w), px(h))),
        corner_radii: Corners::all(px(r)),
        background: sh.alpha(lerp_f32(0.22, 0.55, d)).into(),
        border_widths: Edges::default(),
        border_color: transparent_black(),
        border_style: BorderStyle::Solid,
    });

    // Primary color body (horizontal gradient)
    let top_tint = mix_col(col_end, hi, lerp_f32(0.18, 0.24, d));
    let bot_shade = mix_col(col_start, sh, lerp_f32(0.22, 0.34, d));
    window.paint_quad(PaintQuad {
        bounds: Bounds::new(point(px(x), px(y)), size(px(w), px(h))),
        corner_radii: Corners::all(px(r)),
        background: linear_gradient(
            90.0,
            linear_color_stop(col_start, 0.0),
            linear_color_stop(col_end, 1.0),
        ),
        border_widths: Edges::default(),
        border_color: transparent_black(),
        border_style: BorderStyle::Solid,
    });

    // Vertical cylindrical shading overlay (bright upper curve -> shaded underside)
    window.paint_quad(PaintQuad {
        bounds: Bounds::new(point(px(x), px(y)), size(px(w), px(h))),
        corner_radii: Corners::all(px(r)),
        background: linear_gradient(
            180.0,
            linear_color_stop(top_tint.alpha(lerp_f32(0.38, 0.32, d)), 0.0),
            linear_color_stop(bot_shade.alpha(lerp_f32(0.32, 0.44, d)), 1.0),
        ),
        border_widths: Edges::default(),
        border_color: transparent_black(),
        border_style: BorderStyle::Solid,
    });

    // Crisp specular glass ridge highlight along top crest
    if w > 5.0 && h >= 4.0 {
        let inset_x = (h * 0.24).min(w * 0.25);
        let spec_h = (h * 0.28).clamp(1.2, 2.2);
        window.paint_quad(PaintQuad {
            bounds: Bounds::new(
                point(px(x + inset_x), px(y + 0.85)),
                size(px((w - inset_x * 2.0).max(1.0)), px(spec_h)),
            ),
            corner_radii: Corners::all(px(spec_h * 0.5)),
            background: hi.alpha(lerp_f32(0.56, 0.40, d)).into(),
            border_widths: Edges::default(),
            border_color: transparent_black(),
            border_style: BorderStyle::Solid,
        });
    }
}

/// Paints a sculpted 3D unipolar studio meter bar (`frac` in `0.0..=1.0`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_3d_unipolar_meter(
    window: &mut Window,
    pal: Palette,
    d: f32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    frac: f32,
    fill_start: Hsla,
    fill_end: Hsla,
) {
    paint_3d_meter_trough(window, pal, d, x, y, w, h);

    let inner_w = (w - 2.4).max(0.0);
    let inner_h = (h - 2.4).max(2.0);
    let f = if frac.is_finite() {
        frac.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if f > 0.004 && inner_w > 2.0 {
        let fw = (inner_w * f).max(inner_h * 0.78).min(inner_w);
        paint_3d_meter_capsule(
            window,
            d,
            x + 1.2,
            y + 1.2,
            fw,
            inner_h,
            fill_start,
            fill_end,
        );
    }
}

/// Paints a sculpted 3D center-zero bipolar studio meter bar (`value` in `-1.0..=+1.0`) with
/// engraved quarter/center ticks, domed luminous fill capsule, and a raised 3D indicator bead.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_3d_bipolar_meter(
    window: &mut Window,
    pal: Palette,
    d: f32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    value: f32,
    fill_col: Hsla,
    active: bool,
) {
    paint_3d_meter_trough(window, pal, d, x, y, w, h);

    let inner_x = x + 1.2;
    let inner_y = y + 1.2;
    let inner_w = (w - 2.4).max(2.0);
    let inner_h = (h - 2.4).max(2.0);
    let mid_x = inner_x + inner_w * 0.5;

    let tick_col = pal.muted.alpha(lerp_f32(0.38, 0.34, d));
    for frac in [0.25_f32, 0.50, 0.75] {
        let tx = (inner_x + inner_w * frac).round();
        let is_mid = (frac - 0.5).abs() < 0.01;
        let tw = if is_mid { 1.5 } else { 1.0 };
        window.paint_quad(fill(
            Bounds::new(
                point(px(tx - tw * 0.5), px(inner_y)),
                size(px(tw), px(inner_h)),
            ),
            if is_mid {
                pal.muted.alpha(lerp_f32(0.62, 0.58, d))
            } else {
                tick_col
            },
        ));
    }

    if active {
        let v = if value.is_finite() {
            value.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let cur_x = mid_x + v * (inner_w * 0.5);
        let fx0 = mid_x.min(cur_x);
        let fw = (cur_x - mid_x).abs();
        if fw > 0.8 {
            let start_c = fill_col.alpha(lerp_f32(0.72, 0.78, d));
            let end_c = fill_col.alpha(lerp_f32(0.95, 0.96, d));
            let (c0, c1) = if v >= 0.0 {
                (start_c, end_c)
            } else {
                (end_c, start_c)
            };
            paint_3d_meter_capsule(window, d, fx0, inner_y, fw, inner_h, c0, c1);
        }

        // Raised 3D machined indicator bead with drop shadow + top highlight
        let sh = cool_shadow_base(d);
        let hi = ice_highlight_base(d);
        let bead_w = 4.0_f32;
        let bead_h = inner_h + 2.0;
        let bx = (cur_x - bead_w * 0.5).clamp(inner_x, inner_x + inner_w - bead_w);
        let by = inner_y - 1.0;

        window.paint_quad(PaintQuad {
            bounds: Bounds::new(point(px(bx), px(by + 1.0)), size(px(bead_w), px(bead_h))),
            corner_radii: Corners::all(px(2.0)),
            background: sh.alpha(lerp_f32(0.28, 0.65, d)).into(),
            border_widths: Edges::default(),
            border_color: transparent_black(),
            border_style: BorderStyle::Solid,
        });

        let bead_top = mix_col(fill_col, hi, lerp_f32(0.45, 0.68, d));
        let bead_bot = mix_col(fill_col, sh, lerp_f32(0.18, 0.25, d));
        window.paint_quad(PaintQuad {
            bounds: Bounds::new(point(px(bx), px(by)), size(px(bead_w), px(bead_h))),
            corner_radii: Corners::all(px(2.0)),
            background: linear_gradient(
                180.0,
                linear_color_stop(bead_top, 0.0),
                linear_color_stop(bead_bot, 1.0),
            ),
            border_widths: Edges::all(px(0.6)),
            border_color: hi.alpha(lerp_f32(0.55, 0.42, d)),
            border_style: BorderStyle::Solid,
        });
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StudioKeyTone {
    /// Protruding brushed winter-slate (Dark) / satin glacier-ceramic (Light) keycap.
    Neutral,
    /// Depressed/seated neutral keycap while its dropdown menu is open.
    NeutralLatched,
    /// Protruding backlit frost-cyan hero transport / primary action key.
    Accent,
    /// Protruding backlit warm concert-amber playing / alert key.
    Amber,
}

/// Shared protruding 3D shadow stack for `Neutral`, `Accent`, and `Amber` keycaps
/// (overhead-left lighting: top-left lift rim + directional drop shadow + 2px extruded lower
/// skirt + optional backlit aura + convex inner top catchlight & bottom bevel).
fn protruding_key_shadows(
    d: f32,
    sh: Hsla,
    lift_col: Hsla,
    inset_hi_col: Hsla,
    glow_col: Option<Hsla>,
    hovered: bool,
) -> Vec<BoxShadow> {
    let lift_a = match (glow_col.is_some(), hovered) {
        (false, false) => lerp_f32(0.92, 0.085, d),
        (false, true) => lerp_f32(0.98, 0.13, d),
        (true, false) => lerp_f32(0.90, 0.12, d),
        (true, true) => lerp_f32(0.96, 0.18, d),
    };
    let cast_y = if hovered { 7.5 } else { 6.5 };
    let cast_blur = if hovered { 16.0 } else { 14.0 };
    let cast_spread = if hovered { -2.0 } else { -2.5 };
    let cast_a = if hovered {
        lerp_f32(0.21, 0.66, d)
    } else if glow_col.is_some() {
        lerp_f32(0.18, 0.62, d)
    } else {
        lerp_f32(0.18, 0.60, d)
    };
    let ground_y = if hovered { 3.5 } else { 3.0 };
    let ground_blur = if hovered { 5.5 } else { 5.0 };
    let ground_a = if hovered {
        lerp_f32(0.18, 0.72, d)
    } else if glow_col.is_some() {
        lerp_f32(0.16, 0.68, d)
    } else {
        lerp_f32(0.16, 0.66, d)
    };
    let skirt_y = if hovered { 2.2 } else { 2.0 };
    let skirt_a = if hovered {
        lerp_f32(0.19, 0.82, d)
    } else {
        lerp_f32(0.18, 0.78, d)
    };
    let hi_blur = if hovered { 2.6 } else { 2.4 };
    let hi_a = match (glow_col.is_some(), hovered) {
        (false, false) => lerp_f32(0.98, 0.24, d),
        (false, true) => lerp_f32(1.0, 0.32, d),
        (true, false) => lerp_f32(0.95, 0.36, d),
        (true, true) => lerp_f32(1.0, 0.46, d),
    };
    let bot_a = match (glow_col.is_some(), hovered) {
        (false, false) => lerp_f32(0.11, 0.38, d),
        (false, true) => lerp_f32(0.10, 0.36, d),
        (true, false) => lerp_f32(0.13, 0.42, d),
        (true, true) => lerp_f32(0.13, 0.40, d),
    };

    let mut out = Vec::with_capacity(7);
    out.push(
        BoxShadow::new(px(-1.5), px(-1.5), lift_col.alpha(lift_a))
            .blur_radius(px(if hovered { 5.0 } else { 4.5 })),
    );
    out.push(
        BoxShadow::new(px(1.5), px(cast_y), sh.alpha(cast_a))
            .blur_radius(px(cast_blur))
            .spread_radius(px(cast_spread)),
    );
    out.push(
        BoxShadow::new(px(0.5), px(ground_y), sh.alpha(ground_a))
            .blur_radius(px(ground_blur))
            .spread_radius(px(-0.5)),
    );
    out.push(BoxShadow::new(px(0.0), px(skirt_y), sh.alpha(skirt_a)).blur_radius(px(1.2)));
    if let Some(glow) = glow_col {
        out.push(
            BoxShadow::new(
                px(0.0),
                px(2.0),
                glow.alpha(if hovered {
                    lerp_f32(0.26, 0.40, d)
                } else {
                    lerp_f32(0.18, 0.30, d)
                }),
            )
            .blur_radius(px(if hovered { 16.0 } else { 14.0 }))
            .spread_radius(px(if hovered { -1.0 } else { -2.0 })),
        );
    }
    out.push(
        BoxShadow::new(px(0.0), px(1.5), inset_hi_col.alpha(hi_a))
            .blur_radius(px(hi_blur))
            .inset(),
    );
    out.push(
        BoxShadow::new(px(0.0), px(-1.8), sh.alpha(bot_a))
            .blur_radius(px(2.2))
            .inset(),
    );
    out
}

/// Shared depressed-cavity shadow stack when a protruding keycap is clicked (`.active`).
fn depressed_key_shadows(d: f32, sh: Hsla, bottom_hi: Hsla, accented: bool) -> Vec<BoxShadow> {
    vec![
        BoxShadow::new(px(0.0), px(0.5), sh.alpha(lerp_f32(0.12, 0.45, d))).blur_radius(px(1.5)),
        BoxShadow::new(
            px(0.0),
            px(2.2),
            sh.alpha(if accented {
                lerp_f32(0.24, 0.68, d)
            } else {
                lerp_f32(0.22, 0.66, d)
            }),
        )
        .blur_radius(px(5.0))
        .inset(),
        BoxShadow::new(
            px(0.0),
            px(-1.0),
            bottom_hi.alpha(if accented {
                lerp_f32(0.60, 0.20, d)
            } else {
                lerp_f32(0.70, 0.12, d)
            }),
        )
        .blur_radius(px(if accented { 2.0 } else { 1.8 }))
        .inset(),
    ]
}

/// Builds a **borderless, physically protruding 3D tactile keycap** designed to sit directly on
/// the smooth frosted-glass panel (no sunken moat/trench around it).
pub(crate) fn studio_key(
    id: impl Into<ElementId>,
    tone: StudioKeyTone,
    pal: Palette,
) -> Stateful<Div> {
    let d = pal_darkness(pal);
    let sh = cool_shadow_base(d);
    let hi = ice_highlight_base(d);
    let warm_hi = mix_col(Hsla::white(), rgb(0xffe6b3).into(), d);
    let cyan_hi = mix_col(Hsla::white(), rgb(0xc8fbff).into(), d);
    let top_left_lift = mix_col(Hsla::white(), rgb(0x9cecff).into(), d);

    let (
        rest_top,
        rest_bot,
        rest_shadows,
        hov_top,
        hov_bot,
        hov_shadows,
        act_top,
        act_bot,
        act_shadows,
    ) = match tone {
        StudioKeyTone::Neutral => (
            mix_col(
                Hsla::white(),
                mix_col(pal.btn_bg, rgb(0x96cef5).into(), 0.27),
                d,
            ),
            mix_col(
                mix_col(pal.panel_alt, pal.bg, 0.26),
                mix_col(pal.btn_bg, rgb(0x0c1a2c).into(), 0.14),
                d,
            ),
            protruding_key_shadows(d, sh, top_left_lift, hi, None, false),
            mix_col(
                Hsla::white(),
                mix_col(pal.btn_hover, rgb(0xa8defa).into(), 0.28),
                d,
            ),
            mix_col(
                mix_col(Hsla::white(), pal.accent, 0.06),
                mix_col(pal.btn_hover, rgb(0x102238).into(), 0.10),
                d,
            ),
            protruding_key_shadows(d, sh, top_left_lift, hi, None, true),
            mix_col(
                mix_col(pal.panel_alt, pal.line, 0.30),
                mix_col(pal.panel, pal.btn_bg, 0.35),
                d,
            ),
            mix_col(
                mix_col(pal.panel, pal.panel_alt, 0.40),
                mix_col(pal.btn_bg, pal.panel, 0.40),
                d,
            ),
            depressed_key_shadows(d, sh, hi, false),
        ),
        StudioKeyTone::NeutralLatched => {
            let r_top = mix_col(
                mix_col(pal.panel_alt, pal.accent, 0.10),
                mix_col(pal.panel, pal.btn_hover, 0.42),
                d,
            );
            let r_bot = mix_col(
                mix_col(Hsla::white(), pal.accent, 0.08),
                mix_col(pal.btn_bg, pal.accent_dim, 0.20),
                d,
            );
            let r_sh = vec![
                BoxShadow::new(px(0.0), px(0.0), pal.accent.alpha(lerp_f32(0.16, 0.26, d)))
                    .blur_radius(px(10.0))
                    .spread_radius(px(-2.0)),
                BoxShadow::new(px(0.0), px(1.0), sh.alpha(lerp_f32(0.12, 0.45, d)))
                    .blur_radius(px(2.5)),
                BoxShadow::new(px(0.0), px(2.0), sh.alpha(lerp_f32(0.18, 0.56, d)))
                    .blur_radius(px(4.5))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.0), cyan_hi.alpha(lerp_f32(0.72, 0.22, d)))
                    .blur_radius(px(2.0))
                    .inset(),
            ];
            (
                r_top,
                r_bot,
                r_sh.clone(),
                mix_col(r_top, pal.accent, 0.06),
                mix_col(r_bot, pal.accent, 0.06),
                r_sh,
                mix_col(r_top, sh, 0.08),
                mix_col(r_bot, sh, 0.06),
                vec![
                    BoxShadow::new(px(0.0), px(2.4), sh.alpha(lerp_f32(0.24, 0.68, d)))
                        .blur_radius(px(5.0))
                        .inset(),
                    BoxShadow::new(px(0.0), px(-1.0), cyan_hi.alpha(lerp_f32(0.60, 0.16, d)))
                        .blur_radius(px(1.8))
                        .inset(),
                ],
            )
        }
        StudioKeyTone::Accent => (
            mix_col(
                mix_col(Hsla::white(), pal.accent, 0.08),
                mix_col(pal.btn_bg, pal.accent, 0.38),
                d,
            ),
            mix_col(
                mix_col(pal.panel_alt, pal.accent, 0.22),
                mix_col(pal.panel, pal.accent_dim, 0.36),
                d,
            ),
            protruding_key_shadows(d, sh, cyan_hi, cyan_hi, Some(pal.accent), false),
            mix_col(
                mix_col(Hsla::white(), pal.accent, 0.12),
                mix_col(pal.btn_hover, pal.accent, 0.45),
                d,
            ),
            mix_col(
                mix_col(pal.panel_alt, pal.accent, 0.28),
                mix_col(pal.panel, pal.accent_dim, 0.44),
                d,
            ),
            protruding_key_shadows(d, sh, cyan_hi, cyan_hi, Some(pal.accent), true),
            mix_col(
                mix_col(pal.panel_alt, pal.accent, 0.26),
                mix_col(pal.bg, pal.accent_dim, 0.30),
                d,
            ),
            mix_col(
                mix_col(pal.panel, pal.accent, 0.18),
                mix_col(pal.panel, pal.accent_dim, 0.36),
                d,
            ),
            depressed_key_shadows(d, sh, cyan_hi, true),
        ),
        StudioKeyTone::Amber => (
            mix_col(
                mix_col(Hsla::white(), pal.amber, 0.09),
                mix_col(pal.btn_bg, pal.amber, 0.35),
                d,
            ),
            mix_col(
                mix_col(pal.panel_alt, pal.amber, 0.22),
                mix_col(pal.panel, pal.amber, 0.20),
                d,
            ),
            protruding_key_shadows(d, sh, warm_hi, warm_hi, Some(pal.amber), false),
            mix_col(
                mix_col(Hsla::white(), pal.amber, 0.14),
                mix_col(pal.btn_hover, pal.amber, 0.42),
                d,
            ),
            mix_col(
                mix_col(pal.panel_alt, pal.amber, 0.28),
                mix_col(pal.panel, pal.amber, 0.26),
                d,
            ),
            protruding_key_shadows(d, sh, warm_hi, warm_hi, Some(pal.amber), true),
            mix_col(
                mix_col(pal.panel_alt, pal.amber, 0.26),
                mix_col(pal.bg, pal.amber, 0.22),
                d,
            ),
            mix_col(
                mix_col(pal.panel, pal.amber, 0.18),
                mix_col(pal.panel, pal.amber, 0.24),
                d,
            ),
            depressed_key_shadows(d, sh, warm_hi, true),
        ),
    };

    let rest_bg = linear_gradient(
        180.0,
        linear_color_stop(rest_top, 0.0),
        linear_color_stop(rest_bot, 1.0),
    );
    let hov_bg = linear_gradient(
        180.0,
        linear_color_stop(hov_top, 0.0),
        linear_color_stop(hov_bot, 1.0),
    );
    let act_bg = linear_gradient(
        180.0,
        linear_color_stop(act_top, 0.0),
        linear_color_stop(act_bot, 1.0),
    );

    div()
        .id(id)
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .rounded(px(6.5))
        .bg(rest_bg)
        .shadow(rest_shadows)
        .hover(move |s| s.bg(hov_bg).shadow(hov_shadows))
        .active(move |s| s.bg(act_bg).shadow(act_shadows))
}

/// `Selectable` wrapper allowing any borderless `studio_key` to act as a `Popover` trigger
/// while reacting cleanly to the popover's live open/closed state.
#[derive(IntoElement)]
pub(crate) struct StudioPopoverTrigger {
    open: bool,
    render: Box<dyn FnOnce(bool) -> AnyElement>,
}

impl StudioPopoverTrigger {
    pub(crate) fn new<E: IntoElement + 'static>(f: impl FnOnce(bool) -> E + 'static) -> Self {
        Self {
            open: false,
            render: Box::new(move |is_open| f(is_open).into_any_element()),
        }
    }
}

impl Selectable for StudioPopoverTrigger {
    fn selected(mut self, selected: bool) -> Self {
        self.open = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.open
    }
}

impl RenderOnce for StudioPopoverTrigger {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        (self.render)(self.open)
    }
}

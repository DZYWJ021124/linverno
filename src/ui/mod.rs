mod analyzer;
mod library;
mod titlebar;

use gpui_kit::component::Selectable;
use gpui_kit::*;

use crate::theme::{Palette, lerp_color};

#[inline]
pub(crate) fn mix_col(a: Hsla, b: Hsla, t: f32) -> Hsla {
    lerp_color(a, b, t)
}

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
    let d = pal_darkness(pal);
    let top = glacial_card_top_color(pal, base_alpha);
    let bot = mix_col(pal.panel, pal.bg, lerp_f32(0.14, 0.14, d)).alpha(base_alpha);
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
        mix_col(pal.bg, pal.line, 0.22),
        mix_col(pal.bg, rgb(0x040b14).into(), 0.32),
        d,
    )
    .alpha(lerp_f32(0.86, 0.90, d));
    let bot = mix_col(
        mix_col(pal.bg, pal.panel, 0.52),
        mix_col(pal.bg, pal.panel, 0.28),
        d,
    )
    .alpha(lerp_f32(0.82, 0.86, d));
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
        BoxShadow::new(px(0.0), px(1.8), sh.alpha(lerp_f32(0.14, 0.56, d)))
            .blur_radius(px(4.5))
            .inset(),
        BoxShadow::new(px(0.0), px(0.0), sh.alpha(lerp_f32(0.07, 0.30, d)))
            .blur_radius(px(2.5))
            .inset(),
        BoxShadow::new(px(0.0), px(1.0), hi.alpha(lerp_f32(0.82, 0.09, d)))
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
        BoxShadow::new(px(0.0), px(3.0), sh.alpha(lerp_f32(0.16, 0.54, d)))
            .blur_radius(px(7.0))
            .spread_radius(px(-1.0)),
        BoxShadow::new(px(0.0), px(1.0), sh.alpha(lerp_f32(0.14, 0.62, d)))
            .blur_radius(px(2.0)),
        BoxShadow::new(px(0.0), px(0.0), pal.accent.alpha(lerp_f32(0.15, 0.28, d)))
            .blur_radius(px(10.0))
            .spread_radius(px(-2.0)),
        BoxShadow::new(px(0.0), px(1.2), cyan_hi.alpha(lerp_f32(0.95, 0.34, d)))
            .blur_radius(px(2.2))
            .inset(),
        BoxShadow::new(px(0.0), px(-1.2), sh.alpha(lerp_f32(0.10, 0.38, d)))
            .blur_radius(px(2.0))
            .inset(),
    ];
    (bg, shadows)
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

/// Builds a **borderless, physically protruding 3D tactile keycap** designed to sit directly on
/// the smooth frosted-glass panel (no sunken moat/trench around it).
///
/// Protrusion optics (overhead-left lighting):
/// - Upper-left soft lift highlight separating the raised top edge from the card below
/// - Crisp 2.5px extruded keycap skirt shadow directly underneath the lower edge
/// - Soft directional cast drop shadow falling down-right onto the frosted glass surface
/// - Convex top-to-bottom surface gradient + soft inner top catchlight & bottom edge bevel
/// - On mouse press (`.active`), the extruded skirt & outer cast shadows collapse cleanly into
///   a soft depressed cavity shadow for real mechanical key travel.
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
        StudioKeyTone::Neutral => {
            let r_top = mix_col(
                Hsla::white(),
                mix_col(pal.btn_bg, rgb(0x96cef5).into(), 0.27),
                d,
            );
            let r_bot = mix_col(
                mix_col(pal.panel_alt, pal.bg, 0.26),
                mix_col(pal.btn_bg, rgb(0x0c1a2c).into(), 0.14),
                d,
            );
            let r_sh = vec![
                // Upper-left soft rim lift (elevates keycap visibly off the frosted panel)
                BoxShadow::new(
                    px(-1.5),
                    px(-1.5),
                    top_left_lift.alpha(lerp_f32(0.92, 0.085, d)),
                )
                .blur_radius(px(4.5)),
                // Directional cast drop shadow falling onto the frosted glass card
                BoxShadow::new(px(1.5), px(6.5), sh.alpha(lerp_f32(0.18, 0.60, d)))
                    .blur_radius(px(14.0))
                    .spread_radius(px(-2.5)),
                // Tight grounding shadow right under the extruded keycap skirt
                BoxShadow::new(px(0.5), px(3.0), sh.alpha(lerp_f32(0.16, 0.66, d)))
                    .blur_radius(px(5.0))
                    .spread_radius(px(-0.5)),
                // Physical 2px extruded lower keycap thickness edge
                BoxShadow::new(px(0.0), px(2.0), sh.alpha(lerp_f32(0.18, 0.78, d)))
                    .blur_radius(px(1.2)),
                // Convex upper-edge overhead light catchlight
                BoxShadow::new(px(0.0), px(1.5), hi.alpha(lerp_f32(0.98, 0.24, d)))
                    .blur_radius(px(2.4))
                    .inset(),
                // Subtle lower bevel shading inside the keycap face
                BoxShadow::new(px(0.0), px(-1.8), sh.alpha(lerp_f32(0.11, 0.38, d)))
                    .blur_radius(px(2.2))
                    .inset(),
            ];

            let h_top = mix_col(
                Hsla::white(),
                mix_col(pal.btn_hover, rgb(0xa8defa).into(), 0.28),
                d,
            );
            let h_bot = mix_col(
                mix_col(Hsla::white(), pal.accent, 0.06),
                mix_col(pal.btn_hover, rgb(0x102238).into(), 0.10),
                d,
            );
            let h_sh = vec![
                BoxShadow::new(
                    px(-1.5),
                    px(-1.5),
                    top_left_lift.alpha(lerp_f32(0.98, 0.13, d)),
                )
                .blur_radius(px(5.0)),
                BoxShadow::new(px(1.5), px(7.5), sh.alpha(lerp_f32(0.21, 0.66, d)))
                    .blur_radius(px(16.0))
                    .spread_radius(px(-2.0)),
                BoxShadow::new(px(0.5), px(3.5), sh.alpha(lerp_f32(0.18, 0.72, d)))
                    .blur_radius(px(5.5))
                    .spread_radius(px(-0.5)),
                BoxShadow::new(px(0.0), px(2.2), sh.alpha(lerp_f32(0.19, 0.82, d)))
                    .blur_radius(px(1.2)),
                BoxShadow::new(px(0.0), px(1.5), hi.alpha(lerp_f32(1.0, 0.32, d)))
                    .blur_radius(px(2.6))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.8), sh.alpha(lerp_f32(0.10, 0.36, d)))
                    .blur_radius(px(2.2))
                    .inset(),
            ];

            let a_top = mix_col(
                mix_col(pal.panel_alt, pal.line, 0.30),
                mix_col(pal.panel, pal.btn_bg, 0.35),
                d,
            );
            let a_bot = mix_col(
                mix_col(pal.panel, pal.panel_alt, 0.40),
                mix_col(pal.btn_bg, pal.panel, 0.40),
                d,
            );
            let a_sh = vec![
                BoxShadow::new(px(0.0), px(0.5), sh.alpha(lerp_f32(0.12, 0.45, d)))
                    .blur_radius(px(1.5)),
                BoxShadow::new(px(0.0), px(2.2), sh.alpha(lerp_f32(0.22, 0.66, d)))
                    .blur_radius(px(5.0))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.0), hi.alpha(lerp_f32(0.70, 0.12, d)))
                    .blur_radius(px(1.8))
                    .inset(),
            ];

            (r_top, r_bot, r_sh, h_top, h_bot, h_sh, a_top, a_bot, a_sh)
        }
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

            let h_top = mix_col(r_top, pal.accent, 0.06);
            let h_bot = mix_col(r_bot, pal.accent, 0.06);
            let h_sh = r_sh.clone();
            let a_top = mix_col(r_top, sh, 0.08);
            let a_bot = mix_col(r_bot, sh, 0.06);
            let a_sh = vec![
                BoxShadow::new(px(0.0), px(2.4), sh.alpha(lerp_f32(0.24, 0.68, d)))
                    .blur_radius(px(5.0))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.0), cyan_hi.alpha(lerp_f32(0.60, 0.16, d)))
                    .blur_radius(px(1.8))
                    .inset(),
            ];

            (r_top, r_bot, r_sh, h_top, h_bot, h_sh, a_top, a_bot, a_sh)
        }
        StudioKeyTone::Accent => {
            let r_top = mix_col(
                mix_col(Hsla::white(), pal.accent, 0.08),
                mix_col(pal.btn_bg, pal.accent, 0.38),
                d,
            );
            let r_bot = mix_col(
                mix_col(pal.panel_alt, pal.accent, 0.22),
                mix_col(pal.panel, pal.accent_dim, 0.36),
                d,
            );
            let r_sh = vec![
                BoxShadow::new(
                    px(-1.5),
                    px(-1.5),
                    cyan_hi.alpha(lerp_f32(0.90, 0.12, d)),
                )
                .blur_radius(px(4.5)),
                BoxShadow::new(px(1.5), px(6.5), sh.alpha(lerp_f32(0.18, 0.62, d)))
                    .blur_radius(px(14.0))
                    .spread_radius(px(-2.5)),
                BoxShadow::new(px(0.5), px(3.0), sh.alpha(lerp_f32(0.16, 0.68, d)))
                    .blur_radius(px(5.0))
                    .spread_radius(px(-0.5)),
                BoxShadow::new(px(0.0), px(2.0), sh.alpha(lerp_f32(0.18, 0.78, d)))
                    .blur_radius(px(1.2)),
                BoxShadow::new(px(0.0), px(2.0), pal.accent.alpha(lerp_f32(0.18, 0.30, d)))
                    .blur_radius(px(14.0))
                    .spread_radius(px(-2.0)),
                BoxShadow::new(px(0.0), px(1.5), cyan_hi.alpha(lerp_f32(0.95, 0.36, d)))
                    .blur_radius(px(2.4))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.8), sh.alpha(lerp_f32(0.13, 0.42, d)))
                    .blur_radius(px(2.2))
                    .inset(),
            ];

            let h_top = mix_col(
                mix_col(Hsla::white(), pal.accent, 0.12),
                mix_col(pal.btn_hover, pal.accent, 0.45),
                d,
            );
            let h_bot = mix_col(
                mix_col(pal.panel_alt, pal.accent, 0.28),
                mix_col(pal.panel, pal.accent_dim, 0.44),
                d,
            );
            let h_sh = vec![
                BoxShadow::new(
                    px(-1.5),
                    px(-1.5),
                    cyan_hi.alpha(lerp_f32(0.96, 0.18, d)),
                )
                .blur_radius(px(5.0)),
                BoxShadow::new(px(1.5), px(7.5), sh.alpha(lerp_f32(0.21, 0.66, d)))
                    .blur_radius(px(16.0))
                    .spread_radius(px(-2.0)),
                BoxShadow::new(px(0.5), px(3.5), sh.alpha(lerp_f32(0.18, 0.72, d)))
                    .blur_radius(px(5.5))
                    .spread_radius(px(-0.5)),
                BoxShadow::new(px(0.0), px(2.2), sh.alpha(lerp_f32(0.19, 0.82, d)))
                    .blur_radius(px(1.2)),
                BoxShadow::new(px(0.0), px(2.0), pal.accent.alpha(lerp_f32(0.26, 0.40, d)))
                    .blur_radius(px(16.0))
                    .spread_radius(px(-1.0)),
                BoxShadow::new(px(0.0), px(1.5), cyan_hi.alpha(lerp_f32(1.0, 0.46, d)))
                    .blur_radius(px(2.6))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.8), sh.alpha(lerp_f32(0.13, 0.40, d)))
                    .blur_radius(px(2.2))
                    .inset(),
            ];

            let a_top = mix_col(
                mix_col(pal.panel_alt, pal.accent, 0.26),
                mix_col(pal.bg, pal.accent_dim, 0.30),
                d,
            );
            let a_bot = mix_col(
                mix_col(pal.panel, pal.accent, 0.18),
                mix_col(pal.panel, pal.accent_dim, 0.36),
                d,
            );
            let a_sh = vec![
                BoxShadow::new(px(0.0), px(0.5), sh.alpha(lerp_f32(0.12, 0.45, d)))
                    .blur_radius(px(1.5)),
                BoxShadow::new(px(0.0), px(2.2), sh.alpha(lerp_f32(0.24, 0.68, d)))
                    .blur_radius(px(5.0))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.0), cyan_hi.alpha(lerp_f32(0.60, 0.20, d)))
                    .blur_radius(px(2.0))
                    .inset(),
            ];

            (r_top, r_bot, r_sh, h_top, h_bot, h_sh, a_top, a_bot, a_sh)
        }
        StudioKeyTone::Amber => {
            let r_top = mix_col(
                mix_col(Hsla::white(), pal.amber, 0.09),
                mix_col(pal.btn_bg, pal.amber, 0.35),
                d,
            );
            let r_bot = mix_col(
                mix_col(pal.panel_alt, pal.amber, 0.22),
                mix_col(pal.panel, pal.amber, 0.20),
                d,
            );
            let r_sh = vec![
                BoxShadow::new(
                    px(-1.5),
                    px(-1.5),
                    warm_hi.alpha(lerp_f32(0.90, 0.12, d)),
                )
                .blur_radius(px(4.5)),
                BoxShadow::new(px(1.5), px(6.5), sh.alpha(lerp_f32(0.18, 0.62, d)))
                    .blur_radius(px(14.0))
                    .spread_radius(px(-2.5)),
                BoxShadow::new(px(0.5), px(3.0), sh.alpha(lerp_f32(0.16, 0.68, d)))
                    .blur_radius(px(5.0))
                    .spread_radius(px(-0.5)),
                BoxShadow::new(px(0.0), px(2.0), sh.alpha(lerp_f32(0.18, 0.78, d)))
                    .blur_radius(px(1.2)),
                BoxShadow::new(px(0.0), px(2.0), pal.amber.alpha(lerp_f32(0.18, 0.30, d)))
                    .blur_radius(px(14.0))
                    .spread_radius(px(-2.0)),
                BoxShadow::new(px(0.0), px(1.5), warm_hi.alpha(lerp_f32(0.95, 0.36, d)))
                    .blur_radius(px(2.4))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.8), sh.alpha(lerp_f32(0.13, 0.42, d)))
                    .blur_radius(px(2.2))
                    .inset(),
            ];

            let h_top = mix_col(
                mix_col(Hsla::white(), pal.amber, 0.14),
                mix_col(pal.btn_hover, pal.amber, 0.42),
                d,
            );
            let h_bot = mix_col(
                mix_col(pal.panel_alt, pal.amber, 0.28),
                mix_col(pal.panel, pal.amber, 0.26),
                d,
            );
            let h_sh = vec![
                BoxShadow::new(
                    px(-1.5),
                    px(-1.5),
                    warm_hi.alpha(lerp_f32(0.96, 0.18, d)),
                )
                .blur_radius(px(5.0)),
                BoxShadow::new(px(1.5), px(7.5), sh.alpha(lerp_f32(0.21, 0.66, d)))
                    .blur_radius(px(16.0))
                    .spread_radius(px(-2.0)),
                BoxShadow::new(px(0.5), px(3.5), sh.alpha(lerp_f32(0.18, 0.72, d)))
                    .blur_radius(px(5.5))
                    .spread_radius(px(-0.5)),
                BoxShadow::new(px(0.0), px(2.2), sh.alpha(lerp_f32(0.19, 0.82, d)))
                    .blur_radius(px(1.2)),
                BoxShadow::new(px(0.0), px(2.0), pal.amber.alpha(lerp_f32(0.26, 0.40, d)))
                    .blur_radius(px(16.0))
                    .spread_radius(px(-1.0)),
                BoxShadow::new(px(0.0), px(1.5), warm_hi.alpha(lerp_f32(1.0, 0.46, d)))
                    .blur_radius(px(2.6))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.8), sh.alpha(lerp_f32(0.13, 0.40, d)))
                    .blur_radius(px(2.2))
                    .inset(),
            ];

            let a_top = mix_col(
                mix_col(pal.panel_alt, pal.amber, 0.26),
                mix_col(pal.bg, pal.amber, 0.22),
                d,
            );
            let a_bot = mix_col(
                mix_col(pal.panel, pal.amber, 0.18),
                mix_col(pal.panel, pal.amber, 0.24),
                d,
            );
            let a_sh = vec![
                BoxShadow::new(px(0.0), px(0.5), sh.alpha(lerp_f32(0.12, 0.45, d)))
                    .blur_radius(px(1.5)),
                BoxShadow::new(px(0.0), px(2.2), sh.alpha(lerp_f32(0.24, 0.68, d)))
                    .blur_radius(px(5.0))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.0), warm_hi.alpha(lerp_f32(0.60, 0.20, d)))
                    .blur_radius(px(2.0))
                    .inset(),
            ];

            (r_top, r_bot, r_sh, h_top, h_bot, h_sh, a_top, a_bot, a_sh)
        }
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

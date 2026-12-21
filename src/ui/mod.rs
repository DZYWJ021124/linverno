mod analyzer;
mod library;
mod titlebar;

use gpui_kit::component::Selectable;
use gpui_kit::*;

use crate::theme::Palette;

#[inline]
pub(crate) fn mix_col(a: Hsla, b: Hsla, t: f32) -> Hsla {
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
    mix_col(rgb(0x0c223a).into(), rgb(0x01060d).into(), d)
}

#[inline]
pub(crate) fn ice_highlight_base(d: f32) -> Hsla {
    mix_col(Hsla::white(), rgb(0xd4f7ff).into(), d)
}

/// Translucent glacial frosted-glass card fill with subtle top-to-bottom frost sheen.
pub(crate) fn glacial_card_bg(pal: Palette, base_alpha: f32) -> Background {
    let d = pal_darkness(pal);
    let ice = ice_highlight_base(d);
    let top = mix_col(pal.panel, ice, lerp_f32(0.46, 0.06, d)).alpha((base_alpha + 0.04).min(0.95));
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

/// Borderless recessed chassis cavity fill (for transport bay, waveform window, tab switch).
pub(crate) fn recessed_bay_bg(pal: Palette) -> Background {
    let d = pal_darkness(pal);
    let top = mix_col(
        mix_col(pal.bg, pal.line, 0.32),
        mix_col(pal.bg, rgb(0x040b14).into(), 0.35),
        d,
    )
    .alpha(lerp_f32(0.90, 0.92, d));
    let bot = mix_col(
        mix_col(pal.bg, pal.panel, 0.38),
        mix_col(pal.bg, pal.panel, 0.25),
        d,
    )
    .alpha(lerp_f32(0.86, 0.88, d));
    linear_gradient(
        180.0,
        linear_color_stop(top, 0.0),
        linear_color_stop(bot, 1.0),
    )
}

/// Borderless sunken cavity shadows + soft lower catchlight lip (zero drawn border lines).
pub(crate) fn recessed_bay_shadows(pal: Palette) -> Vec<BoxShadow> {
    let d = pal_darkness(pal);
    let sh = cool_shadow_base(d);
    let hi = ice_highlight_base(d);
    vec![
        // Deep top cavity inset shadow
        BoxShadow::new(px(0.0), px(2.0), sh.alpha(lerp_f32(0.18, 0.64, d)))
            .blur_radius(px(5.5))
            .inset(),
        // Soft all-around inner ambient occlusion
        BoxShadow::new(px(0.0), px(0.0), sh.alpha(lerp_f32(0.10, 0.38, d)))
            .blur_radius(px(3.0))
            .inset(),
        // Soft exterior bottom rim catchlight
        BoxShadow::new(px(0.0), px(1.0), hi.alpha(lerp_f32(0.82, 0.08, d)))
            .blur_radius(px(1.5)),
    ]
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StudioKeyTone {
    /// Machined brushed winter-slate (Dark) / satin glacier-silver (Light).
    Neutral,
    /// Gently seated neutral keycap (e.g. while its dropdown menu is open).
    NeutralLatched,
    /// Backlit frost-cyan hero transport / active tab key.
    Accent,
    /// Backlit warm concert-amber playing / alert key.
    Amber,
    /// Physically latched-down amber hardware switch (e.g. HOLD ON).
    AmberLatched,
}

/// Builds a **borderless**, pure shadow-sculpted 3D tactile hardware keycap.
/// Zero `.border_1()` strokes — physical volume, bevel light roll-off, hover lift, and mechanical
/// pressed depression are conveyed purely through layered GPU shadows and surface gradients.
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
                mix_col(pal.btn_bg, rgb(0x88bfe8).into(), 0.21),
                d,
            );
            let r_bot = mix_col(
                mix_col(pal.panel, pal.panel_alt, 0.55),
                mix_col(pal.btn_bg, rgb(0x060f1b).into(), 0.22),
                d,
            );
            let r_sh = vec![
                // Soft wide elevation drop shadow
                BoxShadow::new(px(0.0), px(3.5), sh.alpha(lerp_f32(0.17, 0.58, d)))
                    .blur_radius(px(8.5))
                    .spread_radius(px(-1.5)),
                // Tight grounding contact shadow (defines silhouette without a border stroke)
                BoxShadow::new(px(0.0), px(1.0), sh.alpha(lerp_f32(0.16, 0.68, d)))
                    .blur_radius(px(2.5)),
                // Softly diffused top bevel light roll-off
                BoxShadow::new(px(0.0), px(1.0), hi.alpha(lerp_f32(0.92, 0.17, d)))
                    .blur_radius(px(2.0))
                    .inset(),
                // Soft lower edge depth
                BoxShadow::new(px(0.0), px(-1.2), sh.alpha(lerp_f32(0.09, 0.36, d)))
                    .blur_radius(px(2.0))
                    .inset(),
            ];

            let h_top = mix_col(
                Hsla::white(),
                mix_col(pal.btn_hover, rgb(0x9ed6f8).into(), 0.22),
                d,
            );
            let h_bot = mix_col(
                mix_col(Hsla::white(), pal.accent, 0.05),
                mix_col(pal.btn_hover, rgb(0x0a1728).into(), 0.16),
                d,
            );
            let h_sh = vec![
                BoxShadow::new(px(0.0), px(4.5), sh.alpha(lerp_f32(0.20, 0.64, d)))
                    .blur_radius(px(10.5))
                    .spread_radius(px(-1.5)),
                BoxShadow::new(px(0.0), px(1.2), sh.alpha(lerp_f32(0.18, 0.72, d)))
                    .blur_radius(px(2.8)),
                BoxShadow::new(px(0.0), px(1.0), hi.alpha(lerp_f32(0.98, 0.25, d)))
                    .blur_radius(px(2.2))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.2), sh.alpha(lerp_f32(0.09, 0.34, d)))
                    .blur_radius(px(2.0))
                    .inset(),
            ];

            let a_top = mix_col(
                mix_col(pal.panel_alt, pal.line, 0.34),
                mix_col(pal.bg, pal.btn_bg, 0.42),
                d,
            );
            let a_bot = mix_col(
                mix_col(pal.panel, pal.panel_alt, 0.48),
                mix_col(pal.btn_bg, pal.panel, 0.32),
                d,
            );
            let a_sh = vec![
                BoxShadow::new(px(0.0), px(2.2), sh.alpha(lerp_f32(0.24, 0.68, d)))
                    .blur_radius(px(5.0))
                    .inset(),
                BoxShadow::new(px(0.0), px(0.5), sh.alpha(lerp_f32(0.14, 0.45, d)))
                    .blur_radius(px(1.5))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.0), hi.alpha(lerp_f32(0.65, 0.10, d)))
                    .blur_radius(px(1.8))
                    .inset(),
            ];

            (r_top, r_bot, r_sh, h_top, h_bot, h_sh, a_top, a_bot, a_sh)
        }
        StudioKeyTone::NeutralLatched => {
            let r_top = mix_col(
                mix_col(pal.panel_alt, pal.accent, 0.08),
                mix_col(pal.bg, pal.btn_hover, 0.52),
                d,
            );
            let r_bot = mix_col(
                mix_col(Hsla::white(), pal.accent, 0.06),
                mix_col(pal.btn_bg, pal.accent_dim, 0.16),
                d,
            );
            let r_sh = vec![
                BoxShadow::new(px(0.0), px(0.0), pal.accent.alpha(lerp_f32(0.14, 0.22, d)))
                    .blur_radius(px(9.0))
                    .spread_radius(px(-2.0)),
                BoxShadow::new(px(0.0), px(1.8), sh.alpha(lerp_f32(0.18, 0.58, d)))
                    .blur_radius(px(4.2))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.0), cyan_hi.alpha(lerp_f32(0.65, 0.18, d)))
                    .blur_radius(px(2.0))
                    .inset(),
            ];

            let h_top = mix_col(r_top, pal.accent, 0.06);
            let h_bot = mix_col(r_bot, pal.accent, 0.06);
            let h_sh = r_sh.clone();
            let a_top = mix_col(r_top, sh, 0.08);
            let a_bot = mix_col(r_bot, sh, 0.06);
            let a_sh = vec![
                BoxShadow::new(px(0.0), px(2.2), sh.alpha(lerp_f32(0.24, 0.68, d)))
                    .blur_radius(px(5.0))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.0), cyan_hi.alpha(lerp_f32(0.55, 0.15, d)))
                    .blur_radius(px(1.8))
                    .inset(),
            ];

            (r_top, r_bot, r_sh, h_top, h_bot, h_sh, a_top, a_bot, a_sh)
        }
        StudioKeyTone::Accent => {
            let r_top = mix_col(
                mix_col(Hsla::white(), pal.accent, 0.10),
                mix_col(pal.btn_bg, pal.accent, 0.34),
                d,
            );
            let r_bot = mix_col(
                mix_col(pal.panel_alt, pal.accent, 0.22),
                mix_col(pal.panel, pal.accent_dim, 0.34),
                d,
            );
            let r_sh = vec![
                BoxShadow::new(px(0.0), px(3.5), sh.alpha(lerp_f32(0.18, 0.58, d)))
                    .blur_radius(px(8.5))
                    .spread_radius(px(-1.5)),
                BoxShadow::new(px(0.0), px(1.0), sh.alpha(lerp_f32(0.16, 0.68, d)))
                    .blur_radius(px(2.5)),
                BoxShadow::new(px(0.0), px(0.0), pal.accent.alpha(lerp_f32(0.16, 0.28, d)))
                    .blur_radius(px(12.0))
                    .spread_radius(px(-2.0)),
                BoxShadow::new(px(0.0), px(1.0), cyan_hi.alpha(lerp_f32(0.92, 0.32, d)))
                    .blur_radius(px(2.4))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.2), sh.alpha(lerp_f32(0.12, 0.42, d)))
                    .blur_radius(px(2.2))
                    .inset(),
            ];

            let h_top = mix_col(
                mix_col(Hsla::white(), pal.accent, 0.14),
                mix_col(pal.btn_hover, pal.accent, 0.42),
                d,
            );
            let h_bot = mix_col(
                mix_col(pal.panel_alt, pal.accent, 0.28),
                mix_col(pal.panel, pal.accent_dim, 0.42),
                d,
            );
            let h_sh = vec![
                BoxShadow::new(px(0.0), px(4.5), sh.alpha(lerp_f32(0.20, 0.64, d)))
                    .blur_radius(px(10.5))
                    .spread_radius(px(-1.5)),
                BoxShadow::new(px(0.0), px(1.2), sh.alpha(lerp_f32(0.18, 0.72, d)))
                    .blur_radius(px(2.8)),
                BoxShadow::new(px(0.0), px(0.0), pal.accent.alpha(lerp_f32(0.24, 0.38, d)))
                    .blur_radius(px(14.0))
                    .spread_radius(px(-1.0)),
                BoxShadow::new(px(0.0), px(1.0), cyan_hi.alpha(lerp_f32(0.98, 0.42, d)))
                    .blur_radius(px(2.6))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.2), sh.alpha(lerp_f32(0.12, 0.40, d)))
                    .blur_radius(px(2.2))
                    .inset(),
            ];

            let a_top = mix_col(
                mix_col(pal.panel_alt, pal.accent, 0.28),
                mix_col(pal.bg, pal.accent_dim, 0.30),
                d,
            );
            let a_bot = mix_col(
                mix_col(pal.panel, pal.accent, 0.18),
                mix_col(pal.panel, pal.accent_dim, 0.36),
                d,
            );
            let a_sh = vec![
                BoxShadow::new(px(0.0), px(2.2), sh.alpha(lerp_f32(0.24, 0.68, d)))
                    .blur_radius(px(5.0))
                    .inset(),
                BoxShadow::new(px(0.0), px(0.5), sh.alpha(lerp_f32(0.16, 0.48, d)))
                    .blur_radius(px(1.5))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.0), cyan_hi.alpha(lerp_f32(0.55, 0.18, d)))
                    .blur_radius(px(2.0))
                    .inset(),
            ];

            (r_top, r_bot, r_sh, h_top, h_bot, h_sh, a_top, a_bot, a_sh)
        }
        StudioKeyTone::Amber => {
            let r_top = mix_col(
                mix_col(Hsla::white(), pal.amber, 0.11),
                mix_col(pal.btn_bg, pal.amber, 0.31),
                d,
            );
            let r_bot = mix_col(
                mix_col(pal.panel_alt, pal.amber, 0.22),
                mix_col(pal.panel, pal.amber, 0.18),
                d,
            );
            let r_sh = vec![
                BoxShadow::new(px(0.0), px(3.5), sh.alpha(lerp_f32(0.18, 0.58, d)))
                    .blur_radius(px(8.5))
                    .spread_radius(px(-1.5)),
                BoxShadow::new(px(0.0), px(1.0), sh.alpha(lerp_f32(0.16, 0.68, d)))
                    .blur_radius(px(2.5)),
                BoxShadow::new(px(0.0), px(0.0), pal.amber.alpha(lerp_f32(0.16, 0.28, d)))
                    .blur_radius(px(12.0))
                    .spread_radius(px(-2.0)),
                BoxShadow::new(px(0.0), px(1.0), warm_hi.alpha(lerp_f32(0.92, 0.32, d)))
                    .blur_radius(px(2.4))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.2), sh.alpha(lerp_f32(0.12, 0.42, d)))
                    .blur_radius(px(2.2))
                    .inset(),
            ];

            let h_top = mix_col(
                mix_col(Hsla::white(), pal.amber, 0.16),
                mix_col(pal.btn_hover, pal.amber, 0.39),
                d,
            );
            let h_bot = mix_col(
                mix_col(pal.panel_alt, pal.amber, 0.28),
                mix_col(pal.panel, pal.amber, 0.24),
                d,
            );
            let h_sh = vec![
                BoxShadow::new(px(0.0), px(4.5), sh.alpha(lerp_f32(0.20, 0.64, d)))
                    .blur_radius(px(10.5))
                    .spread_radius(px(-1.5)),
                BoxShadow::new(px(0.0), px(1.2), sh.alpha(lerp_f32(0.18, 0.72, d)))
                    .blur_radius(px(2.8)),
                BoxShadow::new(px(0.0), px(0.0), pal.amber.alpha(lerp_f32(0.24, 0.38, d)))
                    .blur_radius(px(14.0))
                    .spread_radius(px(-1.0)),
                BoxShadow::new(px(0.0), px(1.0), warm_hi.alpha(lerp_f32(0.98, 0.42, d)))
                    .blur_radius(px(2.6))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.2), sh.alpha(lerp_f32(0.12, 0.40, d)))
                    .blur_radius(px(2.2))
                    .inset(),
            ];

            let a_top = mix_col(
                mix_col(pal.panel_alt, pal.amber, 0.28),
                mix_col(pal.bg, pal.amber, 0.22),
                d,
            );
            let a_bot = mix_col(
                mix_col(pal.panel, pal.amber, 0.18),
                mix_col(pal.panel, pal.amber, 0.24),
                d,
            );
            let a_sh = vec![
                BoxShadow::new(px(0.0), px(2.2), sh.alpha(lerp_f32(0.24, 0.68, d)))
                    .blur_radius(px(5.0))
                    .inset(),
                BoxShadow::new(px(0.0), px(0.5), sh.alpha(lerp_f32(0.16, 0.48, d)))
                    .blur_radius(px(1.5))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.0), warm_hi.alpha(lerp_f32(0.55, 0.18, d)))
                    .blur_radius(px(2.0))
                    .inset(),
            ];

            (r_top, r_bot, r_sh, h_top, h_bot, h_sh, a_top, a_bot, a_sh)
        }
        StudioKeyTone::AmberLatched => {
            let r_top = mix_col(
                mix_col(pal.panel_alt, pal.amber, 0.22),
                mix_col(pal.bg, pal.amber, 0.21),
                d,
            );
            let r_bot = mix_col(
                mix_col(Hsla::white(), pal.amber, 0.18),
                mix_col(pal.panel, pal.amber, 0.26),
                d,
            );
            let r_sh = vec![
                BoxShadow::new(px(0.0), px(0.0), pal.amber.alpha(lerp_f32(0.16, 0.28, d)))
                    .blur_radius(px(10.0))
                    .spread_radius(px(-2.0)),
                BoxShadow::new(px(0.0), px(2.0), sh.alpha(lerp_f32(0.18, 0.58, d)))
                    .blur_radius(px(4.5))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.0), warm_hi.alpha(lerp_f32(0.68, 0.22, d)))
                    .blur_radius(px(2.0))
                    .inset(),
            ];

            let h_top = mix_col(r_top, pal.amber, 0.08);
            let h_bot = mix_col(r_bot, pal.amber, 0.08);
            let h_sh = vec![
                BoxShadow::new(px(0.0), px(0.0), pal.amber.alpha(lerp_f32(0.22, 0.36, d)))
                    .blur_radius(px(12.0))
                    .spread_radius(px(-1.0)),
                BoxShadow::new(px(0.0), px(1.8), sh.alpha(lerp_f32(0.16, 0.54, d)))
                    .blur_radius(px(4.2))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.0), warm_hi.alpha(lerp_f32(0.75, 0.28, d)))
                    .blur_radius(px(2.0))
                    .inset(),
            ];

            let a_top = mix_col(r_top, sh, 0.10);
            let a_bot = mix_col(r_bot, sh, 0.08);
            let a_sh = vec![
                BoxShadow::new(px(0.0), px(2.2), sh.alpha(lerp_f32(0.26, 0.68, d)))
                    .blur_radius(px(5.0))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.0), warm_hi.alpha(lerp_f32(0.50, 0.16, d)))
                    .blur_radius(px(1.8))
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
        .rounded(px(5.5))
        .bg(rest_bg)
        .shadow(rest_shadows)
        .hover(move |s| s.bg(hov_bg).shadow(hov_shadows))
        .active(move |s| s.bg(act_bg).shadow(act_shadows))
}

/// Miniature 5.5×5.5 px recessed hardware LED pip inside latching/mode studio keys.
pub(crate) fn render_key_led(lit_color: Option<Hsla>, pal: Palette) -> impl IntoElement {
    let d = pal_darkness(pal);
    let sh = cool_shadow_base(d);
    if let Some(col) = lit_color {
        let core = mix_col(col, Hsla::white(), lerp_f32(0.18, 0.34, d));
        div()
            .size(px(5.5))
            .flex_shrink_0()
            .rounded_full()
            .bg(linear_gradient(
                145.0,
                linear_color_stop(core, 0.0),
                linear_color_stop(col, 1.0),
            ))
            .shadow(vec![
                BoxShadow::new(px(0.0), px(0.0), col.alpha(lerp_f32(0.55, 0.85, d)))
                    .blur_radius(px(5.0)),
                BoxShadow::new(px(0.0), px(0.5), Hsla::white().alpha(0.65)).inset(),
            ])
    } else {
        let off = mix_col(pal.line, sh, lerp_f32(0.24, 0.50, d));
        div()
            .size(px(5.5))
            .flex_shrink_0()
            .rounded_full()
            .bg(off)
            .shadow(vec![
                BoxShadow::new(px(0.0), px(0.8), sh.alpha(lerp_f32(0.32, 0.72, d)))
                    .blur_radius(px(1.2))
                    .inset(),
                BoxShadow::new(
                    px(0.0),
                    px(0.8),
                    ice_highlight_base(d).alpha(lerp_f32(0.75, 0.14, d)),
                ),
            ])
    }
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

mod analyzer;
mod library;
mod titlebar;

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
fn cool_shadow_base(d: f32) -> Hsla {
    mix_col(rgb(0x0c223a).into(), rgb(0x02070e).into(), d)
}

#[inline]
fn ice_highlight_base(d: f32) -> Hsla {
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

/// Crisp glacial hairline edge border for frosted cards.
pub(crate) fn glacial_card_border(pal: Palette) -> Hsla {
    let d = pal_darkness(pal);
    mix_col(pal.line, rgb(0x88e6f5).into(), lerp_f32(0.05, 0.16, d))
        .alpha(lerp_f32(0.90, 0.80, d))
}

/// Native GPU analytical drop shadow + 1px icy top inset catchlight + subtle upper frost bloom +
/// bottom frost depth rim for frosted glass cards.
pub(crate) fn glacial_card_shadows(pal: Palette) -> Vec<BoxShadow> {
    let d = pal_darkness(pal);
    let sh = cool_shadow_base(d);
    let hi = ice_highlight_base(d);
    vec![
        // Soft wide ambient elevation
        BoxShadow::new(px(0.0), px(8.0), sh.alpha(lerp_f32(0.10, 0.36, d)))
            .blur_radius(px(20.0))
            .spread_radius(px(-4.0)),
        // Crisp tight contact shadow
        BoxShadow::new(px(0.0), px(2.0), sh.alpha(lerp_f32(0.07, 0.28, d)))
            .blur_radius(px(5.0))
            .spread_radius(px(-1.0)),
        // 1px razor-sharp icy top specular rim
        BoxShadow::new(px(0.0), px(1.0), hi.alpha(lerp_f32(0.88, 0.16, d))).inset(),
        // Soft upper frosted sheen glow
        BoxShadow::new(
            px(0.0),
            px(2.0),
            mix_col(Hsla::white(), rgb(0x76e7f7).into(), d).alpha(lerp_f32(0.32, 0.045, d)),
        )
        .blur_radius(px(7.0))
        .spread_radius(px(-2.0))
        .inset(),
        // Subtle 1px bottom bevel depth
        BoxShadow::new(px(0.0), px(-1.0), sh.alpha(lerp_f32(0.10, 0.32, d))).inset(),
    ]
}

/// Elevated opaque frosted-glass popover / modal shadow stack.
pub(crate) fn glacial_popover_shadows(pal: Palette) -> Vec<BoxShadow> {
    let d = pal_darkness(pal);
    let sh = cool_shadow_base(d);
    let hi = ice_highlight_base(d);
    vec![
        BoxShadow::new(px(0.0), px(12.0), sh.alpha(lerp_f32(0.18, 0.56, d)))
            .blur_radius(px(28.0))
            .spread_radius(px(-4.0)),
        BoxShadow::new(px(0.0), px(3.0), sh.alpha(lerp_f32(0.10, 0.34, d)))
            .blur_radius(px(7.0))
            .spread_radius(px(-1.0)),
        BoxShadow::new(px(0.0), px(1.0), hi.alpha(lerp_f32(0.85, 0.18, d))).inset(),
    ]
}

/// Machined recessed chassis well background (for transport bay, waveform window, tab switch).
pub(crate) fn recessed_bay_bg(pal: Palette) -> Background {
    let d = pal_darkness(pal);
    let top = mix_col(pal.bg, pal.panel, lerp_f32(0.16, 0.18, d)).alpha(lerp_f32(0.88, 0.92, d));
    let bot = mix_col(pal.bg, pal.panel, lerp_f32(0.42, 0.42, d)).alpha(lerp_f32(0.82, 0.88, d));
    linear_gradient(
        180.0,
        linear_color_stop(top, 0.0),
        linear_color_stop(bot, 1.0),
    )
}

pub(crate) fn recessed_bay_border(pal: Palette) -> Hsla {
    let d = pal_darkness(pal);
    mix_col(pal.line, cool_shadow_base(d), lerp_f32(0.14, 0.42, d))
        .alpha(lerp_f32(0.92, 0.85, d))
}

/// Sunken inner shadow + crisp lower chassis rim catchlight.
pub(crate) fn recessed_bay_shadows(pal: Palette) -> Vec<BoxShadow> {
    let d = pal_darkness(pal);
    let sh = cool_shadow_base(d);
    let hi = ice_highlight_base(d);
    vec![
        // Sunken top inner cavity shadow
        BoxShadow::new(px(0.0), px(1.5), sh.alpha(lerp_f32(0.15, 0.54, d)))
            .blur_radius(px(4.0))
            .inset(),
        // Crisp inner top edge groove
        BoxShadow::new(px(0.0), px(1.0), sh.alpha(lerp_f32(0.10, 0.38, d))).inset(),
        // Bottom exterior catchlight lip (milled aluminum chamfer)
        BoxShadow::new(px(0.0), px(1.0), hi.alpha(lerp_f32(0.78, 0.10, d))),
    ]
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StudioKeyTone {
    /// Machined brushed winter-slate (Dark) / satin glacier-silver (Light).
    Neutral,
    /// Backlit frost-cyan hero transport / primary action key.
    Accent,
    /// Backlit warm concert-amber active / playing / alert key.
    Amber,
    /// Physically latched-down amber hardware switch (e.g. HOLD ON).
    AmberLatched,
}

/// Builds a sculpted 3D tactile studio hardware keycap with machined vertical surface gradient,
/// crisp top specular bevel, resting drop shadow, luminous hover glaze, and real depressed
/// inner-shadow travel on mouse press.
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
        rest_bdr,
        rest_shadows,
        hov_top,
        hov_bot,
        hov_bdr,
        hov_shadows,
        act_top,
        act_bot,
        act_bdr,
        act_shadows,
    ) = match tone {
        StudioKeyTone::Neutral => {
            let r_top = mix_col(
                Hsla::white(),
                mix_col(pal.btn_bg, rgb(0x88bfe8).into(), 0.19),
                d,
            );
            let r_bot = mix_col(
                mix_col(pal.panel_alt, pal.line, 0.22),
                mix_col(pal.btn_bg, rgb(0x060f1b).into(), 0.28),
                d,
            );
            let r_bdr = mix_col(
                mix_col(pal.btn_border, sh, 0.08),
                mix_col(pal.btn_border, rgb(0x7bc2e8).into(), 0.14),
                d,
            );
            let r_sh = vec![
                BoxShadow::new(px(0.0), px(2.5), sh.alpha(lerp_f32(0.14, 0.48, d)))
                    .blur_radius(px(5.0))
                    .spread_radius(px(-1.0)),
                BoxShadow::new(px(0.0), px(1.0), sh.alpha(lerp_f32(0.16, 0.56, d)))
                    .blur_radius(px(0.5)),
                BoxShadow::new(px(0.0), px(1.0), hi.alpha(lerp_f32(0.95, 0.20, d))).inset(),
                BoxShadow::new(px(0.0), px(-1.0), sh.alpha(lerp_f32(0.12, 0.36, d))).inset(),
            ];

            let h_top = mix_col(
                Hsla::white(),
                mix_col(pal.btn_hover, rgb(0x9bd3f5).into(), 0.18),
                d,
            );
            let h_bot = mix_col(
                mix_col(pal.panel, pal.accent, 0.07),
                mix_col(pal.btn_hover, rgb(0x091627).into(), 0.22),
                d,
            );
            let h_bdr = mix_col(r_bdr, pal.accent, lerp_f32(0.32, 0.36, d));
            let h_sh = vec![
                BoxShadow::new(px(0.0), px(3.0), sh.alpha(lerp_f32(0.16, 0.52, d)))
                    .blur_radius(px(6.0))
                    .spread_radius(px(-1.0)),
                BoxShadow::new(px(0.0), px(1.0), sh.alpha(lerp_f32(0.16, 0.56, d)))
                    .blur_radius(px(0.5)),
                BoxShadow::new(px(0.0), px(1.0), hi.alpha(lerp_f32(1.0, 0.28, d))).inset(),
                BoxShadow::new(px(0.0), px(-1.0), sh.alpha(lerp_f32(0.12, 0.34, d))).inset(),
            ];

            let a_top = mix_col(
                mix_col(pal.panel_alt, pal.line, 0.38),
                mix_col(pal.bg, pal.btn_bg, 0.45),
                d,
            );
            let a_bot = mix_col(
                mix_col(pal.panel, pal.panel_alt, 0.50),
                mix_col(pal.btn_bg, pal.panel, 0.35),
                d,
            );
            let a_bdr = mix_col(r_bdr, pal.accent, lerp_f32(0.24, 0.28, d));
            let a_sh = vec![
                BoxShadow::new(px(0.0), px(2.0), sh.alpha(lerp_f32(0.22, 0.65, d)))
                    .blur_radius(px(4.0))
                    .inset(),
                BoxShadow::new(px(0.0), px(1.0), sh.alpha(lerp_f32(0.16, 0.50, d))).inset(),
                BoxShadow::new(px(0.0), px(-1.0), hi.alpha(lerp_f32(0.58, 0.10, d))).inset(),
            ];

            (r_top, r_bot, r_bdr, r_sh, h_top, h_bot, h_bdr, h_sh, a_top, a_bot, a_bdr, a_sh)
        }
        StudioKeyTone::Accent => {
            let r_top = mix_col(
                mix_col(Hsla::white(), pal.accent, 0.08),
                mix_col(pal.btn_bg, pal.accent, 0.30),
                d,
            );
            let r_bot = mix_col(
                mix_col(pal.panel_alt, pal.accent, 0.20),
                mix_col(pal.panel, pal.accent_dim, 0.30),
                d,
            );
            let r_bdr = pal.accent.alpha(lerp_f32(0.62, 0.78, d));
            let r_sh = vec![
                BoxShadow::new(px(0.0), px(2.5), sh.alpha(lerp_f32(0.15, 0.52, d)))
                    .blur_radius(px(6.0))
                    .spread_radius(px(-1.0)),
                BoxShadow::new(px(0.0), px(0.0), pal.accent.alpha(lerp_f32(0.14, 0.22, d)))
                    .blur_radius(px(10.0))
                    .spread_radius(px(-2.0)),
                BoxShadow::new(px(0.0), px(1.0), cyan_hi.alpha(lerp_f32(0.92, 0.34, d))).inset(),
                BoxShadow::new(px(0.0), px(-1.0), sh.alpha(lerp_f32(0.16, 0.42, d))).inset(),
            ];

            let h_top = mix_col(
                mix_col(Hsla::white(), pal.accent, 0.12),
                mix_col(pal.btn_hover, pal.accent, 0.38),
                d,
            );
            let h_bot = mix_col(
                mix_col(pal.panel_alt, pal.accent, 0.26),
                mix_col(pal.panel, pal.accent_dim, 0.38),
                d,
            );
            let h_bdr = pal.accent.alpha(lerp_f32(0.78, 0.92, d));
            let h_sh = vec![
                BoxShadow::new(px(0.0), px(3.0), sh.alpha(lerp_f32(0.16, 0.54, d)))
                    .blur_radius(px(7.0))
                    .spread_radius(px(-1.0)),
                BoxShadow::new(px(0.0), px(0.0), pal.accent.alpha(lerp_f32(0.22, 0.32, d)))
                    .blur_radius(px(12.0))
                    .spread_radius(px(-1.0)),
                BoxShadow::new(px(0.0), px(1.0), cyan_hi.alpha(lerp_f32(0.98, 0.44, d))).inset(),
                BoxShadow::new(px(0.0), px(-1.0), sh.alpha(lerp_f32(0.16, 0.40, d))).inset(),
            ];

            let a_top = mix_col(
                mix_col(pal.panel_alt, pal.accent, 0.28),
                mix_col(pal.bg, pal.accent_dim, 0.28),
                d,
            );
            let a_bot = mix_col(
                mix_col(pal.panel, pal.accent, 0.18),
                mix_col(pal.panel, pal.accent_dim, 0.34),
                d,
            );
            let a_bdr = pal.accent.alpha(lerp_f32(0.72, 0.85, d));
            let a_sh = vec![
                BoxShadow::new(px(0.0), px(2.0), sh.alpha(lerp_f32(0.24, 0.66, d)))
                    .blur_radius(px(4.5))
                    .inset(),
                BoxShadow::new(px(0.0), px(1.0), sh.alpha(lerp_f32(0.16, 0.48, d))).inset(),
                BoxShadow::new(px(0.0), px(-1.0), cyan_hi.alpha(lerp_f32(0.55, 0.18, d))).inset(),
            ];

            (r_top, r_bot, r_bdr, r_sh, h_top, h_bot, h_bdr, h_sh, a_top, a_bot, a_bdr, a_sh)
        }
        StudioKeyTone::Amber => {
            let r_top = mix_col(
                mix_col(Hsla::white(), pal.amber, 0.10),
                mix_col(pal.btn_bg, pal.amber, 0.28),
                d,
            );
            let r_bot = mix_col(
                mix_col(pal.panel_alt, pal.amber, 0.20),
                mix_col(pal.panel, pal.amber, 0.16),
                d,
            );
            let r_bdr = pal.amber.alpha(lerp_f32(0.62, 0.78, d));
            let r_sh = vec![
                BoxShadow::new(px(0.0), px(2.5), sh.alpha(lerp_f32(0.15, 0.52, d)))
                    .blur_radius(px(6.0))
                    .spread_radius(px(-1.0)),
                BoxShadow::new(px(0.0), px(0.0), pal.amber.alpha(lerp_f32(0.14, 0.24, d)))
                    .blur_radius(px(10.0))
                    .spread_radius(px(-2.0)),
                BoxShadow::new(px(0.0), px(1.0), warm_hi.alpha(lerp_f32(0.92, 0.34, d))).inset(),
                BoxShadow::new(px(0.0), px(-1.0), sh.alpha(lerp_f32(0.16, 0.42, d))).inset(),
            ];

            let h_top = mix_col(
                mix_col(Hsla::white(), pal.amber, 0.14),
                mix_col(pal.btn_hover, pal.amber, 0.36),
                d,
            );
            let h_bot = mix_col(
                mix_col(pal.panel_alt, pal.amber, 0.26),
                mix_col(pal.panel, pal.amber, 0.22),
                d,
            );
            let h_bdr = pal.amber.alpha(lerp_f32(0.78, 0.92, d));
            let h_sh = vec![
                BoxShadow::new(px(0.0), px(3.0), sh.alpha(lerp_f32(0.16, 0.54, d)))
                    .blur_radius(px(7.0))
                    .spread_radius(px(-1.0)),
                BoxShadow::new(px(0.0), px(0.0), pal.amber.alpha(lerp_f32(0.22, 0.34, d)))
                    .blur_radius(px(12.0))
                    .spread_radius(px(-1.0)),
                BoxShadow::new(px(0.0), px(1.0), warm_hi.alpha(lerp_f32(0.98, 0.44, d))).inset(),
                BoxShadow::new(px(0.0), px(-1.0), sh.alpha(lerp_f32(0.16, 0.40, d))).inset(),
            ];

            let a_top = mix_col(
                mix_col(pal.panel_alt, pal.amber, 0.28),
                mix_col(pal.bg, pal.amber, 0.20),
                d,
            );
            let a_bot = mix_col(
                mix_col(pal.panel, pal.amber, 0.18),
                mix_col(pal.panel, pal.amber, 0.22),
                d,
            );
            let a_bdr = pal.amber.alpha(lerp_f32(0.72, 0.85, d));
            let a_sh = vec![
                BoxShadow::new(px(0.0), px(2.0), sh.alpha(lerp_f32(0.24, 0.66, d)))
                    .blur_radius(px(4.5))
                    .inset(),
                BoxShadow::new(px(0.0), px(1.0), sh.alpha(lerp_f32(0.16, 0.48, d))).inset(),
                BoxShadow::new(px(0.0), px(-1.0), warm_hi.alpha(lerp_f32(0.55, 0.18, d))).inset(),
            ];

            (r_top, r_bot, r_bdr, r_sh, h_top, h_bot, h_bdr, h_sh, a_top, a_bot, a_bdr, a_sh)
        }
        StudioKeyTone::AmberLatched => {
            // Physically latched switch: gently seated down inside the bay with warm amber glow
            let r_top = mix_col(
                mix_col(pal.panel_alt, pal.amber, 0.20),
                mix_col(pal.bg, pal.amber, 0.19),
                d,
            );
            let r_bot = mix_col(
                mix_col(Hsla::white(), pal.amber, 0.16),
                mix_col(pal.panel, pal.amber, 0.24),
                d,
            );
            let r_bdr = pal.amber.alpha(lerp_f32(0.68, 0.82, d));
            let r_sh = vec![
                BoxShadow::new(px(0.0), px(0.0), pal.amber.alpha(lerp_f32(0.14, 0.24, d)))
                    .blur_radius(px(9.0))
                    .spread_radius(px(-2.0)),
                BoxShadow::new(px(0.0), px(1.5), sh.alpha(lerp_f32(0.18, 0.56, d)))
                    .blur_radius(px(3.5))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.0), warm_hi.alpha(lerp_f32(0.65, 0.22, d))).inset(),
            ];

            let h_top = mix_col(r_top, pal.amber, 0.08);
            let h_bot = mix_col(r_bot, pal.amber, 0.08);
            let h_bdr = pal.amber.alpha(lerp_f32(0.84, 0.94, d));
            let h_sh = vec![
                BoxShadow::new(px(0.0), px(0.0), pal.amber.alpha(lerp_f32(0.20, 0.32, d)))
                    .blur_radius(px(11.0))
                    .spread_radius(px(-1.0)),
                BoxShadow::new(px(0.0), px(1.5), sh.alpha(lerp_f32(0.16, 0.52, d)))
                    .blur_radius(px(3.5))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.0), warm_hi.alpha(lerp_f32(0.75, 0.28, d))).inset(),
            ];

            let a_top = mix_col(r_top, sh, 0.10);
            let a_bot = mix_col(r_bot, sh, 0.08);
            let a_bdr = h_bdr;
            let a_sh = vec![
                BoxShadow::new(px(0.0), px(2.0), sh.alpha(lerp_f32(0.26, 0.68, d)))
                    .blur_radius(px(4.5))
                    .inset(),
                BoxShadow::new(px(0.0), px(-1.0), warm_hi.alpha(lerp_f32(0.50, 0.16, d))).inset(),
            ];

            (r_top, r_bot, r_bdr, r_sh, h_top, h_bot, h_bdr, h_sh, a_top, a_bot, a_bdr, a_sh)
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
        .rounded(px(5.0))
        .bg(rest_bg)
        .border_1()
        .border_color(rest_bdr)
        .shadow(rest_shadows)
        .hover(move |s| s.bg(hov_bg).border_color(hov_bdr).shadow(hov_shadows))
        .active(move |s| s.bg(act_bg).border_color(act_bdr).shadow(act_shadows))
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

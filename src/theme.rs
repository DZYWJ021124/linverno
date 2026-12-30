use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{App, Hsla, Rgba, Window, px, rgb, rgba};

/// L'inverno (Vivaldi's Winter) palette:
/// - Dark: Midnight Winter Deep Blue (冬夜深蓝) + Glacial frost cyan + Concert amber
/// - Light: Glacier Mist (冰川雾蓝) — soft frosted blue-gray surfaces, zero harsh white glare
#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: Hsla,
    pub title_bar: Hsla,
    pub panel: Hsla,
    pub panel_alt: Hsla,
    pub btn_bg: Hsla,
    pub btn_hover: Hsla,
    pub btn_active: Hsla,
    pub btn_border: Hsla,
    pub line: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    pub accent: Hsla,
    pub accent_dim: Hsla,
    pub accent_soft: Hsla,
    pub amber: Hsla,
    pub amber_soft: Hsla,
    pub danger: Hsla,
    pub track_bg: Hsla,
    pub grid: Hsla,
    pub grid_major: Hsla,
    pub wave_unplayed: Hsla,
    pub wave_unplayed_rms: Hsla,
}

/// Perceptual linear RGB color interpolation shared across theme, UI glass, spectrum & waveform.
#[inline]
pub fn lerp_color(a: Hsla, b: Hsla, t: f32) -> Hsla {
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

impl Palette {
    /// Dark: 冬夜深蓝 (Midnight Winter Deep Blue)
    pub fn dark() -> Self {
        Self {
            bg: rgb(0x0d1826).into(),
            title_bar: rgb(0x0a1320).into(),
            panel: rgb(0x132236).into(),
            panel_alt: rgb(0x1a2d46).into(),
            btn_bg: rgb(0x182b43).into(),
            btn_hover: rgb(0x27466b).into(),
            btn_active: rgb(0x315886).into(),
            btn_border: rgb(0x325178).into(),
            line: rgb(0x284161).into(),
            text: rgb(0xe8f0f8).into(),
            muted: rgb(0x88a0bc).into(),
            accent: rgb(0x5ce1e6).into(),
            accent_dim: rgb(0x3496a8).into(),
            accent_soft: rgba(0x5ce1e62a).into(),
            amber: rgb(0xf5a623).into(),
            amber_soft: rgba(0xf5a62328).into(),
            danger: rgb(0xf85149).into(),
            track_bg: rgb(0x1e334e).into(),
            grid: rgba(0x5ce1e618).into(),
            grid_major: rgba(0x5ce1e638).into(),
            wave_unplayed: rgb(0x3e5875).into(),
            wave_unplayed_rms: rgb(0x5b799b).into(),
        }
    }

    /// Light: 冰川雾蓝 (Glacier Mist)
    pub fn light() -> Self {
        Self {
            bg: rgb(0xe6eef5).into(),
            title_bar: rgb(0xdce6f0).into(),
            panel: rgb(0xf3f7fb).into(),
            panel_alt: rgb(0xe8f0f7).into(),
            btn_bg: rgb(0xfafcff).into(),
            btn_hover: rgb(0xd3e6f4).into(),
            btn_active: rgb(0xbcd8ec).into(),
            btn_border: rgb(0xb7cada).into(),
            line: rgb(0xc5d4e2).into(),
            text: rgb(0x162330).into(),
            muted: rgb(0x5b6f84).into(),
            accent: rgb(0x0c6b7e).into(),
            accent_dim: rgb(0x36899c).into(),
            accent_soft: rgba(0x0c6b7e22).into(),
            amber: rgb(0xc46506).into(),
            amber_soft: rgba(0xc4650620).into(),
            danger: rgb(0xdc2626).into(),
            track_bg: rgb(0xd1dde9).into(),
            grid: rgba(0x0c6b7e1a).into(),
            grid_major: rgba(0x0c6b7e3a).into(),
            wave_unplayed: rgb(0x9cb0c4).into(),
            wave_unplayed_rms: rgb(0x7c93aa).into(),
        }
    }

    pub fn for_mode(dark: bool) -> Self {
        if dark { Self::dark() } else { Self::light() }
    }

    /// Smooth perceptual RGB interpolation between two palettes for live theme crossfade transitions.
    pub fn lerp(a: Self, b: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        Self {
            bg: lerp_color(a.bg, b.bg, t),
            title_bar: lerp_color(a.title_bar, b.title_bar, t),
            panel: lerp_color(a.panel, b.panel, t),
            panel_alt: lerp_color(a.panel_alt, b.panel_alt, t),
            btn_bg: lerp_color(a.btn_bg, b.btn_bg, t),
            btn_hover: lerp_color(a.btn_hover, b.btn_hover, t),
            btn_active: lerp_color(a.btn_active, b.btn_active, t),
            btn_border: lerp_color(a.btn_border, b.btn_border, t),
            line: lerp_color(a.line, b.line, t),
            text: lerp_color(a.text, b.text, t),
            muted: lerp_color(a.muted, b.muted, t),
            accent: lerp_color(a.accent, b.accent, t),
            accent_dim: lerp_color(a.accent_dim, b.accent_dim, t),
            accent_soft: lerp_color(a.accent_soft, b.accent_soft, t),
            amber: lerp_color(a.amber, b.amber, t),
            amber_soft: lerp_color(a.amber_soft, b.amber_soft, t),
            danger: lerp_color(a.danger, b.danger, t),
            track_bg: lerp_color(a.track_bg, b.track_bg, t),
            grid: lerp_color(a.grid, b.grid, t),
            grid_major: lerp_color(a.grid_major, b.grid_major, t),
            wave_unplayed: lerp_color(a.wave_unplayed, b.wave_unplayed, t),
            wave_unplayed_rms: lerp_color(a.wave_unplayed_rms, b.wave_unplayed_rms, t),
        }
    }
}

/// Updates all `gpui-component` global color tokens from an arbitrary (possibly mid-transition
/// interpolated) `Palette` without triggering a sudden Light/Dark mode snap.
pub fn apply_gpui_palette(pal: Palette, cx: &mut App) {
    Theme::update(cx, |theme| {
        theme.font_family = crate::fonts::FONT_UI.into();
        theme.mono_font_family = crate::fonts::FONT_MONO.into();
        theme.radius = px(4.0);
        theme.radius_lg = px(6.0);
        theme.shadow = false;
        theme.focus_ring = false;
        let c = &mut theme.colors;
        c.background = pal.bg;
        c.foreground = pal.text;
        c.border = pal.line;
        c.popover = pal.panel;
        c.popover_foreground = pal.text;
        c.accent = pal.accent_soft;
        c.accent_foreground = pal.accent;
        c.list = pal.panel;
        c.list_hover = pal.panel_alt;
        c.list_active = pal.accent_soft;
        c.list_active_border = pal.accent;
        c.muted = pal.panel_alt;
        c.muted_foreground = pal.muted;
        c.secondary = pal.btn_bg;
        c.secondary_hover = pal.btn_hover;
        c.secondary_active = pal.accent_soft;
        c.secondary_foreground = pal.text;
        c.button = pal.btn_bg;
        c.button_hover = pal.btn_hover;
        c.button_active = pal.btn_active;
        c.button_foreground = pal.text;
        c.input = pal.btn_border;
        c.ring = pal.accent_soft;
        c.caret = pal.accent;
        c.selection = pal.accent_soft;
        c.scrollbar = pal.panel.alpha(0.0);
        c.scrollbar_thumb = pal.line;
        c.scrollbar_thumb_hover = pal.muted;
        c.danger = pal.danger;
        c.slider_bar = pal.accent;
        c.slider_thumb = pal.accent;
    });
}

/// Synchronizes `gpui-component` global theme mode and tokens (PopupMenu, Popover, Slider, Input,
/// Button) with L'inverno's Midnight Deep Blue / Glacier Mist palettes.
pub fn apply_gpui_theme(dark: bool, window: Option<&mut Window>, cx: &mut App) {
    Theme::change(
        if dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        },
        window,
        cx,
    );
    apply_gpui_palette(Palette::for_mode(dark), cx);
}

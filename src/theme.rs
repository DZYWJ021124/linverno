use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{
    App, Bounds, ContentMask, Hsla, PathBuilder, Pixels, Window, fill, point, px, rgb, rgba,
};

/// L'inverno (Vivaldi's Winter) palette:
/// - Dark: Midnight Winter Deep Blue (冬夜深蓝) + Glacial frost cyan + Concert amber
/// - Light: Glacier Mist (冰川雾蓝) — soft frosted blue-gray surfaces, zero harsh white glare
#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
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
    pub track_bg: Hsla,
    pub grid: Hsla,
    pub grid_major: Hsla,
    pub wave_unplayed: Hsla,
    pub wave_unplayed_rms: Hsla,
}

impl Palette {
    /// Dark: 冬夜深蓝 (Midnight Winter Deep Blue)
    pub fn dark() -> Self {
        Self {
            dark: true,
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
            dark: false,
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
}

/// Synchronizes `gpui-component` global theme tokens (PopupMenu, Popover, Slider, Input, Button)
/// with L'inverno's Midnight Deep Blue / Glacier Mist palettes so menus match the app seamlessly.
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
    let pal = Palette::for_mode(dark);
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
        c.slider_bar = pal.accent;
        c.slider_thumb = pal.accent;
    });
}

/// One active circular theme-transition wave expanding outward from the Dark/Light button.
#[derive(Clone, Copy)]
pub struct ThemeWave {
    pub ox: f32,
    pub oy: f32,
    pub r: f32,
    pub to_dark: bool,
    pub progress: f32,
}

/// Ordered stack of concurrent radial theme waves (`oldest -> newest`) used to render
/// live dual-theme spectrum, waveform, and level meter at full 60/120+ FPS on both sides
/// of every expanding circular wavefront.
#[derive(Clone)]
pub struct WaveField {
    pub base_dark: bool,
    pub waves: Vec<ThemeWave>,
}

impl WaveField {
    #[inline]
    pub fn is_dark_at(&self, x: f32, y: f32) -> bool {
        let mut dark = self.base_dark;
        for w in &self.waves {
            let dx = x - w.ox;
            let dy = y - w.oy;
            if dx * dx + dy * dy <= w.r * w.r {
                dark = w.to_dark;
            }
        }
        dark
    }

    #[inline]
    pub fn palette_at(&self, x: f32, y: f32) -> Palette {
        Palette::for_mode(self.is_dark_at(x, y))
    }

    /// Splits vertical segment `[y0, y1]` at `x` along every active wave circle intersection.
    /// Emits merged `(seg_y0, seg_y1, is_dark)` slices into `out`.
    pub fn split_vertical(&self, x: f32, y0: f32, y1: f32, out: &mut Vec<(f32, f32, bool)>) {
        out.clear();
        if y1 <= y0 {
            return;
        }
        let mut cuts = [0.0_f32; 34];
        let mut n = 0_usize;
        cuts[n] = y0;
        n += 1;
        cuts[n] = y1;
        n += 1;

        for w in &self.waves {
            let dx = x - w.ox;
            let rem = w.r * w.r - dx * dx;
            if rem > 0.0 {
                let dy = rem.sqrt();
                for cy in [w.oy - dy, w.oy + dy] {
                    if cy > y0 + 0.05 && cy < y1 - 0.05 && n < cuts.len() {
                        cuts[n] = cy;
                        n += 1;
                    }
                }
            }
        }

        let slice = &mut cuts[..n];
        slice.sort_by(|a, b| a.total_cmp(b));

        for k in 0..n - 1 {
            let a = slice[k];
            let b = slice[k + 1];
            if b - a <= 0.05 {
                continue;
            }
            let dark = self.is_dark_at(x, (a + b) * 0.5);
            if let Some(last) = out.last_mut() {
                if last.2 == dark {
                    last.1 = b;
                    continue;
                }
            }
            out.push((a, b, dark));
        }
    }

    /// Splits horizontal segment `[x0, x1]` at `y` along every active wave circle intersection.
    /// Emits merged `(seg_x0, seg_x1, is_dark)` slices into `out`.
    pub fn split_horizontal(&self, y: f32, x0: f32, x1: f32, out: &mut Vec<(f32, f32, bool)>) {
        out.clear();
        if x1 <= x0 {
            return;
        }
        let mut cuts = [0.0_f32; 34];
        let mut n = 0_usize;
        cuts[n] = x0;
        n += 1;
        cuts[n] = x1;
        n += 1;

        for w in &self.waves {
            let dy = y - w.oy;
            let rem = w.r * w.r - dy * dy;
            if rem > 0.0 {
                let dx = rem.sqrt();
                for cx in [w.ox - dx, w.ox + dx] {
                    if cx > x0 + 0.05 && cx < x1 - 0.05 && n < cuts.len() {
                        cuts[n] = cx;
                        n += 1;
                    }
                }
            }
        }

        let slice = &mut cuts[..n];
        slice.sort_by(|a, b| a.total_cmp(b));

        for k in 0..n - 1 {
            let a = slice[k];
            let b = slice[k + 1];
            if b - a <= 0.05 {
                continue;
            }
            let dark = self.is_dark_at((a + b) * 0.5, y);
            if let Some(last) = out.last_mut() {
                if last.2 == dark {
                    last.1 = b;
                    continue;
                }
            }
            out.push((a, b, dark));
        }
    }

    /// Paints a multi-wave circularly-split background cleanly clipped to `bounds`.
    pub fn paint_clipped_bg(
        &self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        color_fn: impl Fn(Palette) -> Hsla,
    ) {
        let base_col = color_fn(Palette::for_mode(self.base_dark));
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            window.paint_quad(fill(bounds, base_col));
            const SEGS: usize = 96;
            for w in &self.waves {
                if w.r <= 0.5 {
                    continue;
                }
                let col = color_fn(Palette::for_mode(w.to_dark));
                let mut disc = PathBuilder::fill();
                disc.move_to(point(px(w.ox + w.r), px(w.oy)));
                for k in 1..SEGS {
                    let a = std::f32::consts::TAU * (k as f32) / (SEGS as f32);
                    disc.line_to(point(px(w.ox + w.r * a.cos()), px(w.oy + w.r * a.sin())));
                }
                disc.close();
                if let Ok(path) = disc.build() {
                    window.paint_path(path, col);
                }
            }
        });
    }
}

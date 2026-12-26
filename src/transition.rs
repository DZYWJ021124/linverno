use gpui_kit::*;

use crate::theme::Palette;

/// Pure GPU-driven directional linear-gradient theme transition sweeping smoothly from the
/// Dark/Light toggle button across the entire window while all live visuals (full-window ambient
/// bars, smooth spectrum curve, waveform, level meter) continue animating natively at 60/120+ FPS.
#[derive(Clone, Copy)]
pub struct ThemeTransition {
    pub from_pal: Palette,
    pub to_pal: Palette,
    pub to_dark: bool,
    pub origin: Point<Pixels>,
    pub progress: f32,
    pub duration_secs: f32,
    dwm_synced: bool,
}

impl ThemeTransition {
    pub fn start(from_pal: Palette, to_dark: bool, origin: Point<Pixels>) -> Self {
        Self {
            from_pal,
            to_pal: Palette::for_mode(to_dark),
            to_dark,
            origin,
            progress: 0.0,
            duration_secs: 0.44,
            dwm_synced: false,
        }
    }

    /// Returns `true` strictly once when the theme sweep crosses the midpoint (`progress >= 0.5`),
    /// avoiding repeated Win32 `DwmSetWindowAttribute` + `EnumWindows` calls every animation frame.
    pub fn take_midpoint_dwm_sync(&mut self) -> bool {
        if !self.dwm_synced && self.progress >= 0.5 {
            self.dwm_synced = true;
            true
        } else {
            false
        }
    }

    #[inline]
    pub fn ease(t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        // Smooth cubic ease-in-out
        if t < 0.5 {
            4.0 * t * t * t
        } else {
            1.0 - (-2.0 * t + 2.0).powi(3) * 0.5
        }
    }

    #[inline]
    pub fn current_palette(&self) -> Palette {
        Palette::lerp(self.from_pal, self.to_pal, Self::ease(self.progress))
    }

    /// Advances the transition by `dt` seconds. Returns `Some(final_dark)` once finished.
    pub fn step(&mut self, dt: f32) -> Option<bool> {
        self.progress = (self.progress + dt / self.duration_secs.max(0.05)).clamp(0.0, 1.0);
        if self.progress >= 1.0 {
            Some(self.to_dark)
        } else {
            None
        }
    }
}

/// Renders a directional linear-gradient sweep originating from the Dark/Light button across the
/// full viewport (zero `BitBlt`, zero CPU pixel buffers, 3 GPU quads).
pub fn render_theme_transition_overlay(trans: ThemeTransition) -> impl IntoElement {
    div()
        .absolute()
        .inset_0()
        .child(
            canvas(
                move |bounds, _window, _cx| bounds,
                move |bounds, _, window, _cx| {
                    let w: f32 = bounds.size.width.into();
                    let h: f32 = bounds.size.height.into();
                    if w <= 8.0 || h <= 8.0 {
                        return;
                    }

                    let ox: f32 = trans.origin.x.into();
                    let oy: f32 = trans.origin.y.into();

                    // Point the linear gradient from the Dark/Light button toward the farthest corner
                    let corners = [(0.0_f32, 0.0_f32), (w, 0.0), (0.0, h), (w, h)];
                    let mut far = (0.0_f32, h);
                    let mut max_d2 = -1.0_f32;
                    for &(cx, cy) in &corners {
                        let d2 = (cx - ox).powi(2) + (cy - oy).powi(2);
                        if d2 > max_d2 {
                            max_d2 = d2;
                            far = (cx, cy);
                        }
                    }
                    let dx = far.0 - ox;
                    let dy = far.1 - oy;
                    // CSS linear-gradient angle: 0° = up, 90° = right, 180° = down, ~225° = top-right → bottom-left
                    let angle_deg = dx.atan2(-dy).to_degrees().rem_euclid(360.0);

                    let p = trans.progress.clamp(0.0, 1.0);
                    let e = ThemeTransition::ease(p);
                    // Sweep front travels smoothly from the Dark/Light button (-0.22) past the far corner (1.22)
                    let front = -0.22 + e * 1.44;

                    // 1. Directional retreating old-theme veil ahead of the sweep front so the button corner
                    //    visibly transitions first and sweeps across the full window cleanly.
                    let veil_alpha = 0.48 * (1.0 - e).powf(0.85);
                    if veil_alpha > 0.004 {
                        let s0 = (front - 0.24).clamp(0.0, 0.99);
                        let s1 = (front + 0.24).clamp(s0 + 0.01, 1.0);
                        window.paint_quad(fill(
                            bounds,
                            linear_gradient(
                                angle_deg,
                                linear_color_stop(trans.from_pal.bg.alpha(0.0), s0),
                                linear_color_stop(trans.from_pal.bg.alpha(veil_alpha), s1),
                            ),
                        ));
                    }

                    // 2. Soft glacial breath radiating diagonally from the button corner (zero hard-edge clamping)
                    let sheen_alpha =
                        (if trans.to_dark { 0.13 } else { 0.11 }) * (std::f32::consts::PI * p).sin();
                    if sheen_alpha > 0.004 {
                        let reach = front.clamp(0.06, 1.0);
                        let glow = trans.to_pal.accent;
                        window.paint_quad(fill(
                            bounds,
                            linear_gradient(
                                angle_deg,
                                linear_color_stop(glow.alpha(sheen_alpha), 0.0),
                                linear_color_stop(glow.alpha(0.0), reach),
                            ),
                        ));
                    }
                },
            )
            .size_full(),
        )
}

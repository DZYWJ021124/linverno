use std::sync::{Arc, OnceLock};

use gpui_kit::assets::IconName;
use gpui_kit::base::slider::SliderState;
use gpui_kit::base::{Slider as BaseSlider, SliderIndicator, SliderThumb, SliderTrack};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Icon, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::audio::engine::slider_to_db;
use crate::audio::{DsdMode, NormSource, format_gain_db};
use crate::fonts::{FONT_BRAND, FONT_MONO};
use crate::spectrum::ClipLevel;
use crate::stereo::AnalyzerViewMode;
use crate::theme::{Palette, lerp_color};
use crate::ui::{
    cool_shadow_base, glacial_popover_shadows, lerp_f32, mix_col, pal_darkness, recessed_bay_bg,
    recessed_bay_shadows, sliding_tab_thumb_style,
};
use crate::{LinvernoApp, Page};

static APP_ICO_BYTES: &[u8] = include_bytes!("../../assets/app.ico");

/// Extracts the largest embedded PNG entry from a standard Windows `.ico` container.
fn extract_ico_png_bytes(ico: &[u8]) -> Option<&[u8]> {
    if ico.len() < 6 {
        return None;
    }
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    let mut best: Option<(u32, &[u8])> = None;
    for i in 0..count {
        let base = 6 + i * 16;
        if base + 16 > ico.len() {
            break;
        }
        let w = if ico[base] == 0 { 256_u32 } else { ico[base] as u32 };
        let h = if ico[base + 1] == 0 { 256_u32 } else { ico[base + 1] as u32 };
        let sz = u32::from_le_bytes(ico[base + 8..base + 12].try_into().ok()?) as usize;
        let off = u32::from_le_bytes(ico[base + 12..base + 16].try_into().ok()?) as usize;
        if off + sz <= ico.len() && sz >= 8 && &ico[off..off + 4] == b"\x89PNG" {
            let area = w * h;
            if best.as_ref().is_none_or(|(b, _)| area > *b) {
                best = Some((area, &ico[off..off + sz]));
            }
        }
    }
    best.map(|(_, slice)| slice)
}

/// Decodes and caches the real `assets/app.ico` 256×256 PNG icon once at 128×128 BGRA so the
/// header emblem is pixel-identical to the Windows taskbar/executable icon at every DPI.
fn app_brand_icon() -> Option<Arc<RenderImage>> {
    static ICON: OnceLock<Option<Arc<RenderImage>>> = OnceLock::new();
    ICON.get_or_init(|| {
        let png = extract_ico_png_bytes(APP_ICO_BYTES)?;
        let dyn_img = image::load_from_memory(png).ok()?;
        let resized = dyn_img.resize(128, 128, image::imageops::FilterType::Lanczos3);
        let mut bgra = resized.to_rgba8();
        for pixel in bgra.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        Some(Arc::new(RenderImage::new(vec![image::Frame::new(bgra)])))
    })
    .clone()
}

/// Renders the exact embedded `assets/app.ico` official L'inverno application icon.
fn render_brand_emblem(pal: Palette) -> impl IntoElement {
    div()
        .size(px(30.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(if let Some(icon) = app_brand_icon() {
            img(ImageSource::Render(icon))
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        } else {
            Icon::new(IconName::Disc3)
                .size(px(22.0))
                .text_color(pal.accent)
                .into_any_element()
        })
}

/// Renders a recessed 3D physical studio glass LED jewel inside a strictly fixed 14×14 px box
/// (metallic socket bevel + domed glass lens + specular top-left highlight + soft ambient bloom
/// when illuminated, guaranteeing 0 px layout shift across Off / Lit states and continuous
/// interpolation throughout Dark/Light theme sweeps).
fn render_status_led(lit_color: Option<Hsla>, pal: Palette) -> impl IntoElement {
    canvas(
        move |bounds, _window, _cx| bounds,
        move |bounds, _, window, _cx| {
            let d = pal_darkness(pal);
            let ox: f32 = bounds.origin.x.into();
            let oy: f32 = bounds.origin.y.into();
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            let cx = ox + w * 0.5;
            let cy = oy + h * 0.5;

            let paint_disc = |window: &mut Window,
                              x: f32,
                              y: f32,
                              rw: f32,
                              rh: f32,
                              bg: Background,
                              bdr_w: f32,
                              bdr_col: Hsla| {
                window.paint_quad(PaintQuad {
                    bounds: Bounds::new(
                        point(px(x - rw), px(y - rh)),
                        size(px(rw * 2.0), px(rh * 2.0)),
                    ),
                    corner_radii: Corners::all(px(rw.max(rh))),
                    background: bg,
                    border_widths: if bdr_w > 0.0 {
                        Edges::all(px(bdr_w))
                    } else {
                        Edges::default()
                    },
                    border_color: bdr_col,
                    border_style: BorderStyle::Solid,
                });
            };

            // 1. Soft luminous ambient bloom when lit (contained strictly inside 14×14 px canvas)
            if let Some(col) = lit_color {
                paint_disc(
                    window,
                    cx,
                    cy,
                    6.8,
                    6.8,
                    col.alpha(lerp_f32(0.14, 0.16, d)).into(),
                    0.0,
                    transparent_black(),
                );
                paint_disc(
                    window,
                    cx,
                    cy,
                    5.5,
                    5.5,
                    col.alpha(lerp_f32(0.24, 0.30, d)).into(),
                    0.0,
                    transparent_black(),
                );
            }

            // 2. Machined recessed metallic socket bezel (top shadow -> bottom catch-light)
            let bezel_top = lerp_color(pal.muted.alpha(0.42), Hsla::black().alpha(0.74), d);
            let bezel_bot = lerp_color(Hsla::white().alpha(0.88), pal.muted.alpha(0.42), d);
            let bezel_bg = linear_gradient(
                180.0,
                linear_color_stop(bezel_top, 0.0),
                linear_color_stop(bezel_bot, 1.0),
            );
            paint_disc(window, cx, cy, 4.8, 4.8, bezel_bg, 0.0, transparent_black());

            // 3. 3D domed glass lens body
            if let Some(col) = lit_color {
                let dome_hi = lerp_color(col, Hsla::white(), 0.42);
                let dome_lo = lerp_color(col, Hsla::black(), 0.30);
                let dome_bg = linear_gradient(
                    145.0,
                    linear_color_stop(dome_hi, 0.0),
                    linear_color_stop(dome_lo, 1.0),
                );
                let rim_col = lerp_color(col, Hsla::black(), 0.38).alpha(0.65);
                paint_disc(window, cx, cy, 3.85, 3.85, dome_bg, 0.5, rim_col);

                // Inner incandescent core shifted slightly up-left for curved-lens depth
                let core_col = lerp_color(col, Hsla::white(), 0.62).alpha(0.62);
                paint_disc(
                    window,
                    cx - 0.55,
                    cy - 0.55,
                    2.2,
                    2.2,
                    core_col.into(),
                    0.0,
                    transparent_black(),
                );
            } else {
                let off_hi = lerp_color(rgb(0xa3b7ca).into(), rgb(0x111f31).into(), d);
                let off_lo = lerp_color(rgb(0xdbe6f0).into(), rgb(0x2b4566).into(), d);
                let off_bg = linear_gradient(
                    150.0,
                    linear_color_stop(off_hi, 0.0),
                    linear_color_stop(off_lo, 1.0),
                );
                let rim_col = lerp_color(pal.muted.alpha(0.35), Hsla::black().alpha(0.45), d);
                paint_disc(window, cx, cy, 3.85, 3.85, off_bg, 0.5, rim_col);
            }

            // 4. Crisp specular glass reflection highlight at upper-left of the dome
            let spec_alpha = if lit_color.is_some() {
                0.86
            } else {
                lerp_f32(0.58, 0.22, d)
            };
            paint_disc(
                window,
                cx - 1.25,
                cy - 1.35,
                1.25,
                0.85,
                Hsla::white().alpha(spec_alpha).into(),
                0.0,
                transparent_black(),
            );
        },
    )
    .size(px(14.0))
    .flex_shrink_0()
}

/// Renders a razor-sharp, studio-grade volume slider built on `gpui_kit::base` headless slider
/// primitives: integer pixel alignment (`6px` recessed rail + `14×14px` solid sculpted knob),
/// zero semi-transparent outer fringe blur, and no lingering gray focus ring when clicked.
fn render_volume_slider(
    vol_slider: &Entity<SliderState>,
    pal: Palette,
    disabled: bool,
    cx: &App,
) -> impl IntoElement {
    let pct = vol_slider.read(cx).percentage().end.clamp(0.0, 1.0);
    let d = pal_darkness(pal);
    let sh = cool_shadow_base(d);

    let rail_bg = mix_col(pal.track_bg, pal.line, lerp_f32(0.28, 0.14, d));
    let rail_shadows = vec![
        BoxShadow::new(px(0.0), px(1.0), sh.alpha(lerp_f32(0.16, 0.48, d)))
            .blur_radius(px(1.5))
            .inset(),
    ];

    let fill_start = if disabled {
        pal.muted.alpha(0.35)
    } else {
        pal.accent_dim
    };
    let fill_end = if disabled {
        pal.muted.alpha(0.45)
    } else {
        pal.accent
    };
    let fill_bg = linear_gradient(
        90.0,
        linear_color_stop(fill_start, 0.0),
        linear_color_stop(fill_end, 1.0),
    );

    let knob_top = if disabled {
        pal.muted
    } else {
        mix_col(pal.accent, Hsla::white(), lerp_f32(0.18, 0.28, d))
    };
    let knob_bot = if disabled {
        mix_col(pal.muted, Hsla::black(), 0.12)
    } else {
        mix_col(pal.accent, Hsla::black(), lerp_f32(0.08, 0.04, d))
    };
    let knob_hover_top = mix_col(pal.accent, Hsla::white(), lerp_f32(0.28, 0.42, d));
    let knob_hover_bot = mix_col(pal.accent, Hsla::white(), lerp_f32(0.04, 0.12, d));
    let knob_rim = lerp_color(rgb(0xffffff).into(), rgb(0xe4f9fc).into(), d);
    let knob_shadows = vec![
        BoxShadow::new(px(0.0), px(1.5), sh.alpha(lerp_f32(0.26, 0.62, d))).blur_radius(px(3.5)),
        BoxShadow::new(px(0.0), px(0.5), sh.alpha(lerp_f32(0.18, 0.45, d))).blur_radius(px(1.0)),
    ];
    let knob_hover_shadows = vec![
        BoxShadow::new(px(0.0), px(1.5), sh.alpha(lerp_f32(0.28, 0.64, d))).blur_radius(px(4.0)),
        BoxShadow::new(
            px(0.0),
            px(0.0),
            pal.accent.alpha(lerp_f32(0.28, 0.42, d)),
        )
        .blur_radius(px(6.0)),
    ];

    BaseSlider::new(vol_slider)
        .horizontal()
        .disabled(disabled)
        .accessibility_label("Output Gain")
        .w_full()
        .child(
            SliderTrack::new(vol_slider)
                .axis(Axis::Horizontal)
                .disabled(disabled)
                .w_full()
                .h(px(22.0))
                .flex()
                .items_center()
                .when(!disabled, |s| s.cursor_pointer())
                .child(
                    SliderIndicator::new(vol_slider)
                        .relative()
                        .w_full()
                        .h(px(6.0))
                        .rounded(px(3.0))
                        .bg(rail_bg)
                        .shadow(rail_shadows)
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left_0()
                                .w(relative(pct))
                                .rounded(px(3.0))
                                .bg(fill_bg),
                        )
                        .child(
                            SliderThumb::new(vol_slider)
                                .axis(Axis::Horizontal)
                                .start(false)
                                .disabled(disabled)
                                .absolute()
                                .top(px(-4.0))
                                .left(relative(pct))
                                .ml(px(-7.0))
                                .size(px(14.0))
                                .rounded(px(7.0))
                                .bg(linear_gradient(
                                    165.0,
                                    linear_color_stop(knob_top, 0.0),
                                    linear_color_stop(knob_bot, 1.0),
                                ))
                                .border(px(1.5))
                                .border_color(knob_rim)
                                .shadow(knob_shadows)
                                .when(!disabled, |this| {
                                    this.cursor_pointer().hover(move |s| {
                                        s.bg(linear_gradient(
                                            165.0,
                                            linear_color_stop(knob_hover_top, 0.0),
                                            linear_color_stop(knob_hover_bot, 1.0),
                                        ))
                                        .shadow(knob_hover_shadows.clone())
                                    })
                                }),
                        ),
                ),
        )
}

impl LinvernoApp {
    pub(crate) fn render_title_bar(
        &self,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let fps_cap = self.fps_cap;
        let db_floor = self.spectrum.db_floor;
        let analyzer_view = self.analyzer_view;
        let exclusive = self.exclusive;
        let dsd_mode = self.dsd_mode;
        let norm_on = self.norm_on;
        let norm_album_mode = self.norm_album_mode;
        let norm_target_lufs = self.norm_target_lufs;
        let av_sync_offset_ms = self.av_sync_offset_ms;
        let norm_menu_val = if !norm_on {
            "OFF".to_string()
        } else if self.snap.norm_source.has_gain() {
            format_gain_db(self.snap.norm_gain_db)
        } else if self.snap.norm_source == NormSource::Scanning {
            "SCAN…".to_string()
        } else if self.snap.norm_source == NormSource::BitstreamNa {
            "N/A".to_string()
        } else {
            format!("{} LUFS", norm_target_lufs as i32)
        };
        let av_sync_summary = if av_sync_offset_ms == 0 {
            "0 ms".to_string()
        } else {
            format!("{av_sync_offset_ms:+} ms")
        };
        let selected_dev_id = self.selected_device_id.clone();
        let entity = cx.entity().clone();
        let is_max = window.is_maximized();

        let e_menu = entity.clone();
        let settings_menu = Button::new("btn-settings")
            .ghost()
            .xsmall()
            .icon(Icon::new(IconName::SlidersHorizontal))
            .label("Settings")
            .dropdown_menu(move |menu, window, cx| {
                let live_devices = e_menu.read(cx).engine.devices();
                let cur_dev_label = selected_dev_id
                    .as_deref()
                    .and_then(|id| live_devices.iter().find(|d| d.id == id))
                    .map(|d| d.name.as_str())
                    .unwrap_or("Default");
                let cur_dev_short = if cur_dev_label.chars().count() > 16 {
                    let s: String = cur_dev_label.chars().take(15).collect();
                    format!("{s}…")
                } else {
                    cur_dev_label.to_string()
                };

                let e_dev = e_menu.clone();
                let sel_id = selected_dev_id.clone();
                let e_wasapi = e_menu.clone();
                let e_dsd = e_menu.clone();
                let e_view = e_menu.clone();
                let e_range = e_menu.clone();
                let e_fps = e_menu.clone();
                let e_rg = e_menu.clone();
                let e_sync = e_menu.clone();
                let e_imp = e_menu.clone();

                let fps_summary = if fps_cap == 0 {
                    "MAX".to_string()
                } else {
                    format!("{fps_cap} FPS")
                };

                menu.min_w(px(236.0))
                    .submenu(
                        format!("Output Device   ·   {cur_dev_short}"),
                        window,
                        cx,
                        move |mut sub, _, _| {
                            let e_def = e_dev.clone();
                            sub = sub.item(
                                PopupMenuItem::new("System Default")
                                    .checked(sel_id.is_none())
                                    .on_click(move |_, _, app| {
                                        e_def.update(app, |t, cx| {
                                            t.selected_device_id = None;
                                            t.engine.select_device(None);
                                            t.persist_settings();
                                            cx.notify();
                                        });
                                    }),
                            );
                            for dev in &live_devices {
                                let e_i = e_dev.clone();
                                let id_c = dev.id.clone();
                                let checked = sel_id.as_deref() == Some(dev.id.as_str());
                                sub = sub.item(
                                    PopupMenuItem::new(dev.name.clone())
                                        .checked(checked)
                                        .on_click(move |_, _, app| {
                                            let id_val = id_c.clone();
                                            e_i.update(app, |t, cx| {
                                                t.selected_device_id = Some(id_val.clone());
                                                t.engine.select_device(Some(id_val));
                                                t.persist_settings();
                                                cx.notify();
                                            });
                                        }),
                                );
                            }
                            let e_ref = e_dev.clone();
                            sub.separator().item(
                                PopupMenuItem::new("Refresh Devices").on_click(move |_, _, app| {
                                    e_ref.update(app, |t, cx| {
                                        t.engine.refresh_devices();
                                        t.devices = t.engine.devices();
                                        cx.notify();
                                    });
                                }),
                            )
                        },
                    )
                    .submenu(
                        format!(
                            "WASAPI Mode   ·   {}",
                            if exclusive { "Exclusive" } else { "Shared" }
                        ),
                        window,
                        cx,
                        move |sub, _, _| {
                            let e1 = e_wasapi.clone();
                            let e2 = e_wasapi.clone();
                            sub.item(
                                PopupMenuItem::new("Shared")
                                    .checked(!exclusive)
                                    .on_click(move |_, _, app| {
                                        e1.update(app, |t, cx| {
                                            t.exclusive = false;
                                            t.engine.set_exclusive(false);
                                            t.persist_settings();
                                            cx.notify();
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("Exclusive (Bit-Exact)")
                                    .checked(exclusive)
                                    .on_click(move |_, _, app| {
                                        e2.update(app, |t, cx| {
                                            t.exclusive = true;
                                            t.engine.set_exclusive(true);
                                            t.persist_settings();
                                            cx.notify();
                                        });
                                    }),
                            )
                        },
                    )
                    .submenu(
                        format!("DSD Output   ·   {}", dsd_mode.as_str()),
                        window,
                        cx,
                        move |sub, _, _| {
                            let ed1 = e_dsd.clone();
                            let ed2 = e_dsd.clone();
                            let ed3 = e_dsd.clone();
                            sub.item(
                                PopupMenuItem::new("DoP (DSD over PCM · Exclusive)")
                                    .checked(dsd_mode == DsdMode::Dop)
                                    .on_click(move |_, _, app| {
                                        ed1.update(app, |t, cx| {
                                            t.dsd_mode = DsdMode::Dop;
                                            t.engine.set_dsd_mode(DsdMode::Dop);
                                            t.persist_settings();
                                            cx.notify();
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("Native DSD (Direct · Exclusive)")
                                    .checked(dsd_mode == DsdMode::Native)
                                    .on_click(move |_, _, app| {
                                        ed2.update(app, |t, cx| {
                                            t.dsd_mode = DsdMode::Native;
                                            t.engine.set_dsd_mode(DsdMode::Native);
                                            t.persist_settings();
                                            cx.notify();
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("PCM (Software Decode)")
                                    .checked(dsd_mode == DsdMode::Pcm)
                                    .on_click(move |_, _, app| {
                                        ed3.update(app, |t, cx| {
                                            t.dsd_mode = DsdMode::Pcm;
                                            t.engine.set_dsd_mode(DsdMode::Pcm);
                                            t.persist_settings();
                                            cx.notify();
                                        });
                                    }),
                            )
                        },
                    )
                    .separator()
                    .submenu(
                        format!("Analyzer View   ·   {}", analyzer_view.short_label()),
                        window,
                        cx,
                        move |mut sub, _, _| {
                            for &mode in &AnalyzerViewMode::ALL {
                                let ev = e_view.clone();
                                sub = sub.item(
                                    PopupMenuItem::new(mode.label())
                                        .checked(analyzer_view == mode)
                                        .on_click(move |_, win, app| {
                                            ev.update(app, |t, cx| {
                                                t.set_analyzer_view(mode, win, cx);
                                            });
                                        }),
                                );
                            }
                            sub
                        },
                    )
                    .submenu(
                        format!("Spectrum Range   ·   {} dB", db_floor as i32),
                        window,
                        cx,
                        move |mut sub, _, _| {
                            for (lbl, val) in [
                                ("-60 dB", -60.0_f32),
                                ("-72 dB", -72.0_f32),
                                ("-96 dB", -96.0_f32),
                            ] {
                                let er = e_range.clone();
                                sub = sub.item(
                                    PopupMenuItem::new(lbl)
                                        .checked((db_floor - val).abs() < 0.5)
                                        .on_click(move |_, win, app| {
                                            er.update(app, |t, cx| {
                                                t.spectrum.set_db_floor(val);
                                                t.stereo.set_db_floor(val);
                                                t.persist_settings();
                                                t.ensure_raf(win, cx);
                                                cx.notify();
                                            });
                                        }),
                                );
                            }
                            sub
                        },
                    )
                    .submenu(
                        format!("Refresh Rate   ·   {fps_summary}"),
                        window,
                        cx,
                        move |mut sub, _, _| {
                            for (lbl, val) in [
                                ("30 FPS", 30_u32),
                                ("60 FPS", 60_u32),
                                ("90 FPS", 90_u32),
                                ("120 FPS", 120_u32),
                                ("MAX (Monitor)", 0_u32),
                            ] {
                                let ef = e_fps.clone();
                                sub = sub.item(
                                    PopupMenuItem::new(lbl)
                                        .checked(fps_cap == val)
                                        .on_click(move |_, _, app| {
                                            ef.update(app, |t, cx| {
                                                t.fps_cap = val;
                                                t.fps_budget_ms = 0.0;
                                                t.persist_settings();
                                                cx.notify();
                                            });
                                        }),
                                );
                            }
                            sub
                        },
                    )
                    .submenu(
                        format!("Loudness Norm   ·   {norm_menu_val}"),
                        window,
                        cx,
                        move |mut sub, _, _| {
                            let e_off = e_rg.clone();
                            sub = sub
                                .item(
                                    PopupMenuItem::new("OFF")
                                        .checked(!norm_on)
                                        .on_click(move |_, win, app| {
                                            e_off.update(app, |t, cx| {
                                                t.norm_on = false;
                                                let (g, p) = t.current_track_rg();
                                                t.engine.set_norm_gain(g, p, false);
                                                t.persist_settings();
                                                t.ensure_raf(win, cx);
                                                cx.notify();
                                            });
                                        }),
                                )
                                .separator();
                            for (lbl, lufs) in [
                                ("-18 LUFS (ReplayGain 2.0 · Dynamic)", -18.0_f64),
                                ("-16 LUFS (Apple Music · Balanced)", -16.0_f64),
                                ("-14 LUFS (Streaming · Louder)", -14.0_f64),
                            ] {
                                let er = e_rg.clone();
                                let checked = norm_on && (norm_target_lufs - lufs).abs() < 0.5;
                                sub = sub.item(
                                    PopupMenuItem::new(lbl)
                                        .checked(checked)
                                        .on_click(move |_, win, app| {
                                            er.update(app, |t, cx| {
                                                t.norm_on = true;
                                                t.norm_target_lufs = lufs;
                                                let (g, p) = t.current_track_rg();
                                                t.engine.set_norm_target_lufs(lufs);
                                                t.engine.set_norm_gain(g, p, true);
                                                t.persist_settings();
                                                t.ensure_raf(win, cx);
                                                cx.notify();
                                            });
                                        }),
                                );
                            }
                            let e_trk = e_rg.clone();
                            let e_alb = e_rg.clone();
                            sub.separator()
                                .item(
                                    PopupMenuItem::new("ReplayGain: Track Mode")
                                        .checked(!norm_album_mode)
                                        .on_click(move |_, win, app| {
                                            e_trk.update(app, |t, cx| {
                                                t.norm_album_mode = false;
                                                let (g, p) = t.current_track_rg();
                                                t.engine.set_norm_gain(g, p, t.norm_on);
                                                t.preloaded_for_seq = None;
                                                t.engine.clear_preload();
                                                t.persist_settings();
                                                t.ensure_raf(win, cx);
                                                cx.notify();
                                            });
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new("ReplayGain: Album Mode")
                                        .checked(norm_album_mode)
                                        .on_click(move |_, win, app| {
                                            e_alb.update(app, |t, cx| {
                                                t.norm_album_mode = true;
                                                let (g, p) = t.current_track_rg();
                                                t.engine.set_norm_gain(g, p, t.norm_on);
                                                t.preloaded_for_seq = None;
                                                t.engine.clear_preload();
                                                t.persist_settings();
                                                t.ensure_raf(win, cx);
                                                cx.notify();
                                            });
                                        }),
                                )
                        },
                    )
                    .submenu(
                        format!("A/V Sync Offset   ·   {av_sync_summary}"),
                        window,
                        cx,
                        move |mut sub, _, _| {
                            for (lbl, ms) in [
                                ("-50 ms (Lead)", -50_i32),
                                ("-25 ms", -25_i32),
                                ("0 ms (Wired DAC · Exact)", 0_i32),
                                ("+50 ms (Low-Latency Wireless)", 50_i32),
                                ("+100 ms (Bluetooth aptX)", 100_i32),
                                ("+150 ms (Bluetooth AAC/LDAC)", 150_i32),
                                ("+200 ms (Bluetooth SBC)", 200_i32),
                            ] {
                                let es = e_sync.clone();
                                sub = sub.item(
                                    PopupMenuItem::new(lbl)
                                        .checked(av_sync_offset_ms == ms)
                                        .on_click(move |_, win, app| {
                                            es.update(app, |t, cx| {
                                                t.av_sync_offset_ms = ms;
                                                t.engine.set_av_sync_offset_ms(ms);
                                                t.persist_settings();
                                                t.ensure_raf(win, cx);
                                                cx.notify();
                                            });
                                        }),
                                );
                            }
                            sub
                        },
                    )
                    .separator()
                    .submenu("Import Audio", window, cx, move |sub, _, _| {
                        let ef = e_imp.clone();
                        let ed = e_imp.clone();
                        sub.item(
                            PopupMenuItem::new("Add Files / Playlist / CUE…").on_click(
                                move |_, win, app| {
                                    ef.update(app, |t, cx| t.open_add_files_dialog(win, cx));
                                },
                            ),
                        )
                        .item(
                            PopupMenuItem::new("Add Folder…").on_click(move |_, win, app| {
                                ed.update(app, |t, cx| t.open_add_folder_dialog(win, cx));
                            }),
                        )
                    })
            });

        let win_btn = |id: &'static str,
                       icon: IconName,
                       area: WindowControlArea,
                       is_close: bool| {
            let hover_bg = if is_close {
                Hsla::from(rgb(0xc42b1c))
            } else {
                pal.panel_alt
            };
            let hover_fg = if is_close {
                Hsla::from(rgb(0xffffff))
            } else {
                pal.text
            };
            div()
                .id(id)
                .w(px(40.0))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(pal.muted)
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                .window_control_area(area)
                .child(Icon::new(icon).size(px(13.0)))
        };

        h_flex()
            .id("custom-title-bar")
            .flex_shrink_0()
            .w_full()
            .h(px(34.0))
            .pl(px(10.0))
            .bg(pal.title_bar.alpha(0.87))
            .border_b_1()
            .border_color(pal.line.alpha(0.65))
            .items_center()
            .child(h_flex().items_center().child(settings_menu))
            .child(
                div()
                    .id("title-drag-region")
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(
                h_flex().items_center().pr(px(6.0)).child(
                    Button::new("btn-theme")
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(if self.dark {
                            IconName::Moon
                        } else {
                            IconName::Sun
                        }))
                        .label(if self.dark { "Dark" } else { "Light" })
                        .on_click(cx.listener(|this, ev: &ClickEvent, win, cx| {
                            this.toggle_theme(Some(ev.position()), win, cx);
                        })),
                ),
            )
            .child(
                h_flex()
                    .h_full()
                    .items_center()
                    .child(win_btn(
                        "win-min",
                        IconName::WindowMinimize,
                        WindowControlArea::Min,
                        false,
                    ))
                    .child(win_btn(
                        "win-max",
                        if is_max {
                            IconName::WindowRestore
                        } else {
                            IconName::WindowMaximize
                        },
                        WindowControlArea::Max,
                        false,
                    ))
                    .child(win_btn(
                        "win-close",
                        IconName::WindowClose,
                        WindowControlArea::Close,
                        true,
                    )),
            )
    }

    pub(crate) fn render_header(&self, pal: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let is_bit_perfect = self.snap.is_bit_perfect;
        let vol_text = if is_bit_perfect {
            "DIRECT".to_string()
        } else {
            self.volume_db_text()
        };
        let vol_slider = self.vol_slider.clone();
        let e_vol_pop = cx.entity().clone();
        let sig_on = self.spectrum.rms > 0.012;
        let clip_lvl = self.spectrum.clip_level;

        let vol_trigger = Button::new("btn-vol")
            .ghost()
            .xsmall()
            .w(px(102.0))
            .font_family(FONT_MONO)
            .font_weight(FontWeight::BOLD)
            .icon(Icon::new(if !is_bit_perfect && self.volume_pct <= 0.5 {
                IconName::VolumeX
            } else {
                IconName::Volume2
            }))
            .label(vol_text.clone())
            .dropdown_caret(true);

        let vol_pop = div()
            .id("vol-wheel-region")
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, win, cx| {
                if this.snap.is_bit_perfect {
                    return;
                }
                let dy: f32 = ev.delta.pixel_delta(px(20.0)).y.into();
                if dy.abs() < 0.1 {
                    return;
                }
                let step = if dy > 0.0 { 2.0_f32 } else { -2.0_f32 };
                let next = (this.volume_pct + step).clamp(0.0, 100.0);
                if (next - this.volume_pct).abs() > 0.01 {
                    this.set_volume_with_slider(next, win, cx);
                }
            }))
            .child(
                Popover::new("vol-pop")
                    .anchor(Anchor::TopRight)
                    .appearance(false)
                    .trigger(vol_trigger)
                    .content(move |_, _, pop_cx| {
                        let live_vol_text = if is_bit_perfect {
                            "DIRECT".to_string()
                        } else {
                            let db = slider_to_db(vol_slider.read(pop_cx).value().end());
                            if !db.is_finite() {
                                "-∞ dB".to_string()
                            } else if db.abs() < 0.05 {
                                "0.0 dB".to_string()
                            } else {
                                format!("{db:.1} dB")
                            }
                        };
                        let e_wheel = e_vol_pop.clone();
                        v_flex()
                            .id("vol-pop-card")
                            .w(px(210.0))
                            .p(px(12.0))
                            .gap(px(8.0))
                            .bg(pal.panel)
                            .rounded(px(9.0))
                            .shadow(glacial_popover_shadows(pal))
                            .on_scroll(move |ev: &ScrollEvent, win, app| {
                                let dy: f32 = ev.delta.pixel_delta(px(20.0)).y.into();
                                if dy.abs() < 0.1 {
                                    return;
                                }
                                let step = if dy > 0.0 { 2.0_f32 } else { -2.0_f32 };
                                e_wheel.update(app, |this, cx| {
                                    if this.snap.is_bit_perfect {
                                        return;
                                    }
                                    let next = (this.volume_pct + step).clamp(0.0, 100.0);
                                    if (next - this.volume_pct).abs() > 0.01 {
                                        this.set_volume_with_slider(next, win, cx);
                                    }
                                });
                            })
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(div().text_xs().text_color(pal.muted).child("OUTPUT GAIN"))
                                    .child(
                                        div()
                                            .font_family(FONT_MONO)
                                            .text_xs()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(if is_bit_perfect {
                                                pal.amber
                                            } else {
                                                pal.accent
                                            })
                                            .child(live_vol_text),
                                    ),
                            )
                            .child(render_volume_slider(&vol_slider, pal, is_bit_perfect, pop_cx))
                            .when(is_bit_perfect, |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(pal.amber)
                                        .child("DSD Bit-Perfect · Use DAC volume"),
                                )
                            })
                    }),
            );

        const TAB_W: f32 = 86.0;
        const TAB_H: f32 = 25.0;
        const TAB_GAP: f32 = 3.0;
        const TAB_PAD: f32 = 3.0;
        let slide_pos = self.tab_slide_pos.clamp(0.0, 1.0);
        let (thumb_bg, thumb_shadows) = sliding_tab_thumb_style(pal);
        let thumb_left = TAB_PAD + slide_pos * (TAB_W + TAB_GAP);

        let tab_label = |id: &'static str, lbl: &'static str, target: Page, weight: f32| {
            let fg = mix_col(pal.muted, pal.accent, weight);
            let hover_fg = mix_col(pal.text, pal.accent, weight);
            div()
                .id(id)
                .w(px(TAB_W))
                .h(px(TAB_H))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .rounded(px(5.0))
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(fg)
                .hover(move |s| s.text_color(hover_fg))
                .on_click(cx.listener(move |this, _, win, cx| {
                    win.focus(&this.focus_handle, cx);
                    this.switch_page(target, win, cx);
                }))
                .child(lbl)
        };

        h_flex()
            .w_full()
            .px(px(22.0))
            .py(px(11.0))
            .bg(pal.bg.alpha(0.44))
            .justify_between()
            .items_center()
            .border_b_1()
            .border_color(pal.line.alpha(0.7))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(render_brand_emblem(pal))
                    .child(
                        div()
                            .font_family(FONT_BRAND)
                            .italic()
                            .font_weight(FontWeight::BOLD)
                            .text_size(px(30.0))
                            .line_height(px(36.0))
                            .pr(px(4.0))
                            .text_color(pal.accent)
                            .child("L'inverno"),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.muted)
                            .pt(px(6.0))
                            .child("OP. 8 NO. 4 · HI-RES AUDIO"),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(14.0))
                    .child(vol_pop)
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(render_status_led(sig_on.then_some(pal.accent), pal))
                            .child(
                                div()
                                    .font_family(FONT_MONO)
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if sig_on { pal.text } else { pal.muted })
                                    .child("SIG"),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(render_status_led(
                                match clip_lvl {
                                    ClipLevel::Clip => Some(pal.danger),
                                    ClipLevel::Warn => Some(pal.amber),
                                    ClipLevel::Off => None,
                                },
                                pal,
                            ))
                            .child(
                                div()
                                    .font_family(FONT_MONO)
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(match clip_lvl {
                                        ClipLevel::Clip => pal.danger,
                                        ClipLevel::Warn => pal.amber,
                                        ClipLevel::Off => pal.muted,
                                    })
                                    .child("CLIP"),
                            ),
                    )
                    .child(
                        div()
                            .relative()
                            .p(px(TAB_PAD))
                            .rounded(px(7.5))
                            .bg(recessed_bay_bg(pal))
                            .shadow(recessed_bay_shadows(pal))
                            // Smoothly sliding raised frost-cyan thumb
                            .child(
                                div()
                                    .absolute()
                                    .top(px(TAB_PAD))
                                    .left(px(thumb_left))
                                    .w(px(TAB_W))
                                    .h(px(TAB_H))
                                    .rounded(px(5.0))
                                    .bg(thumb_bg)
                                    .shadow(thumb_shadows),
                            )
                            // Interactive equal-width labels with crossfading colors
                            .child(
                                h_flex()
                                    .relative()
                                    .items_center()
                                    .gap(px(TAB_GAP))
                                    .child(tab_label(
                                        "tab-analyzer",
                                        "ANALYZER",
                                        Page::Analyzer,
                                        1.0 - slide_pos,
                                    ))
                                    .child(tab_label(
                                        "tab-library",
                                        "LIBRARY",
                                        Page::Library,
                                        slide_pos,
                                    )),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{APP_ICO_BYTES, extract_ico_png_bytes};

    #[test]
    fn extracts_embedded_256px_png_from_app_ico() {
        let png = extract_ico_png_bytes(APP_ICO_BYTES).expect("app.ico must contain 256px PNG");
        let img = image::load_from_memory(png).expect("valid PNG");
        assert_eq!((img.width(), img.height()), (256, 256));
    }
}

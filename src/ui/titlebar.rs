use std::sync::{Arc, OnceLock};

use gpui_kit::assets::IconName;
use gpui_kit::base::slider::SliderState;
use gpui_kit::base::{Slider as BaseSlider, SliderIndicator, SliderThumb, SliderTrack};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Icon, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::audio::{DsdMode, NormSource, format_gain_db};
use crate::fonts::{FONT_BRAND, FONT_MONO};
use crate::i18n::Lang;
use crate::library::PlaylistExportScope;
use crate::spectrum::{ClipLevel, SplitSpectrumStyle};
use crate::stereo::AnalyzerViewMode;
use crate::theme::Palette;
use crate::ui::{
    SegmentedToggleSpec, cool_shadow_base, format_volume_db, glacial_popover_shadows, lerp_f32,
    mix_col, pal_darkness, sliding_segmented_toggle,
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
            let bezel_top = mix_col(pal.muted.alpha(0.42), Hsla::black().alpha(0.74), d);
            let bezel_bot = mix_col(Hsla::white().alpha(0.88), pal.muted.alpha(0.42), d);
            let bezel_bg = linear_gradient(
                180.0,
                linear_color_stop(bezel_top, 0.0),
                linear_color_stop(bezel_bot, 1.0),
            );
            paint_disc(window, cx, cy, 4.8, 4.8, bezel_bg, 0.0, transparent_black());

            // 3. 3D domed glass lens body
            if let Some(col) = lit_color {
                let dome_hi = mix_col(col, Hsla::white(), 0.42);
                let dome_lo = mix_col(col, Hsla::black(), 0.30);
                let dome_bg = linear_gradient(
                    145.0,
                    linear_color_stop(dome_hi, 0.0),
                    linear_color_stop(dome_lo, 1.0),
                );
                let rim_col = mix_col(col, Hsla::black(), 0.38).alpha(0.65);
                paint_disc(window, cx, cy, 3.85, 3.85, dome_bg, 0.5, rim_col);

                // Inner incandescent core shifted slightly up-left for curved-lens depth
                let core_col = mix_col(col, Hsla::white(), 0.62).alpha(0.62);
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
                let off_hi = mix_col(rgb(0xa3b7ca).into(), rgb(0x111f31).into(), d);
                let off_lo = mix_col(rgb(0xdbe6f0).into(), rgb(0x2b4566).into(), d);
                let off_bg = linear_gradient(
                    150.0,
                    linear_color_stop(off_hi, 0.0),
                    linear_color_stop(off_lo, 1.0),
                );
                let rim_col = mix_col(pal.muted.alpha(0.35), Hsla::black().alpha(0.45), d);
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
    a11y_label: &'static str,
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
    let knob_rim = mix_col(rgb(0xffffff).into(), rgb(0xe4f9fc).into(), d);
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
        .accessibility_label(a11y_label)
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

const APP_OPUS_LABEL: &str = "Op.1 No.3";
const APP_GITHUB_URL: &str = "https://github.com/DZYWJ021124/linverno";

const SETTINGS_CHROME_H: f32 = 12.0; // p(5px) top+bottom + border_1() top+bottom
const SETTINGS_L1_ROW_H: f32 = 30.0;
const SETTINGS_L2_ROW_H: f32 = 28.0;
const SETTINGS_SEP_H: f32 = 9.0; // 1px divider + 4px top/bottom margin
const SETTINGS_FOOTER_H: f32 = 26.0;
const SETTINGS_L1_H: f32 = SETTINGS_CHROME_H
    + 11.0 * SETTINGS_L1_ROW_H
    + 3.0 * SETTINGS_SEP_H
    + SETTINGS_FOOTER_H; // 395.0 px

const SETTINGS_ROW_Y: [f32; 10] = [
    0.0,   // 0: Output Device
    30.0,  // 1: WASAPI Mode
    60.0,  // 2: DSD Output
    99.0,  // 3: Analyzer View       (after separator 1)
    129.0, // 4: Spectrum Range
    159.0, // 5: Refresh Rate
    189.0, // 6: Loudness Norm
    219.0, // 7: A/V Sync Offset
    258.0, // 8: Library & Playlists (after separator 2)
    288.0, // 9: Language
];

#[inline]
fn settings_sub_raw_height(rows: usize, seps: usize) -> f32 {
    SETTINGS_CHROME_H + rows as f32 * SETTINGS_L2_ROW_H + seps as f32 * SETTINGS_SEP_H
}

/// Clamps a Level-2 Settings submenu's top offset so its top stays >= 0 and its bottom edge
/// NEVER extends below the Level-1 Settings menu's bottom edge (`level1_h`).
#[inline]
fn clamp_submenu_top(row_y: f32, sub_h: f32, level1_h: f32) -> f32 {
    let clamped_h = sub_h.min(level1_h);
    row_y.clamp(0.0, (level1_h - clamped_h).max(0.0))
}

impl LinvernoApp {
    pub(crate) fn render_title_bar(
        &self,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let e_menu = cx.entity().clone();
        let e_menu_close = e_menu.clone();
        let is_max = window.is_maximized();
        let d_menu = pal_darkness(pal);
        let lang = self.lang;

        // Clamped two-pane Settings popover: all Level-2 flyouts stay strictly within Level-1's
        // vertical bounds (bottom-flushed when near the bottom, never overhanging below Level-1),
        // and all state is read lazily inside `.content(...)` so closed frames cost 0 allocations!
        let settings_menu = Popover::new("settings-menu-pop")
            .anchor(Anchor::TopLeft)
            .offset(px(4.0))
            .appearance(false)
            .on_open_change(move |is_open, _, app| {
                if !*is_open {
                    e_menu_close.update(app, |t, cx| {
                        if t.settings_submenu.is_some() {
                            t.settings_submenu = None;
                            cx.notify();
                        }
                    });
                }
            })
            .trigger(
                Button::new("btn-settings")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(IconName::SlidersHorizontal))
                    .label(lang.settings()),
            )
            .content(move |_, _, pop_cx| {
                let (
                    live_lang,
                    live_devices,
                    selected_dev_id,
                    fps_cap,
                    db_floor,
                    analyzer_view,
                    split_style,
                    exclusive,
                    dsd_mode,
                    norm_on,
                    norm_album_mode,
                    norm_target_lufs,
                    av_sync_offset_ms,
                    norm_menu_val,
                    has_tracks,
                    minimize_to_tray,
                    active_sub,
                ) = {
                    let s = e_menu.read(pop_cx);
                    let l = s.lang;
                    let norm_val = if !s.norm_on {
                        l.pick("OFF", "关闭").to_string()
                    } else if s.snap.norm_source.has_gain() {
                        format_gain_db(s.snap.norm_gain_db)
                    } else if s.snap.norm_source == NormSource::Scanning {
                        l.pick("SCAN…", "扫描中…").to_string()
                    } else if s.snap.norm_source == NormSource::BitstreamNa {
                        l.pick("N/A", "不适用").to_string()
                    } else {
                        format!("{} LUFS", s.norm_target_lufs as i32)
                    };
                    (
                        l,
                        s.engine.devices(),
                        s.selected_device_id.clone(),
                        s.fps_cap,
                        s.spectrum.db_floor,
                        s.analyzer_view,
                        s.split_style,
                        s.exclusive,
                        s.dsd_mode,
                        s.norm_on,
                        s.norm_album_mode,
                        s.norm_target_lufs,
                        s.av_sync_offset_ms,
                        norm_val,
                        !s.tracks.is_empty(),
                        s.minimize_to_tray,
                        s.settings_submenu,
                    )
                };

                let av_sync_summary = if av_sync_offset_ms == 0 {
                    "0 ms".to_string()
                } else {
                    format!("{av_sync_offset_ms:+} ms")
                };
                let cur_dev_label = selected_dev_id
                    .as_deref()
                    .and_then(|id| live_devices.iter().find(|d| d.id == id))
                    .map(|d| d.name.as_str())
                    .unwrap_or(live_lang.pick("Default", "默认"))
                    .to_string();
                let fps_summary = if fps_cap == 0 {
                    "MAX".to_string()
                } else {
                    format!("{fps_cap} FPS")
                };

                let hover_bg = mix_col(pal.panel, pal.accent, lerp_f32(0.08, 0.14, d_menu));
                let active_bg = mix_col(pal.panel, pal.accent, lerp_f32(0.13, 0.20, d_menu));
                let card_border = pal.line.alpha(lerp_f32(0.95, 0.85, d_menu));
                let sep_line = move || {
                    div()
                        .w_full()
                        .my(px(4.0))
                        .h(px(1.0))
                        .flex_shrink_0()
                        .bg(pal.line.alpha(0.65))
                };

                let categories: [(usize, &'static str, Option<String>); 10] = [
                    (
                        0,
                        live_lang.pick("Output Device", "输出设备"),
                        Some(cur_dev_label),
                    ),
                    (
                        1,
                        live_lang.pick("WASAPI Mode", "WASAPI 模式"),
                        Some(
                            if exclusive {
                                live_lang.pick("Exclusive", "独占")
                            } else {
                                live_lang.pick("Shared", "共享")
                            }
                            .to_string(),
                        ),
                    ),
                    (
                        2,
                        live_lang.pick("DSD Output", "DSD 输出"),
                        Some(dsd_mode.as_str().to_string()),
                    ),
                    (
                        3,
                        live_lang.pick("Analyzer View", "分析仪视图"),
                        Some(analyzer_view.short_label().to_string()),
                    ),
                    (
                        4,
                        live_lang.pick("Spectrum Range", "频谱量程"),
                        Some(format!("{} dB", db_floor as i32)),
                    ),
                    (
                        5,
                        live_lang.pick("Refresh Rate", "刷新率"),
                        Some(fps_summary),
                    ),
                    (
                        6,
                        live_lang.pick("Loudness Norm", "响度归一化"),
                        Some(norm_menu_val),
                    ),
                    (
                        7,
                        live_lang.pick("A/V Sync Offset", "音画同步偏移"),
                        Some(av_sync_summary),
                    ),
                    (8, live_lang.pick("Library & Playlists", "曲库与播放列表"), None),
                    (
                        9,
                        live_lang.pick("Language", "语言"),
                        Some(live_lang.native_name().to_string()),
                    ),
                ];

                let mut l1 = v_flex()
                    .id("settings-l1-card")
                    .w(px(252.0))
                    .h(px(SETTINGS_L1_H))
                    .flex_shrink_0()
                    .p(px(5.0))
                    .bg(pal.panel)
                    .border_1()
                    .border_color(card_border)
                    .rounded(px(8.0))
                    .shadow(glacial_popover_shadows(pal))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

                for (idx, title, summary) in categories {
                    if idx == 3 || idx == 8 {
                        l1 = l1.child(sep_line());
                    }
                    let is_active = active_sub == Some(idx);
                    let e_hov = e_menu.clone();
                    let e_clk = e_menu.clone();
                    l1 = l1.child(
                        h_flex()
                            .id(("settings-cat", idx))
                            .w_full()
                            .h(px(SETTINGS_L1_ROW_H))
                            .flex_shrink_0()
                            .px(px(9.0))
                            .rounded(px(5.0))
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .cursor_pointer()
                            .when(is_active, |r| r.bg(active_bg))
                            .hover(move |s| s.bg(if is_active { active_bg } else { hover_bg }))
                            .on_hover(pop_cx.listener(move |_, hovered: &bool, _, cx| {
                                if *hovered && e_hov.read(cx).settings_submenu != Some(idx) {
                                    e_hov.update(cx, |t, cx| {
                                        t.settings_submenu = Some(idx);
                                        cx.notify();
                                    });
                                    cx.notify();
                                }
                            }))
                            .on_click(pop_cx.listener(move |_, _, _, cx| {
                                if e_clk.read(cx).settings_submenu != Some(idx) {
                                    e_clk.update(cx, |t, cx| {
                                        t.settings_submenu = Some(idx);
                                        cx.notify();
                                    });
                                    cx.notify();
                                }
                            }))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(12.5))
                                            .font_weight(if is_active {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if is_active { pal.accent } else { pal.text })
                                            .child(title),
                                    )
                                    .when_some(summary, |row, val| {
                                        row.child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(pal.muted.alpha(0.75))
                                                .child("·"),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .truncate()
                                                .text_size(px(12.0))
                                                .text_color(if is_active {
                                                    pal.accent
                                                } else {
                                                    pal.muted
                                                })
                                                .child(val),
                                        )
                                    }),
                            )
                            .child(
                                Icon::new(IconName::ChevronRight)
                                    .size(px(12.0))
                                    .flex_shrink_0()
                                    .text_color(if is_active { pal.accent } else { pal.muted }),
                            ),
                    );
                }

                // Direct toggle row: Minimize to System Tray (no submenu needed)
                let e_tray_hov = e_menu.clone();
                let e_tray_clk = e_menu.clone();
                l1 = l1
                    .child(
                        h_flex()
                            .id("settings-minimize-tray")
                            .w_full()
                            .h(px(SETTINGS_L1_ROW_H))
                            .flex_shrink_0()
                            .px(px(9.0))
                            .rounded(px(5.0))
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_hover(pop_cx.listener(move |_, hovered: &bool, _, cx| {
                                if *hovered && e_tray_hov.read(cx).settings_submenu.is_some() {
                                    e_tray_hov.update(cx, |t, cx| {
                                        t.settings_submenu = None;
                                        cx.notify();
                                    });
                                    cx.notify();
                                }
                            }))
                            .on_click(pop_cx.listener(move |_, _, _, cx| {
                                e_tray_clk.update(cx, |t, cx| {
                                    t.set_minimize_to_tray(!t.minimize_to_tray, cx);
                                });
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(pal.text)
                                    .child(live_lang.pick("Close to Tray", "关闭时最小化到托盘")),
                            )
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(1.5))
                                    .rounded(px(4.0))
                                    .bg(if minimize_to_tray {
                                        pal.accent_soft
                                    } else {
                                        pal.panel_alt.alpha(0.75)
                                    })
                                    .when(live_lang == Lang::En, |d| d.font_family(FONT_MONO))
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(if minimize_to_tray {
                                        pal.accent
                                    } else {
                                        pal.muted
                                    })
                                    .child(if minimize_to_tray {
                                        live_lang.pick("ON", "开启")
                                    } else {
                                        live_lang.pick("OFF", "关闭")
                                    }),
                            ),
                    )
                    .child(sep_line())
                    // Subtle version & GitHub repository footer
                    .child(
                        h_flex()
                            .id("settings-version-footer")
                            .w_full()
                            .h(px(SETTINGS_FOOTER_H))
                            .flex_shrink_0()
                            .px(px(9.0))
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .font_family(FONT_MONO)
                                    .text_size(px(10.0))
                                    .text_color(pal.muted.alpha(0.85))
                                    .child(format!(
                                        "{APP_OPUS_LABEL} · v{}",
                                        env!("CARGO_PKG_VERSION")
                                    )),
                            )
                            .child(
                                h_flex()
                                    .id("settings-open-github")
                                    .cursor_pointer()
                                    .items_center()
                                    .gap(px(3.5))
                                    .px(px(5.0))
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(pal.muted)
                                    .hover(move |s| s.bg(hover_bg).text_color(pal.accent))
                                    .on_click(pop_cx.listener(|state, _, win, cx| {
                                        cx.open_url(APP_GITHUB_URL);
                                        state.dismiss(win, cx);
                                    }))
                                    .child("GitHub")
                                    .child(Icon::new(IconName::ExternalLink).size(px(10.0))),
                            ),
                    );

                // Helper for Level-2 rows with consistent 28px height, left check slot, and optional shortcut hint
                let sub_row = |id_key: (&'static str, usize),
                               label: String,
                               shortcut: Option<&'static str>,
                               checked: bool,
                               enabled: bool| {
                    h_flex()
                        .id(id_key)
                        .w_full()
                        .h(px(SETTINGS_L2_ROW_H))
                        .flex_shrink_0()
                        .px(px(8.0))
                        .rounded(px(5.0))
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .when(enabled, |r| {
                            r.cursor_pointer().hover(move |s| s.bg(hover_bg))
                        })
                        .when(!enabled, |r| r.opacity(0.42))
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w(px(0.0))
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .w(px(14.0))
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .when(checked, |c| {
                                            c.child(
                                                Icon::new(IconName::Check)
                                                    .size(px(12.5))
                                                    .text_color(pal.accent),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(12.5))
                                        .font_weight(if checked {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if checked { pal.accent } else { pal.text })
                                        .child(label),
                                ),
                        )
                        .when_some(shortcut, |r, sc| {
                            r.child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(FONT_MONO)
                                    .text_size(px(10.5))
                                    .text_color(pal.muted)
                                    .child(sc),
                            )
                        })
                };

                let sub_panel: Option<AnyElement> = active_sub.map(|sub_idx| {
                    let (rows, seps, min_w, body) = match sub_idx {
                        0 => {
                            let mut b = v_flex().w_full();
                            let e_def = e_menu.clone();
                            b = b.child(
                                sub_row(
                                    ("set-dev", 0),
                                    live_lang.pick("System Default", "系统默认").to_string(),
                                    None,
                                    selected_dev_id.is_none(),
                                    true,
                                )
                                .on_click(pop_cx.listener(move |state, _, win, cx| {
                                    e_def.update(cx, |t, cx| {
                                        t.selected_device_id = None;
                                        t.engine.select_device(None);
                                        t.settings_submenu = None;
                                        t.persist_settings();
                                        cx.notify();
                                    });
                                    state.dismiss(win, cx);
                                })),
                            );
                            for (di, dev) in live_devices.iter().enumerate() {
                                let e_i = e_menu.clone();
                                let id_c = dev.id.clone();
                                let checked = selected_dev_id.as_deref() == Some(dev.id.as_str());
                                b = b.child(
                                    sub_row(
                                        ("set-dev", di + 1),
                                        dev.name.clone(),
                                        None,
                                        checked,
                                        true,
                                    )
                                    .on_click(pop_cx.listener(move |state, _, win, cx| {
                                        let id_val = id_c.clone();
                                        e_i.update(cx, |t, cx| {
                                            t.selected_device_id = Some(id_val.clone());
                                            t.engine.select_device(Some(id_val));
                                            t.settings_submenu = None;
                                            t.persist_settings();
                                            cx.notify();
                                        });
                                        state.dismiss(win, cx);
                                    })),
                                );
                            }
                            let e_ref = e_menu.clone();
                            b = b.child(sep_line()).child(
                                sub_row(
                                    ("set-dev-ref", 0),
                                    live_lang.pick("Refresh Devices", "刷新设备列表").to_string(),
                                    None,
                                    false,
                                    true,
                                )
                                .on_click(pop_cx.listener(move |_, _, _, cx| {
                                    e_ref.update(cx, |t, cx| {
                                        t.engine.refresh_devices();
                                        cx.notify();
                                    });
                                    cx.notify();
                                })),
                            );
                            (2 + live_devices.len(), 1, 240.0_f32, b)
                        }
                        1 => {
                            let e1 = e_menu.clone();
                            let e2 = e_menu.clone();
                            let b = v_flex()
                                .w_full()
                                .child(
                                    sub_row(
                                        ("set-wasapi", 0),
                                        live_lang
                                            .pick("Shared", "共享模式 (Shared)")
                                            .to_string(),
                                        None,
                                        !exclusive,
                                        true,
                                    )
                                    .on_click(pop_cx.listener(move |state, _, win, cx| {
                                        e1.update(cx, |t, cx| {
                                            t.exclusive = false;
                                            t.engine.set_exclusive(false);
                                            t.settings_submenu = None;
                                            t.persist_settings();
                                            cx.notify();
                                        });
                                        state.dismiss(win, cx);
                                    })),
                                )
                                .child(
                                    sub_row(
                                        ("set-wasapi", 1),
                                        live_lang
                                            .pick("Exclusive", "独占模式 (Exclusive)")
                                            .to_string(),
                                        None,
                                        exclusive,
                                        true,
                                    )
                                    .on_click(pop_cx.listener(move |state, _, win, cx| {
                                        e2.update(cx, |t, cx| {
                                            t.exclusive = true;
                                            t.engine.set_exclusive(true);
                                            t.settings_submenu = None;
                                            t.persist_settings();
                                            cx.notify();
                                        });
                                        state.dismiss(win, cx);
                                    })),
                                );
                            (
                                2,
                                0,
                                if live_lang == Lang::Zh { 188.0_f32 } else { 148.0_f32 },
                                b,
                            )
                        }
                        2 => {
                            let mut b = v_flex().w_full();
                            for (i, (lbl, mode)) in [
                                ("DoP", DsdMode::Dop),
                                ("Native DSD", DsdMode::Native),
                                ("PCM", DsdMode::Pcm),
                            ]
                            .into_iter()
                            .enumerate()
                            {
                                let ed = e_menu.clone();
                                b = b.child(
                                    sub_row(
                                        ("set-dsd", i),
                                        lbl.to_string(),
                                        None,
                                        dsd_mode == mode,
                                        true,
                                    )
                                    .on_click(pop_cx.listener(move |state, _, win, cx| {
                                        ed.update(cx, |t, cx| {
                                            t.dsd_mode = mode;
                                            t.engine.set_dsd_mode(mode);
                                            t.settings_submenu = None;
                                            t.persist_settings();
                                            cx.notify();
                                        });
                                        state.dismiss(win, cx);
                                    })),
                                );
                            }
                            (3, 0, 148.0_f32, b)
                        }
                        3 => {
                            let mut b = v_flex().w_full();
                            for (i, &mode) in AnalyzerViewMode::ALL.iter().enumerate() {
                                let ev = e_menu.clone();
                                b = b.child(
                                    sub_row(
                                        ("set-view", i),
                                        mode.label_for(live_lang).to_string(),
                                        None,
                                        analyzer_view == mode,
                                        true,
                                    )
                                    .on_click(pop_cx.listener(move |state, _, win, cx| {
                                        ev.update(cx, |t, cx| {
                                            t.settings_submenu = None;
                                            t.set_analyzer_view(mode, win, cx);
                                        });
                                        state.dismiss(win, cx);
                                    })),
                                );
                            }
                            b = b.child(sep_line());
                            for (j, (lbl, style)) in [
                                (
                                    live_lang.pick("SPLIT: 155 Bars", "SPLIT：155 段柱状 (BARS)"),
                                    SplitSpectrumStyle::Bars,
                                ),
                                (
                                    live_lang.pick("SPLIT: Hi-Res FFT", "SPLIT：高精度 FFT 曲线"),
                                    SplitSpectrumStyle::Fft,
                                ),
                            ]
                            .into_iter()
                            .enumerate()
                            {
                                let es = e_menu.clone();
                                b = b.child(
                                    sub_row(
                                        ("set-split-style", j),
                                        lbl.to_string(),
                                        None,
                                        split_style == style,
                                        true,
                                    )
                                    .on_click(pop_cx.listener(move |state, _, win, cx| {
                                        es.update(cx, |t, cx| {
                                            t.settings_submenu = None;
                                            t.set_split_style(style, win, cx);
                                            if t.analyzer_view != AnalyzerViewMode::Split {
                                                t.set_analyzer_view(AnalyzerViewMode::Split, win, cx);
                                            }
                                        });
                                        state.dismiss(win, cx);
                                    })),
                                );
                            }
                            (AnalyzerViewMode::ALL.len() + 2, 1, 232.0_f32, b)
                        }
                        4 => {
                            let mut b = v_flex().w_full();
                            for (i, (lbl, val)) in [
                                ("-60 dB", -60.0_f32),
                                ("-72 dB", -72.0_f32),
                                ("-96 dB", -96.0_f32),
                            ]
                            .into_iter()
                            .enumerate()
                            {
                                let er = e_menu.clone();
                                b = b.child(
                                    sub_row(
                                        ("set-range", i),
                                        lbl.to_string(),
                                        None,
                                        (db_floor - val).abs() < 0.5,
                                        true,
                                    )
                                    .on_click(pop_cx.listener(move |state, _, win, cx| {
                                        er.update(cx, |t, cx| {
                                            t.spectrum.set_db_floor(val);
                                            t.stereo.set_db_floor(val);
                                            t.settings_submenu = None;
                                            t.persist_settings();
                                            t.ensure_raf(win, cx);
                                            cx.notify();
                                        });
                                        state.dismiss(win, cx);
                                    })),
                                );
                            }
                            (3, 0, 148.0_f32, b)
                        }
                        5 => {
                            let mut b = v_flex().w_full();
                            for (i, (lbl, val)) in [
                                ("30 FPS", 30_u32),
                                ("60 FPS", 60_u32),
                                ("90 FPS", 90_u32),
                                ("120 FPS", 120_u32),
                                ("MAX", 0_u32),
                            ]
                            .into_iter()
                            .enumerate()
                            {
                                let ef = e_menu.clone();
                                b = b.child(
                                    sub_row(
                                        ("set-fps", i),
                                        lbl.to_string(),
                                        None,
                                        fps_cap == val,
                                        true,
                                    )
                                    .on_click(pop_cx.listener(move |state, _, win, cx| {
                                        ef.update(cx, |t, cx| {
                                            t.fps_cap = val;
                                            t.fps_budget_ms = 0.0;
                                            t.engine.set_refresh_rate_hz(val);
                                            t.settings_submenu = None;
                                            t.persist_settings();
                                            cx.notify();
                                        });
                                        state.dismiss(win, cx);
                                    })),
                                );
                            }
                            (5, 0, 132.0_f32, b)
                        }
                        6 => {
                            let e_off = e_menu.clone();
                            let e_trk = e_menu.clone();
                            let e_alb = e_menu.clone();
                            let mut b = v_flex()
                                .w_full()
                                .child(
                                    sub_row(
                                        ("set-rg", 0),
                                        live_lang.pick("OFF", "关闭").to_string(),
                                        None,
                                        !norm_on,
                                        true,
                                    )
                                    .on_click(pop_cx.listener(move |state, _, win, cx| {
                                        e_off.update(cx, |t, cx| {
                                            t.norm_on = false;
                                            let (g, p) = t.current_track_rg();
                                            t.engine.set_norm_gain(g, p, false);
                                            t.settings_submenu = None;
                                            t.persist_settings();
                                            t.ensure_raf(win, cx);
                                            cx.notify();
                                        });
                                        state.dismiss(win, cx);
                                    })),
                                )
                                .child(sep_line());
                            for (i, (lbl, lufs)) in [
                                ("-18 LUFS", -18.0_f64),
                                ("-16 LUFS", -16.0_f64),
                                ("-14 LUFS", -14.0_f64),
                            ]
                            .into_iter()
                            .enumerate()
                            {
                                let er = e_menu.clone();
                                let checked = norm_on && (norm_target_lufs - lufs).abs() < 0.5;
                                b = b.child(
                                    sub_row(("set-rg", i + 1), lbl.to_string(), None, checked, true)
                                        .on_click(pop_cx.listener(move |state, _, win, cx| {
                                            er.update(cx, |t, cx| {
                                                t.norm_on = true;
                                                t.norm_target_lufs = lufs;
                                                let (g, p) = t.current_track_rg();
                                                t.engine.set_norm_target_lufs(lufs);
                                                t.engine.set_norm_gain(g, p, true);
                                                t.settings_submenu = None;
                                                t.persist_settings();
                                                t.ensure_raf(win, cx);
                                                cx.notify();
                                            });
                                            state.dismiss(win, cx);
                                        })),
                                );
                            }
                            b = b
                                .child(sep_line())
                                .child(
                                    sub_row(
                                        ("set-rg", 4),
                                        live_lang
                                            .pick("Track Gain", "单曲增益 (Track)")
                                            .to_string(),
                                        None,
                                        !norm_album_mode,
                                        true,
                                    )
                                    .on_click(pop_cx.listener(move |state, _, win, cx| {
                                        e_trk.update(cx, |t, cx| {
                                            t.norm_album_mode = false;
                                            let (g, p) = t.current_track_rg();
                                            t.engine.set_norm_gain(g, p, t.norm_on);
                                            t.preloaded_for_seq = None;
                                            t.engine.clear_preload();
                                            t.settings_submenu = None;
                                            t.persist_settings();
                                            t.ensure_raf(win, cx);
                                            cx.notify();
                                        });
                                        state.dismiss(win, cx);
                                    })),
                                )
                                .child(
                                    sub_row(
                                        ("set-rg", 5),
                                        live_lang
                                            .pick("Album Gain", "专辑增益 (Album)")
                                            .to_string(),
                                        None,
                                        norm_album_mode,
                                        true,
                                    )
                                    .on_click(pop_cx.listener(move |state, _, win, cx| {
                                        e_alb.update(cx, |t, cx| {
                                            t.norm_album_mode = true;
                                            let (g, p) = t.current_track_rg();
                                            t.engine.set_norm_gain(g, p, t.norm_on);
                                            t.preloaded_for_seq = None;
                                            t.engine.clear_preload();
                                            t.settings_submenu = None;
                                            t.persist_settings();
                                            t.ensure_raf(win, cx);
                                            cx.notify();
                                        });
                                        state.dismiss(win, cx);
                                    })),
                                );
                            (
                                6,
                                2,
                                if live_lang == Lang::Zh { 174.0_f32 } else { 152.0_f32 },
                                b,
                            )
                        }
                        7 => {
                            let mut b = v_flex().w_full();
                            for (i, (lbl, ms)) in [
                                ("-50 ms", -50_i32),
                                ("-25 ms", -25_i32),
                                ("0 ms", 0_i32),
                                ("+50 ms", 50_i32),
                                ("+100 ms", 100_i32),
                                ("+150 ms", 150_i32),
                                ("+200 ms", 200_i32),
                            ]
                            .into_iter()
                            .enumerate()
                            {
                                let es = e_menu.clone();
                                b = b.child(
                                    sub_row(
                                        ("set-sync", i),
                                        lbl.to_string(),
                                        None,
                                        av_sync_offset_ms == ms,
                                        true,
                                    )
                                    .on_click(pop_cx.listener(move |state, _, win, cx| {
                                        es.update(cx, |t, cx| {
                                            t.av_sync_offset_ms = ms;
                                            t.engine.set_av_sync_offset_ms(ms);
                                            t.settings_submenu = None;
                                            t.persist_settings();
                                            t.ensure_raf(win, cx);
                                            cx.notify();
                                        });
                                        state.dismiss(win, cx);
                                    })),
                                );
                            }
                            (7, 0, 128.0_f32, b)
                        }
                        8 => {
                            let ef = e_menu.clone();
                            let ed = e_menu.clone();
                            let ent = e_menu.clone();
                            let el = e_menu.clone();
                            let ei = e_menu.clone();
                            let ex = e_menu.clone();
                            let export_row = sub_row(
                                ("set-lib", 5),
                                live_lang
                                    .pick(
                                        "Export Current Playlist…",
                                        "导出当前歌单为播放列表…",
                                    )
                                    .to_string(),
                                Some("Ctrl+S"),
                                false,
                                has_tracks,
                            );
                            let export_row = if has_tracks {
                                export_row.on_click(pop_cx.listener(move |state, _, win, cx| {
                                    ex.update(cx, |t, cx| {
                                        t.settings_submenu = None;
                                        t.open_export_playlist_dialog(
                                            PlaylistExportScope::FullLibrary,
                                            None,
                                            win,
                                            cx,
                                        );
                                    });
                                    state.dismiss(win, cx);
                                }))
                            } else {
                                export_row
                            };
                            let b = v_flex()
                                .w_full()
                                .child(
                                    sub_row(
                                        ("set-lib", 0),
                                        live_lang
                                            .pick(
                                                "Add Files / Playlist / CUE…",
                                                "添加文件 / 播放列表 / CUE…",
                                            )
                                            .to_string(),
                                        None,
                                        false,
                                        true,
                                    )
                                    .on_click(pop_cx.listener(move |state, _, win, cx| {
                                        ef.update(cx, |t, cx| {
                                            t.settings_submenu = None;
                                            t.open_add_files_dialog(win, cx);
                                        });
                                        state.dismiss(win, cx);
                                    })),
                                )
                                .child(
                                    sub_row(
                                        ("set-lib", 1),
                                        live_lang.pick("Add Folder…", "添加文件夹…").to_string(),
                                        None,
                                        false,
                                        true,
                                    )
                                    .on_click(pop_cx.listener(move |state, _, win, cx| {
                                        ed.update(cx, |t, cx| {
                                            t.settings_submenu = None;
                                            t.open_add_folder_dialog(win, cx);
                                        });
                                        state.dismiss(win, cx);
                                    })),
                                )
                                .child(sep_line())
                                .child(
                                    sub_row(
                                        ("set-lib", 2),
                                        live_lang
                                            .pick(
                                                "New Playlist Tab from File…",
                                                "从播放列表新建歌单…",
                                            )
                                            .to_string(),
                                        None,
                                        false,
                                        true,
                                    )
                                    .on_click(pop_cx.listener(move |state, _, win, cx| {
                                        ent.update(cx, |t, cx| {
                                            t.settings_submenu = None;
                                            t.open_new_playlist_from_file_dialog(win, cx);
                                        });
                                        state.dismiss(win, cx);
                                    })),
                                )
                                .child(
                                    sub_row(
                                        ("set-lib", 3),
                                        live_lang
                                            .pick(
                                                "Replace Current from File…",
                                                "从文件替换当前歌单…",
                                            )
                                            .to_string(),
                                        Some("Ctrl+Shift+O"),
                                        false,
                                        true,
                                    )
                                    .on_click(pop_cx.listener(move |state, _, win, cx| {
                                        el.update(cx, |t, cx| {
                                            t.settings_submenu = None;
                                            t.open_load_playlist_as_library_dialog(win, cx);
                                        });
                                        state.dismiss(win, cx);
                                    })),
                                )
                                .child(
                                    sub_row(
                                        ("set-lib", 4),
                                        live_lang
                                            .pick(
                                                "Import Playlist (Append)…",
                                                "导入播放列表（追加）…",
                                            )
                                            .to_string(),
                                        None,
                                        false,
                                        true,
                                    )
                                    .on_click(pop_cx.listener(move |state, _, win, cx| {
                                        ei.update(cx, |t, cx| {
                                            t.settings_submenu = None;
                                            t.open_import_playlist_dialog(win, cx);
                                        });
                                        state.dismiss(win, cx);
                                    })),
                                )
                                .child(export_row);
                            (6, 1, 296.0_f32, b)
                        }
                        _ => {
                            let mut b = v_flex().w_full();
                            for (i, &opt_lang) in Lang::ALL.iter().enumerate() {
                                let el = e_menu.clone();
                                b = b.child(
                                    sub_row(
                                        ("set-lang", i),
                                        opt_lang.native_name().to_string(),
                                        None,
                                        live_lang == opt_lang,
                                        true,
                                    )
                                    .on_click(pop_cx.listener(move |state, _, win, cx| {
                                        el.update(cx, |t, cx| {
                                            t.settings_submenu = None;
                                            t.set_lang(opt_lang, win, cx);
                                        });
                                        state.dismiss(win, cx);
                                    })),
                                );
                            }
                            (Lang::ALL.len(), 0, 144.0_f32, b)
                        }
                    };

                    let raw_h = settings_sub_raw_height(rows, seps);
                    let clamped_h = raw_h.min(SETTINGS_L1_H);
                    let row_y = SETTINGS_ROW_Y[sub_idx.min(SETTINGS_ROW_Y.len() - 1)];
                    let sub_top = clamp_submenu_top(row_y, clamped_h, SETTINGS_L1_H);
                    let needs_scroll = raw_h > SETTINGS_L1_H;

                    div()
                        .pl(px(5.0))
                        .pt(px(sub_top))
                        .child(
                            v_flex()
                                .id("settings-l2-card")
                                .min_w(px(min_w))
                                .max_w(px(340.0))
                                .p(px(5.0))
                                .bg(pal.panel)
                                .border_1()
                                .border_color(card_border)
                                .rounded(px(8.0))
                                .shadow(glacial_popover_shadows(pal))
                                .when(needs_scroll, |el| {
                                    el.max_h(px(SETTINGS_L1_H)).overflow_y_scroll()
                                })
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(body),
                        )
                        .into_any_element()
                });

                h_flex()
                    .items_start()
                    .on_mouse_down(
                        MouseButton::Left,
                        pop_cx.listener(|state, _, win, cx| state.dismiss(win, cx)),
                    )
                    .child(l1)
                    .when_some(sub_panel, |row, panel| row.child(panel))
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
                        .label(lang.theme_label(self.dark))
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
        let lang = self.lang;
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
            .label(vol_text)
            .dropdown_caret(true);

        let vol_pop = div()
            .id("vol-wheel-region")
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, win, cx| {
                this.adjust_volume_by_scroll(ev, win, cx);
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
                            format_volume_db(vol_slider.read(pop_cx).value().end())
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
                                e_wheel.update(app, |this, cx| {
                                    this.adjust_volume_by_scroll(ev, win, cx);
                                });
                            })
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(pal.muted)
                                            .child(lang.output_gain()),
                                    )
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
                            .child(render_volume_slider(
                                &vol_slider,
                                pal,
                                is_bit_perfect,
                                lang.output_gain(),
                                pop_cx,
                            ))
                            .when(is_bit_perfect, |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(pal.amber)
                                        .child(lang.dsd_bit_perfect_dac_hint()),
                                )
                            })
                    }),
            );

        let e_tab_a = cx.entity().clone();
        let e_tab_l = cx.entity().clone();
        let page_switcher = sliding_segmented_toggle(
            SegmentedToggleSpec {
                item_w: 86.0,
                item_h: 25.0,
                gap: 2.0,
                pad: 2.0,
                outer_r: 7.5,
                thumb_r: 5.5,
                font_size: 12.0,
            },
            self.tab_anim.pos(),
            pal,
            ("tab-analyzer", lang.tab_analyzer(), move |win, app| {
                e_tab_a.update(app, |this, cx| {
                    win.focus(&this.focus_handle, cx);
                    this.switch_page(Page::Analyzer, win, cx);
                });
            }),
            ("tab-library", lang.tab_library(), move |win, app| {
                e_tab_l.update(app, |this, cx| {
                    win.focus(&this.focus_handle, cx);
                    this.switch_page(Page::Library, win, cx);
                });
            }),
        );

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
                    .child(page_switcher),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        APP_ICO_BYTES, SETTINGS_L1_H, SETTINGS_L1_ROW_H, SETTINGS_ROW_Y, clamp_submenu_top,
        extract_ico_png_bytes, settings_sub_raw_height,
    };

    #[test]
    fn extracts_embedded_256px_png_from_app_ico() {
        let png = extract_ico_png_bytes(APP_ICO_BYTES).expect("app.ico must contain 256px PNG");
        let img = image::load_from_memory(png).expect("valid PNG");
        assert_eq!((img.width(), img.height()), (256, 256));
    }

    #[test]
    fn settings_submenus_never_exceed_level1_bottom_and_stay_horizontally_reachable() {
        // (category_idx, rows, separators) for all 10 Settings submenus (plus many-device case)
        let specs: &[(usize, usize, usize)] = &[
            (0, 2, 1),  // Output Device (0 extra devices)
            (0, 6, 1),  // Output Device (4 devices)
            (0, 16, 1), // Output Device (14 devices -> clamped + scrollable)
            (1, 2, 0),  // WASAPI Mode
            (2, 3, 0),  // DSD Output
            (3, 5, 1),  // Analyzer View (SPLIT / SPEC / LUFS + SPLIT Bars / FFT)
            (4, 3, 0),  // Spectrum Range
            (5, 5, 0),  // Refresh Rate
            (6, 6, 2),  // Loudness Norm
            (7, 7, 0),  // A/V Sync Offset
            (8, 5, 1),  // Library & Playlists
            (9, 2, 0),  // Language (English / 简体中文)
        ];
        for &(idx, rows, seps) in specs {
            let row_y = SETTINGS_ROW_Y[idx];
            let clamped_h = settings_sub_raw_height(rows, seps).min(SETTINGS_L1_H);
            let top = clamp_submenu_top(row_y, clamped_h, SETTINGS_L1_H);
            let bottom = top + clamped_h;
            assert!(top >= 0.0, "cat {idx} top negative: {top}");
            assert!(
                bottom <= SETTINGS_L1_H + 1e-4,
                "cat {idx} bottom {bottom} exceeded L1 bottom {SETTINGS_L1_H}"
            );
            // Moving mouse horizontally from the center of the hovered L1 row lands inside L2!
            let row_mid = row_y + SETTINGS_L1_ROW_H * 0.5;
            assert!(
                row_mid >= top && row_mid <= bottom,
                "cat {idx} row center {row_mid} outside L2 [{top}, {bottom}]"
            );
        }
    }
}

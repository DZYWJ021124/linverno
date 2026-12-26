use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::{ContextMenuExt, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Icon, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::audio::{NormSource, SignalPathInfo, format_gain_db};
use crate::fonts::{FONT_MONO, FONT_TITLE, title_font_fallbacks};
use crate::library::fmt_time;
use crate::spectrum::render_spectrum_canvas;
use crate::stereo::{AnalyzerViewMode, StereoLayout, high_band_color, render_stereo_canvas};
use crate::theme::Palette;
use crate::ui::{
    StudioKeyTone, StudioPopoverTrigger, cool_shadow_base, glacial_card_bg, glacial_card_border,
    glacial_card_shadows, glacial_card_top_color, glacial_popover_shadows, lerp_f32, mix_col,
    pal_darkness, recessed_bay_bg, recessed_bay_shadows, sliding_tab_thumb_style, studio_key,
};
use crate::waveform::{render_level_meter, render_waveform_canvas};
use crate::{CoverLightbox, LinvernoApp, PlayOrder};

/// Formats the `Source` line in `SIGNAL PATH DIAGNOSTICS` without duplicating sample rate
/// when the track's `spec` label already includes it (e.g. `FLAC · 176.4 kHz · 24-bit · 2 ch`).
fn format_signal_path_source(sp_src_codec: &str, info: Option<&SignalPathInfo>) -> String {
    let Some(info) = info else {
        return sp_src_codec.to_string();
    };
    let ch_lbl = match info.source_channels {
        1 => "Mono".to_string(),
        2 => "2 ch".to_string(),
        n => format!("{n} ch"),
    };
    if info.source_is_dsd {
        let tier = info.source_dsd_tier.as_deref().unwrap_or("DSD");
        return format!(
            "{tier} · {:.2} MHz · 1-bit · {ch_lbl}",
            info.source_rate as f64 / 1_000_000.0
        );
    }
    let sr_s = if info.source_rate % 1000 == 0 {
        format!("{} kHz", info.source_rate / 1000)
    } else {
        format!("{:.1} kHz", info.source_rate as f64 / 1000.0)
    };
    let spec = sp_src_codec.trim();
    if spec.is_empty() {
        format!("{sr_s} · {ch_lbl}")
    } else if spec.contains("kHz") || spec.contains("MHz") {
        format!("{spec} · {ch_lbl}")
    } else {
        format!("{spec} · {sr_s} · {ch_lbl}")
    }
}

/// Renders the track title with full `Pa1 Serif SC` 21px ExtraBold clarity and automatic
/// smooth marquee scrolling ONLY when the title overflows its container width.
fn render_title_marquee(
    title: String,
    pal: Palette,
    marquee_secs: f32,
    overflow_flag: Rc<Cell<bool>>,
) -> impl IntoElement {
    canvas(
        move |bounds, _window, _cx| bounds,
        move |bounds, _, window, cx| {
            let avail_w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            if avail_w <= 4.0 || h <= 4.0 {
                return;
            }
            let mut font = window.text_style().font();
            font.family = FONT_TITLE.into();
            font.weight = FontWeight::EXTRA_BOLD;
            font.fallbacks = Some(title_font_fallbacks());

            let run = TextRun {
                len: title.len(),
                font,
                color: pal.text,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped = window
                .text_system()
                .shape_line(title.clone().into(), px(21.0), &[run], None);
            let text_w: f32 = shaped.width.into();
            let ox: f32 = bounds.origin.x.into();
            let oy: f32 = bounds.origin.y.into();

            if text_w <= avail_w + 1.0 {
                overflow_flag.set(false);
                let _ = shaped.paint(
                    point(px(ox), px(oy)),
                    px(33.0),
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
                return;
            }

            overflow_flag.set(true);
            const PAUSE_SECS: f32 = 2.2;
            const SPEED_PX_S: f32 = 36.0;
            const LOOP_GAP: f32 = 56.0;

            let cycle_dist = text_w + LOOP_GAP;
            let scroll_secs = cycle_dist / SPEED_PX_S;
            let total_period = PAUSE_SECS + scroll_secs;
            let t = marquee_secs.rem_euclid(total_period);
            let shift = if t < PAUSE_SECS {
                0.0
            } else {
                (t - PAUSE_SECS) * SPEED_PX_S
            };

            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                let x1 = ox - shift;
                let _ = shaped.paint(
                    point(px(x1), px(oy)),
                    px(33.0),
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
                if shift > 0.5 && x1 + cycle_dist < ox + avail_w + 4.0 {
                    let _ = shaped.paint(
                        point(px(x1 + cycle_dist), px(oy)),
                        px(33.0),
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                }

                // Subtle right-edge fade mask (and left-edge fade while actively scrolling)
                // Matched to `glacial_card_top_color` so scrolled titles blend seamlessly with zero seam.
                let fade_w = 24.0_f32.min(avail_w * 0.12);
                let fade_base = glacial_card_top_color(pal, 0.84);
                let fade_a = fade_base.a;
                window.paint_quad(fill(
                    Bounds::new(
                        point(px(ox + avail_w - fade_w), px(oy)),
                        size(px(fade_w), px(h)),
                    ),
                    linear_gradient(
                        90.0,
                        linear_color_stop(fade_base.alpha(0.0), 0.0),
                        linear_color_stop(fade_base, 1.0),
                    ),
                ));
                if shift > 2.0 {
                    let lf_alpha = ((shift - 2.0) / 14.0).clamp(0.0, 1.0) * fade_a;
                    window.paint_quad(fill(
                        Bounds::new(point(px(ox), px(oy)), size(px(fade_w * 0.75), px(h))),
                        linear_gradient(
                            90.0,
                            linear_color_stop(fade_base.alpha(lf_alpha), 0.0),
                            linear_color_stop(fade_base.alpha(0.0), 1.0),
                        ),
                    ));
                }
            });
        },
    )
    .h(px(34.0))
    .flex_1()
    .min_w(px(0.0))
}

impl LinvernoApp {
    pub(crate) fn render_analyzer_page(
        &self,
        pal: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let cur = self.current_track();
        let has_track = cur.is_some();
        let title = cur
            .map(|t| t.meta.title.clone())
            .unwrap_or_else(|| "— NO DISC —".to_string());
        let subtitle = cur
            .map(|t| {
                let mut parts = Vec::new();
                if !t.meta.artist.is_empty() {
                    parts.push(t.meta.artist.clone());
                }
                if !t.meta.album.is_empty() {
                    parts.push(t.meta.album.clone());
                }
                if !t.spec.is_empty() {
                    parts.push(t.spec.clone());
                }
                parts.join("  ·  ")
            })
            .unwrap_or_else(|| "L'inverno  ·  DROP AUDIO FILES OR CLICK ADD FILES".to_string());

        let dur = if self.snap.duration_secs > 0.0 {
            self.snap.duration_secs
        } else {
            cur.map(|t| t.meta.duration_secs).unwrap_or(0.0)
        };
        let pos = if self.wave_scrubbing {
            self.wave_hover_ratio
                .map(|r| dur * r)
                .unwrap_or(self.snap.position_secs)
        } else {
            self.snap.position_secs
        };
        let progress = if dur > 0.0 {
            (pos / dur).clamp(0.0, 1.0)
        } else {
            0.0
        };

        let spec_snapshot = Arc::new(self.spectrum.clone());
        let stereo_snapshot = Arc::new(self.stereo.clone());
        let view_mode = self.analyzer_view;

        let mut chain_text = self.snap.chain_label.clone();
        if let Some(ref err) = self.snap.error {
            chain_text = format!("{chain_text}  ·  {err}");
        }

        let sp_info: Option<SignalPathInfo> = self.snap.signal_path.clone();
        let sp_src_codec = cur
            .map(|t| t.spec.clone())
            .unwrap_or_else(|| "No active source".to_string());
        let sp_norm_text = if !self.norm_on {
            "Off".to_string()
        } else if self.snap.is_bit_perfect {
            "Bypass (DSD Bitstream)".to_string()
        } else if self.snap.norm_source.has_gain() {
            let mode_lbl = if self.norm_album_mode { "Album" } else { "Track" };
            format!(
                "{} ({} · {} · {} LUFS)",
                format_gain_db(self.snap.norm_gain_db),
                self.snap.norm_source.short_label(),
                mode_lbl,
                self.norm_target_lufs as i32
            )
        } else if self.snap.norm_source == NormSource::Scanning {
            "Scanning EBU R128…".to_string()
        } else {
            format!("On ({} LUFS)", self.norm_target_lufs as i32)
        };
        let sp_vol_text = if self.snap.is_bit_perfect {
            "Direct (Hardware DAC)".to_string()
        } else {
            format!("{} ({:.0}%)", self.volume_db_text(), self.volume_pct)
        };
        let sp_src_clips = self.snap.source_clip_events;
        let sp_out_clips = self.snap.output_clip_events;
        let sp_err_fallback = self.snap.error.clone();
        let chain_has_warn = self.snap.error.is_some();

        let signal_path_trigger = Button::new("signal-path-trigger")
            .ghost()
            .xsmall()
            .h(px(22.0))
            .px(px(6.0))
            .rounded(px(4.0))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(5.0))
                    .child(
                        div()
                            .size(px(6.0))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(if chain_has_warn {
                                pal.amber
                            } else if sp_info
                                .as_ref()
                                .is_some_and(|p| p.wasapi_mode.contains("Exclusive"))
                            {
                                pal.accent
                            } else {
                                pal.muted.alpha(0.6)
                            }),
                    )
                    .child(
                        div()
                            .max_w(px(345.0))
                            .truncate()
                            .text_size(px(11.5))
                            .line_height(px(18.0))
                            .text_color(if chain_has_warn { pal.amber } else { pal.muted })
                            .child(chain_text),
                    ),
            );

        let signal_path_popover = Popover::new("signal-path-pop")
            .anchor(Anchor::BottomRight)
            .appearance(false)
            .trigger(signal_path_trigger)
            .content(move |_, _, _| {
                let row_line_col = |k: &'static str, v: String, col: Hsla, bold: bool| {
                    h_flex()
                        .w_full()
                        .justify_between()
                        .items_start()
                        .gap(px(14.0))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(pal.muted)
                                .child(k),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .font_family(FONT_MONO)
                                .text_xs()
                                .font_weight(if bold {
                                    FontWeight::BOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(col)
                                .text_right()
                                .child(v),
                        )
                };
                let row_line = |k: &'static str, v: String, accent: bool| {
                    row_line_col(k, v, if accent { pal.accent } else { pal.text }, accent)
                };

                let src_line = format_signal_path_source(&sp_src_codec, sp_info.as_ref());

                let mut body = v_flex()
                    .w(px(412.0))
                    .p(px(14.0))
                    .gap(px(7.0))
                    .bg(pal.panel)
                    .rounded(px(9.0))
                    .shadow(glacial_popover_shadows(pal))
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .gap(px(12.0))
                            .pb(px(5.0))
                            .border_b_1()
                            .border_color(pal.line.alpha(0.6))
                            .child(
                                div()
                                    .font_family(FONT_MONO)
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(pal.accent)
                                    .child("SIGNAL PATH DIAGNOSTICS"),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(FONT_MONO)
                                    .text_size(px(10.0))
                                    .text_color(pal.muted)
                                    .child(
                                        if sp_info.as_ref().is_some_and(|p| p.bit_perfect_dsd) {
                                            "BIT-PERFECT DSD"
                                        } else if sp_info
                                            .as_ref()
                                            .is_some_and(|p| p.wasapi_mode.contains("Exclusive"))
                                        {
                                            "EXCLUSIVE"
                                        } else {
                                            "SHARED"
                                        },
                                    ),
                            ),
                    )
                    .child(row_line("Source", src_line, false));

                if let Some(ref info) = sp_info {
                    let out_rate_s = if info.output_rate % 1000 == 0 {
                        format!("{} kHz", info.output_rate / 1000)
                    } else {
                        format!("{:.1} kHz", info.output_rate as f64 / 1000.0)
                    };
                    let buf_s = if info.buffer_frames > 0 {
                        format!("{} frames · {:.2} ms", info.buffer_frames, info.period_ms)
                    } else {
                        "—".to_string()
                    };
                    let rs_s = if info.bit_perfect_dsd {
                        "Bypass (1-bit Bitstream)".to_string()
                    } else if info.resampler_active {
                        format!("64-tap Kaiser Sinc → {out_rate_s}")
                    } else {
                        "Bypass (1:1 Native Rate)".to_string()
                    };
                    let (clip_txt, clip_col) = if sp_out_clips > 0 {
                        (
                            format!("Output: {sp_out_clips} over · Src: {sp_src_clips}"),
                            pal.danger,
                        )
                    } else if sp_src_clips > 0 {
                        (
                            format!("Source: {sp_src_clips} flat-top · Out: 0"),
                            pal.amber,
                        )
                    } else {
                        ("Clean (0 events)".to_string(), pal.text)
                    };
                    body = body
                        .child(row_line("Driver", info.wasapi_mode.clone(), true))
                        .child(row_line(
                            "Output Format",
                            format!("{out_rate_s} · {}", info.output_format),
                            false,
                        ))
                        .child(row_line("Buffer / Period", buf_s, false))
                        .child(row_line("Resampler", rs_s, !info.resampler_active))
                        .child(row_line("Loudness Norm", sp_norm_text.clone(), false))
                        .child(row_line("Software Vol", sp_vol_text.clone(), false))
                        .child(row_line_col(
                            "Clipping",
                            clip_txt,
                            clip_col,
                            sp_out_clips > 0 || sp_src_clips > 0,
                        ))
                        .child(row_line("Endpoint", info.device_name.clone(), false));
                    if let Some(ref note) = info.fallback_note {
                        body = body.child(
                            div()
                                .w_full()
                                .min_w(px(0.0))
                                .mt(px(3.0))
                                .px(px(8.0))
                                .py(px(5.0))
                                .rounded(px(4.0))
                                .bg(pal.amber_soft)
                                .border_1()
                                .border_color(pal.amber.alpha(0.5))
                                .text_xs()
                                .text_color(pal.amber)
                                .child(format!("Note: {note}")),
                        );
                    }
                } else {
                    body = body.child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .text_xs()
                            .text_color(pal.muted)
                            .child("Start playback to inspect the active WASAPI output stream."),
                    );
                    if let Some(ref err) = sp_err_fallback {
                        body = body.child(
                            div()
                                .w_full()
                                .min_w(px(0.0))
                                .mt(px(3.0))
                                .px(px(8.0))
                                .py(px(5.0))
                                .rounded(px(4.0))
                                .bg(pal.amber_soft)
                                .text_xs()
                                .text_color(pal.amber)
                                .child(err.clone()),
                        );
                    }
                }
                body
            });

        let up_next_count = self.up_next.len();
        let up_next_titles: Vec<(usize, String)> = self
            .up_next
            .iter()
            .filter_map(|&seq| {
                self.tracks
                    .iter()
                    .find(|t| t.seq == seq)
                    .map(|t| (seq, t.meta.title.clone()))
            })
            .collect();
        let e_q = cx.entity().clone();
        let cur_ctx = cur.map(|t| (t.seq, t.meta.path.clone()));
        let e_hdr_ctx = cx.entity().clone();

        let d = pal_darkness(pal);
        let play_fg = if self.snap.is_playing {
            pal.amber
        } else {
            pal.accent
        };
        let play_tone = if self.snap.is_playing {
            StudioKeyTone::Amber
        } else {
            StudioKeyTone::Accent
        };
        let play_led_bar_col = mix_col(play_fg, Hsla::white(), lerp_f32(0.08, 0.30, d));

        let cover_shadows = {
            let sh = cool_shadow_base(d);
            let mut list = vec![
                BoxShadow::new(px(0.0), px(5.0), sh.alpha(lerp_f32(0.18, 0.56, d)))
                    .blur_radius(px(13.0))
                    .spread_radius(px(-2.0)),
                BoxShadow::new(px(0.0), px(1.5), sh.alpha(lerp_f32(0.14, 0.48, d)))
                    .blur_radius(px(3.0)),
                BoxShadow::new(
                    px(0.0),
                    px(1.0),
                    Hsla::white().alpha(lerp_f32(0.80, 0.22, d)),
                )
                .blur_radius(px(2.0))
                .inset(),
            ];
            if self.snap.is_playing {
                list.push(
                    BoxShadow::new(
                        px(0.0),
                        px(0.0),
                        pal.amber.alpha(lerp_f32(0.24, 0.36, d)),
                    )
                    .blur_radius(px(14.0))
                    .spread_radius(px(-1.0)),
                );
            }
            list
        };

        let has_cover = self.cover_image.is_some();
        let cover_box = div()
            .id("album-cover-trigger")
            .size(px(80.0))
            .flex_shrink_0()
            .rounded(px(7.0))
            .overflow_hidden()
            .bg(pal.panel_alt)
            .shadow(cover_shadows)
            .flex()
            .items_center()
            .justify_center()
            .when(has_cover, |el| {
                el.cursor_pointer()
                    .hover(|s| s.opacity(0.92))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open_cover_lightbox(cx);
                    }))
            })
            .child(if let Some(ref cover) = self.cover_image {
                img(ImageSource::Render(cover.clone()))
                    .size_full()
                    .rounded(px(6.0))
                    .object_fit(ObjectFit::Cover)
                    .into_any_element()
            } else {
                Icon::new(IconName::Disc3)
                    .size(px(30.0))
                    .text_color(if has_track {
                        pal.accent_dim
                    } else {
                        pal.muted.alpha(0.45)
                    })
                    .into_any_element()
            });

        let now_playing_row = h_flex()
            .id("analyzer-now-playing-row")
            .w_full()
            .gap(px(16.0))
            .items_center()
            .child(cover_box)
            .child(
                v_flex()
                    .flex_1()
                    .gap(px(4.0))
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .id("track-title-marquee")
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .on_hover(cx.listener(|this, hovered: &bool, win, cx| {
                                        this.title_hovered = *hovered;
                                        if *hovered && this.title_overflow.get() {
                                            this.ensure_raf(win, cx);
                                        }
                                        cx.notify();
                                    }))
                                    .child(render_title_marquee(
                                        title,
                                        pal,
                                        self.title_marquee_secs,
                                        self.title_overflow.clone(),
                                    )),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .gap(px(4.0))
                                    .font_family(FONT_MONO)
                                    .text_size(px(13.0))
                                    .child(
                                        div()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(if self.wave_scrubbing {
                                                pal.amber
                                            } else {
                                                pal.accent
                                            })
                                            .child(fmt_time(pos)),
                                    )
                                    .child(div().text_color(pal.muted).child("/"))
                                    .child(
                                        div()
                                            .text_color(pal.muted)
                                            .child(fmt_time(dur)),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .line_height(px(19.0))
                                    .text_color(pal.accent_dim)
                                    .truncate()
                                    .child(subtitle),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(8.0))
                                    .when(self.norm_on && has_track, |row| {
                                        let (badge_txt, fg, bg, bdr) = match self.snap.norm_source {
                                            NormSource::Tag | NormSource::Cache | NormSource::Scan => {
                                                let db = self.snap.norm_gain_db;
                                                let is_boost = db > 0.05;
                                                let c = if is_boost { pal.amber } else { pal.accent };
                                                let s = if is_boost { pal.amber_soft } else { pal.accent_soft };
                                                (
                                                    format!(
                                                        "NORM {} · {}",
                                                        format_gain_db(db),
                                                        self.snap.norm_source.short_label()
                                                    ),
                                                    c,
                                                    s,
                                                    c.alpha(0.45),
                                                )
                                            }
                                            NormSource::Scanning => (
                                                "NORM SCAN…".to_string(),
                                                pal.muted,
                                                pal.panel_alt,
                                                pal.line,
                                            ),
                                            NormSource::BitstreamNa => (
                                                "NORM N/A".to_string(),
                                                pal.amber,
                                                pal.amber_soft,
                                                pal.amber.alpha(0.45),
                                            ),
                                            NormSource::Off => (
                                                "NORM ON".to_string(),
                                                pal.accent,
                                                pal.accent_soft,
                                                pal.accent.alpha(0.45),
                                            ),
                                        };
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .px(px(6.0))
                                                .py(px(1.5))
                                                .rounded(px(3.0))
                                                .bg(bg)
                                                .border_1()
                                                .border_color(bdr)
                                                .font_family(FONT_MONO)
                                                .text_size(px(10.5))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(fg)
                                                .child(badge_txt),
                                        )
                                    })
                                    .when(up_next_count > 0, |row| {
                                        let q_list = up_next_titles.clone();
                                        let e_q_clr = e_q.clone();
                                        row.child(
                                            Popover::new("up-next-pop")
                                                .anchor(Anchor::BottomRight)
                                                .appearance(false)
                                                .trigger(
                                                    Button::new("up-next-badge")
                                                        .ghost()
                                                        .xsmall()
                                                        .h(px(20.0))
                                                        .px(px(6.0))
                                                        .rounded(px(3.0))
                                                        .bg(pal.accent_soft)
                                                        .border_1()
                                                        .border_color(pal.accent.alpha(0.45))
                                                        .child(
                                                            div()
                                                                .font_family(FONT_MONO)
                                                                .text_size(px(10.5))
                                                                .font_weight(FontWeight::BOLD)
                                                                .text_color(pal.accent)
                                                                .child(format!("NEXT {up_next_count}")),
                                                        ),
                                                )
                                                .content(move |_, _, pop_cx| {
                                                    let e_clr = e_q_clr.clone();
                                                    let hover_q = mix_col(
                                                        pal.panel,
                                                        pal.accent,
                                                        lerp_f32(0.08, 0.14, d),
                                                    );
                                                    let mut box_v = v_flex()
                                                        .w(px(292.0))
                                                        .p(px(10.0))
                                                        .gap(px(4.0))
                                                        .bg(pal.panel)
                                                        .rounded(px(9.0))
                                                        .shadow(glacial_popover_shadows(pal))
                                                        .child(
                                                            h_flex()
                                                                .w_full()
                                                                .justify_between()
                                                                .items_center()
                                                                .px(px(4.0))
                                                                .pb(px(5.0))
                                                                .border_b_1()
                                                                .border_color(pal.line.alpha(0.6))
                                                                .child(
                                                                    div()
                                                                        .font_family(FONT_MONO)
                                                                        .text_xs()
                                                                        .font_weight(FontWeight::BOLD)
                                                                        .text_color(pal.accent)
                                                                        .child(format!("UP NEXT ({up_next_count})")),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .id("up-next-clear")
                                                                        .cursor_pointer()
                                                                        .text_xs()
                                                                        .text_color(pal.amber)
                                                                        .on_click(pop_cx.listener(move |state, _, win, app| {
                                                                            e_clr.update(app, |t, cx| t.clear_up_next(cx));
                                                                            state.dismiss(win, app);
                                                                        }))
                                                                        .child("Clear"),
                                                                ),
                                                        );
                                                    let mut list_v = v_flex()
                                                        .id("up-next-scroll")
                                                        .w_full()
                                                        .max_h(px(260.0))
                                                        .overflow_y_scroll()
                                                        .gap(px(2.0));
                                                    let q_len = q_list.len();
                                                    for (idx, (_, title_q)) in q_list.iter().enumerate() {
                                                        let e_play = e_q_clr.clone();
                                                        let e_up = e_q_clr.clone();
                                                        let e_dn = e_q_clr.clone();
                                                        let e_rm = e_q_clr.clone();
                                                        list_v = list_v.child(
                                                            h_flex()
                                                                .id(("up-next-row", idx))
                                                                .w_full()
                                                                .px(px(5.0))
                                                                .py(px(4.0))
                                                                .rounded(px(5.0))
                                                                .gap(px(4.0))
                                                                .items_center()
                                                                .cursor_pointer()
                                                                .hover(move |s| s.bg(hover_q))
                                                                .on_click(pop_cx.listener(move |state, _, win, app| {
                                                                    e_play.update(app, |t, cx| {
                                                                        t.play_from_up_next(idx, win, cx);
                                                                    });
                                                                    state.dismiss(win, app);
                                                                }))
                                                                .child(
                                                                    div()
                                                                        .w(px(20.0))
                                                                        .flex_shrink_0()
                                                                        .font_family(FONT_MONO)
                                                                        .text_xs()
                                                                        .text_color(pal.muted)
                                                                        .child(format!("{}.", idx + 1)),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .flex_1()
                                                                        .min_w(px(0.0))
                                                                        .truncate()
                                                                        .text_xs()
                                                                        .text_color(pal.text)
                                                                        .child(title_q.clone()),
                                                                )
                                                                .when(idx > 0, |row| {
                                                                    row.child(
                                                                        div()
                                                                            .id(("up-next-up", idx))
                                                                            .flex_shrink_0()
                                                                            .px(px(3.5))
                                                                            .py(px(1.0))
                                                                            .rounded(px(4.0))
                                                                            .text_color(pal.muted)
                                                                            .hover(move |s| {
                                                                                s.bg(pal.accent_soft)
                                                                                    .text_color(pal.accent)
                                                                            })
                                                                            .on_click(move |_, _, app| {
                                                                                app.stop_propagation();
                                                                                e_up.update(app, |t, cx| {
                                                                                    t.move_up_next(idx, idx - 1, cx);
                                                                                });
                                                                            })
                                                                            .child(Icon::new(IconName::ArrowUp).size(px(11.0))),
                                                                    )
                                                                })
                                                                .when(idx + 1 < q_len, |row| {
                                                                    row.child(
                                                                        div()
                                                                            .id(("up-next-dn", idx))
                                                                            .flex_shrink_0()
                                                                            .px(px(3.5))
                                                                            .py(px(1.0))
                                                                            .rounded(px(4.0))
                                                                            .text_color(pal.muted)
                                                                            .hover(move |s| {
                                                                                s.bg(pal.accent_soft)
                                                                                    .text_color(pal.accent)
                                                                            })
                                                                            .on_click(move |_, _, app| {
                                                                                app.stop_propagation();
                                                                                e_dn.update(app, |t, cx| {
                                                                                    t.move_up_next(idx, idx + 1, cx);
                                                                                });
                                                                            })
                                                                            .child(Icon::new(IconName::ArrowDown).size(px(11.0))),
                                                                    )
                                                                })
                                                                .child(
                                                                    div()
                                                                        .id(("up-next-rm", idx))
                                                                        .flex_shrink_0()
                                                                        .px(px(4.5))
                                                                        .py(px(1.0))
                                                                        .rounded(px(4.0))
                                                                        .font_family(FONT_MONO)
                                                                        .text_xs()
                                                                        .text_color(pal.muted)
                                                                        .hover(move |s| {
                                                                            s.bg(pal.amber_soft)
                                                                                .text_color(pal.amber)
                                                                        })
                                                                        .on_click(move |_, _, app| {
                                                                            app.stop_propagation();
                                                                            e_rm.update(app, |t, cx| {
                                                                                t.remove_up_next_at(idx, cx);
                                                                            });
                                                                        })
                                                                        .child("×"),
                                                                ),
                                                        );
                                                    }
                                                    box_v = box_v.child(list_v);
                                                    box_v
                                                }),
                                        )
                                    })
                                    .child(signal_path_popover),
                            ),
                    )
                    // Borderless recessed precision waveform scrub bay
                    .child(
                        div()
                            .id("waveform-scrub")
                            .h(px(44.0))
                            .w_full()
                            .cursor_pointer()
                            .bg(recessed_bay_bg(pal))
                            .rounded(px(6.5))
                            .shadow(recessed_bay_shadows(pal))
                            .px(px(6.0))
                            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                                if !*hovered && !this.wave_scrubbing {
                                    this.wave_hover_ratio = None;
                                    cx.notify();
                                }
                            }))
                            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                                if !this.snap.is_loaded {
                                    return;
                                }
                                if let Some(b) = this.wave_bounds.get() {
                                    let w: f32 = b.size.width.into();
                                    if w > 4.0 {
                                        let ox: f32 = b.origin.x.into();
                                        let mx: f32 = ev.position.x.into();
                                        let r = ((mx - ox) / w).clamp(0.0, 1.0);
                                        if this.wave_scrubbing && !ev.dragging() {
                                            this.wave_scrubbing = false;
                                        }
                                        this.wave_hover_ratio = Some(r);
                                        cx.notify();
                                    }
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                    if !this.snap.is_loaded {
                                        return;
                                    }
                                    if let Some(b) = this.wave_bounds.get() {
                                        let w: f32 = b.size.width.into();
                                        if w > 4.0 {
                                            let ox: f32 = b.origin.x.into();
                                            let mx: f32 = ev.position.x.into();
                                            let r = ((mx - ox) / w).clamp(0.0, 1.0);
                                            this.wave_scrubbing = true;
                                            this.wave_hover_ratio = Some(r);
                                            cx.notify();
                                        }
                                    }
                                }),
                            )
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                                    this.commit_waveform_scrub(ev.position.x, cx);
                                }),
                            )
                            .on_mouse_up_out(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                                    this.commit_waveform_scrub(ev.position.x, cx);
                                }),
                            )
                            .child(render_waveform_canvas(
                                self.snap.waveform.clone(),
                                progress,
                                dur,
                                self.wave_hover_ratio,
                                has_track,
                                pal,
                                self.wave_bounds.clone(),
                            )),
                    ),
            );

        let now_playing_elem: AnyElement = if let Some((c_seq, c_path)) = cur_ctx {
            now_playing_row
                .context_menu(move |menu, _, _| {
                    let e_info = e_hdr_ctx.clone();
                    let e_loc = e_hdr_ctx.clone();
                    let e_rev = e_hdr_ctx.clone();
                    let p_rev = c_path.clone();
                    menu.min_w(px(196.0))
                        .item(PopupMenuItem::new("Track Info… (I)").on_click(
                            move |_, _, app| {
                                e_info.update(app, |t, cx| {
                                    t.track_info_seq = Some(c_seq);
                                    cx.notify();
                                });
                            },
                        ))
                        .item(
                            PopupMenuItem::new("Locate in Library (Ctrl+L)").on_click(
                                move |_, win, app| {
                                    e_loc.update(app, |t, cx| {
                                        t.locate_current_track(win, cx);
                                    });
                                },
                            ),
                        )
                        .separator()
                        .item(PopupMenuItem::new("Reveal in Explorer").on_click(
                            move |_, _, app| {
                                let p = p_rev.clone();
                                e_rev.update(app, |t, _| t.reveal_in_explorer(&p));
                            },
                        ))
                })
                .into_any_element()
        } else {
            now_playing_row.into_any_element()
        };

        v_flex()
            .flex_1()
            .w_full()
            .p(px(18.0))
            .gap(px(14.0))
            // Glacial frosted-glass spectrum / aspect-adaptive polar stereo field display card
            .child({
                let high_dot_col = high_band_color(pal);
                let mode_heading = match view_mode {
                    AnalyzerViewMode::Spectrum => "SPECTRUM  ·  1/15 OCT",
                    AnalyzerViewMode::Split => "SPECTRUM  +  POLAR STEREO FIELD",
                };
                let vp = window.viewport_size();
                let card_w = (f32::from(vp.width) - 52.0).max(400.0);
                let card_h = (f32::from(vp.height) - 340.0).max(200.0);
                // Switch SPLIT smoothly between horizontal side-by-side (normal/wide) and
                // vertical stacked strip (tall/square) so the 2:1 semicircle never sits in a void!
                let split_stacked = card_w / card_h < 1.55;
                let right_col_w = (card_w * 0.28).clamp(264.0, 380.0);
                let bottom_strip_h = (card_h * 0.31).clamp(174.0, 218.0);

                let band_dot = |col: Hsla, lbl: &'static str| {
                    h_flex()
                        .items_center()
                        .gap(px(4.0))
                        .child(div().size(px(6.0)).rounded_full().bg(col))
                        .child(
                            div()
                                .font_family(FONT_MONO)
                                .text_size(px(9.5))
                                .text_color(pal.muted)
                                .child(lbl),
                        )
                };
                const VIEW_W: f32 = 56.0;
                const VIEW_H: f32 = 21.0;
                const VIEW_GAP: f32 = 3.0;
                const VIEW_PAD: f32 = 3.0;
                // 0.0 = SPLIT (left, stereo field open), 1.0 = SPEC (right, stereo field stowed)
                let view_slide = self.view_slide_pos.clamp(0.0, 1.0);
                let stereo_reveal = (1.0 - view_slide).clamp(0.0, 1.0);
                let show_stereo_layer = stereo_reveal > 0.002;
                let stereo_hover = if self.view_anim_active {
                    None
                } else {
                    self.stereo_hover_pos
                };
                let (view_thumb_bg, view_thumb_shadows) = sliding_tab_thumb_style(pal);
                let view_thumb_left = VIEW_PAD + view_slide * (VIEW_W + VIEW_GAP);

                let view_tab_label = |id: &'static str, mode: AnalyzerViewMode, weight: f32| {
                    let fg = mix_col(pal.muted, pal.accent, weight);
                    let hover_fg = mix_col(pal.text, pal.accent, weight);
                    div()
                        .id(id)
                        .w(px(VIEW_W))
                        .h(px(VIEW_H))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .rounded(px(4.5))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(fg)
                        .hover(move |s| s.text_color(hover_fg))
                        .on_click(cx.listener(move |this, _, win, cx| {
                            win.focus(&this.focus_handle, cx);
                            this.set_analyzer_view(mode, win, cx);
                        }))
                        .child(mode.short_label())
                };

                let spec_pane = div()
                    .id("spectrum-pane")
                    .flex_1()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .h_full()
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        if !*hovered && this.spec_hover_pos.is_some() {
                            this.spec_hover_pos = None;
                            cx.notify();
                        }
                    }))
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                        this.spec_hover_pos = Some(ev.position);
                        cx.notify();
                    }))
                    .child(render_spectrum_canvas(
                        spec_snapshot,
                        self.spec_hover_pos,
                        pal,
                    ));

                let stereo_pane_side = div()
                    .id("stereo-pane-side")
                    .absolute()
                    .top_0()
                    .left_0()
                    .w(px(right_col_w))
                    .h_full()
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        if !*hovered && this.stereo_hover_pos.is_some() {
                            this.stereo_hover_pos = None;
                            cx.notify();
                        }
                    }))
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                        this.stereo_hover_pos = Some(ev.position);
                        cx.notify();
                    }))
                    .child(render_stereo_canvas(
                        stereo_snapshot.clone(),
                        stereo_hover,
                        StereoLayout::SideColumn,
                        pal,
                    ));

                let bottom_slide_x = card_w * (1.0 - stereo_reveal);
                let stereo_pane_bottom = div()
                    .id("stereo-pane-bottom")
                    .absolute()
                    .top_0()
                    .left(px(bottom_slide_x))
                    .w_full()
                    .h(px(bottom_strip_h))
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        if !*hovered && this.stereo_hover_pos.is_some() {
                            this.stereo_hover_pos = None;
                            cx.notify();
                        }
                    }))
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                        this.stereo_hover_pos = Some(ev.position);
                        cx.notify();
                    }))
                    .child(render_stereo_canvas(
                        stereo_snapshot,
                        stereo_hover,
                        StereoLayout::BottomStrip,
                        pal,
                    ));

                v_flex()
                    .id("spectrum-card")
                    .relative()
                    .flex_1()
                    .min_h(px(230.0))
                    .w_full()
                    .bg(glacial_card_bg(pal, 0.80))
                    .border_1()
                    .border_color(glacial_card_border(pal))
                    .rounded(px(8.0))
                    .shadow(glacial_card_shadows(pal))
                    .px(px(8.0))
                    .pt(px(6.0))
                    .pb(px(8.0))
                    .gap(px(3.0))
                    // Slim instrument header strip (mode label + band legend + 3D SPLIT/SPEC sliding switcher)
                    .child(
                        h_flex()
                            .w_full()
                            .h(px(28.0))
                            .px(px(4.0))
                            .justify_between()
                            .items_center()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(12.0))
                                    .child(
                                        div()
                                            .font_family(FONT_MONO)
                                            .text_size(px(10.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(pal.muted)
                                            .child(mode_heading),
                                    )
                                    .when(show_stereo_layer, |row| {
                                        row.child(
                                            h_flex()
                                                .items_center()
                                                .gap(px(8.0))
                                                .opacity(stereo_reveal)
                                                .child(band_dot(pal.amber, "LOW"))
                                                .child(band_dot(pal.accent, "MID"))
                                                .child(band_dot(high_dot_col, "HIGH")),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .relative()
                                    .p(px(VIEW_PAD))
                                    .rounded(px(7.0))
                                    .bg(recessed_bay_bg(pal))
                                    .shadow(recessed_bay_shadows(pal))
                                    // Smoothly sliding raised frost-cyan 3D thumb (matching ANALYZER / LIBRARY)
                                    .child(
                                        div()
                                            .absolute()
                                            .top(px(VIEW_PAD))
                                            .left(px(view_thumb_left))
                                            .w(px(VIEW_W))
                                            .h(px(VIEW_H))
                                            .rounded(px(4.5))
                                            .bg(view_thumb_bg)
                                            .shadow(view_thumb_shadows),
                                    )
                                    // SPLIT (left) pushes field in from right; SPEC (right) sweeps field out right
                                    .child(
                                        h_flex()
                                            .relative()
                                            .items_center()
                                            .gap(px(VIEW_GAP))
                                            .child(view_tab_label(
                                                "view-mode-split",
                                                AnalyzerViewMode::Split,
                                                1.0 - view_slide,
                                            ))
                                            .child(view_tab_label(
                                                "view-mode-spec",
                                                AnalyzerViewMode::Spectrum,
                                                view_slide,
                                            )),
                                    ),
                            ),
                    )
                    // Main visualization body with right-edge slide-in / slide-out spatial field drawer
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.0))
                            .w_full()
                            .overflow_hidden()
                            .flex()
                            .child(if !show_stereo_layer {
                                spec_pane.into_any_element()
                            } else if split_stacked {
                                let vis_h = (bottom_strip_h * stereo_reveal).max(0.0);
                                let div_h = if stereo_reveal >= 0.999 {
                                    1.0
                                } else {
                                    stereo_reveal
                                };
                                v_flex()
                                    .flex_1()
                                    .min_h(px(0.0))
                                    .w_full()
                                    .overflow_hidden()
                                    .child(spec_pane)
                                    .child(
                                        div()
                                            .h(px(div_h))
                                            .flex_shrink_0()
                                            .w_full()
                                            .px(px(8.0))
                                            .opacity(stereo_reveal)
                                            .child(
                                                div()
                                                    .size_full()
                                                    .bg(pal.line.alpha(lerp_f32(0.70, 0.55, d))),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .relative()
                                            .w_full()
                                            .h(px(vis_h))
                                            .flex_shrink_0()
                                            .overflow_hidden()
                                            .opacity(stereo_reveal.powf(0.55))
                                            .child(stereo_pane_bottom),
                                    )
                                    .into_any_element()
                            } else {
                                let vis_w = (right_col_w * stereo_reveal).max(0.0);
                                let div_w = if stereo_reveal >= 0.999 {
                                    1.0
                                } else {
                                    stereo_reveal
                                };
                                h_flex()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .h_full()
                                    .overflow_hidden()
                                    .child(spec_pane)
                                    .child(
                                        div()
                                            .w(px(div_w))
                                            .flex_shrink_0()
                                            .h_full()
                                            .py(px(8.0))
                                            .opacity(stereo_reveal)
                                            .child(
                                                div()
                                                    .size_full()
                                                    .bg(pal.line.alpha(lerp_f32(0.70, 0.55, d))),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .relative()
                                            .w(px(vis_w))
                                            .flex_shrink_0()
                                            .h_full()
                                            .overflow_hidden()
                                            .opacity(stereo_reveal.powf(0.55))
                                            .child(stereo_pane_side),
                                    )
                                    .into_any_element()
                            }),
                    )
                    .when(self.snap.device_lost, |card| {
                        card.child(
                            div()
                                .absolute()
                                .top(px(39.0))
                                .left_0()
                                .right_0()
                                .flex()
                                .justify_center()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap(px(7.0))
                                        .px(px(12.0))
                                        .py(px(5.0))
                                        .rounded(px(6.0))
                                        .bg(pal.panel.alpha(0.95))
                                        .border_1()
                                        .border_color(pal.amber.alpha(0.75))
                                        .shadow(glacial_popover_shadows(pal))
                                        .child(
                                            Icon::new(IconName::VolumeX)
                                                .size(px(13.0))
                                                .text_color(pal.amber),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(pal.amber)
                                                .child("AUDIO DEVICE DISCONNECTED · WAITING FOR RECONNECT…"),
                                        ),
                                ),
                        )
                    })
            })
            // Glacial frosted-glass Transport + Album Cover + Recessed Waveform deck
            .child(
                v_flex()
                    .w_full()
                    .bg(glacial_card_bg(pal, 0.84))
                    .border_1()
                    .border_color(glacial_card_border(pal))
                    .rounded(px(8.0))
                    .shadow(glacial_card_shadows(pal))
                    .px(px(20.0))
                    .py(px(15.0))
                    .gap(px(13.0))
                    .child(now_playing_elem)
                    // Bottom row: Borderless shadow-sculpted 3D transport bays + Recessed studio LEVEL meter
                    .child({
                        let cur_order = self.order;
                        let e_order = cx.entity().clone();
                        let order_icon = |ord: PlayOrder| -> IconName {
                            match ord {
                                PlayOrder::Order => IconName::ListMusic,
                                PlayOrder::RepeatAll => IconName::Repeat,
                                PlayOrder::Shuffle => IconName::Shuffle,
                                PlayOrder::AlbumOrder => IconName::DiscAlbum,
                                PlayOrder::RepeatOne => IconName::Repeat1,
                            }
                        };

                        let order_trigger = StudioPopoverTrigger::new(move |is_open| {
                            studio_key(
                                "btn-order",
                                if is_open {
                                    StudioKeyTone::NeutralLatched
                                } else {
                                    StudioKeyTone::Neutral
                                },
                                pal,
                            )
                            .h(px(33.0))
                            .min_w(px(114.0))
                            .px(px(13.0))
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(6.0))
                                    .child(
                                        Icon::new(order_icon(cur_order))
                                            .size(px(12.5))
                                            .text_color(if cur_order != PlayOrder::Order {
                                                pal.accent
                                            } else {
                                                pal.muted
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(if cur_order != PlayOrder::Order {
                                                pal.accent
                                            } else {
                                                pal.text
                                            })
                                            .child(cur_order.label()),
                                    )
                                    .child(
                                        Icon::new(if is_open {
                                            IconName::ChevronUp
                                        } else {
                                            IconName::ChevronDown
                                        })
                                        .size(px(11.5))
                                        .text_color(if is_open { pal.accent } else { pal.muted }),
                                    ),
                            )
                        });

                        let order_popover = Popover::new("order-mode-pop")
                            .anchor(Anchor::BottomLeft)
                            .offset(px(8.0))
                            .appearance(false)
                            .trigger(order_trigger)
                            .content(move |_, _, pop_cx| {
                                let hover_row =
                                    mix_col(pal.panel, pal.accent, lerp_f32(0.08, 0.14, d));
                                let active_row =
                                    mix_col(pal.panel, pal.accent, lerp_f32(0.14, 0.22, d));
                                let mut menu = v_flex()
                                    .w(px(236.0))
                                    .p(px(6.0))
                                    .gap(px(2.0))
                                    .bg(pal.panel)
                                    .rounded(px(9.0))
                                    .shadow(glacial_popover_shadows(pal))
                                    .child(
                                        div()
                                            .px(px(8.0))
                                            .pt(px(4.0))
                                            .pb(px(5.0))
                                            .font_family(FONT_MONO)
                                            .text_size(px(10.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(pal.muted)
                                            .child("PLAYBACK ORDER"),
                                    );

                                for (idx, &mode) in PlayOrder::ALL.iter().enumerate() {
                                    let is_cur = mode == cur_order;
                                    let e_sel = e_order.clone();
                                    menu = menu.child(
                                        h_flex()
                                            .id(("order-opt", idx))
                                            .w_full()
                                            .cursor_pointer()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .px(px(9.0))
                                            .py(px(7.0))
                                            .rounded(px(6.0))
                                            .when(is_cur, |row| row.bg(active_row))
                                            .hover(move |s| {
                                                s.bg(if is_cur { active_row } else { hover_row })
                                            })
                                            .on_click(pop_cx.listener(move |state, _, win, cx| {
                                                e_sel.update(cx, |this, cx| {
                                                    this.set_play_order(mode, cx);
                                                });
                                                state.dismiss(win, cx);
                                            }))
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap(px(9.0))
                                                    .child(
                                                        Icon::new(order_icon(mode))
                                                            .size(px(13.5))
                                                            .text_color(if is_cur {
                                                                pal.accent
                                                            } else {
                                                                pal.muted
                                                            }),
                                                    )
                                                    .child(
                                                        v_flex()
                                                            .gap(px(1.0))
                                                            .child(
                                                                div()
                                                                    .text_size(px(12.0))
                                                                    .font_weight(if is_cur {
                                                                        FontWeight::SEMIBOLD
                                                                    } else {
                                                                        FontWeight::MEDIUM
                                                                    })
                                                                    .text_color(if is_cur {
                                                                        pal.accent
                                                                    } else {
                                                                        pal.text
                                                                    })
                                                                    .child(mode.menu_title()),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_size(px(10.5))
                                                                    .text_color(pal.muted)
                                                                    .child(mode.menu_desc()),
                                                            ),
                                                    ),
                                            )
                                            .when(is_cur, |row| {
                                                row.child(
                                                    Icon::new(IconName::Check)
                                                        .size(px(13.0))
                                                        .text_color(pal.accent),
                                                )
                                            }),
                                    );
                                }
                                menu
                            });

                        h_flex()
                            .w_full()
                            .items_center()
                            .gap(px(14.0))
                            .pt(px(2.0))
                            // Protruding 3D Transport Keys directly on frosted card (no sunken trench)
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        studio_key("btn-prev", StudioKeyTone::Neutral, pal)
                                            .h(px(33.0))
                                            .px(px(13.0))
                                            .on_click(cx.listener(|this, _, win, cx| {
                                                this.step_track(-1, win, cx);
                                            }))
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap(px(6.0))
                                                    .child(
                                                        Icon::new(IconName::SkipBack)
                                                            .size(px(12.5))
                                                            .text_color(pal.muted),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(pal.text)
                                                            .child("Prev"),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        studio_key("btn-play", play_tone, pal)
                                            .h(px(33.0))
                                            .min_w(px(108.0))
                                            .px(px(16.0))
                                            .on_click(cx.listener(|this, _, win, cx| {
                                                this.toggle_play(win, cx);
                                            }))
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .gap(px(6.5))
                                                    .pb(px(1.5))
                                                    .child(
                                                        Icon::new(if self.snap.is_playing {
                                                            IconName::Pause
                                                        } else {
                                                            IconName::Play
                                                        })
                                                        .size(px(13.0))
                                                        .text_color(play_fg),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(play_fg)
                                                            .child(if self.snap.is_playing {
                                                                "Pause"
                                                            } else {
                                                                "Play"
                                                            }),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .absolute()
                                                    .bottom(px(2.5))
                                                    .left_0()
                                                    .right_0()
                                                    .flex()
                                                    .justify_center()
                                                    .child(
                                                        div()
                                                            .w(px(22.0))
                                                            .h(px(2.0))
                                                            .rounded_full()
                                                            .bg(play_led_bar_col)
                                                            .shadow(vec![BoxShadow::new(
                                                                px(0.0),
                                                                px(0.0),
                                                                play_fg.alpha(lerp_f32(
                                                                    0.55, 0.90, d,
                                                                )),
                                                            )
                                                            .blur_radius(px(4.5))]),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        studio_key("btn-next", StudioKeyTone::Neutral, pal)
                                            .h(px(33.0))
                                            .px(px(13.0))
                                            .on_click(cx.listener(|this, _, win, cx| {
                                                this.step_track(1, win, cx);
                                            }))
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap(px(6.0))
                                                    .child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(pal.text)
                                                            .child("Next"),
                                                    )
                                                    .child(
                                                        Icon::new(IconName::SkipForward)
                                                            .size(px(12.5))
                                                            .text_color(pal.muted),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        studio_key("btn-stop", StudioKeyTone::Neutral, pal)
                                            .h(px(33.0))
                                            .px(px(13.0))
                                            .on_click(cx.listener(|this, _, win, cx| {
                                                this.stop(win, cx);
                                            }))
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap(px(6.0))
                                                    .child(
                                                        Icon::new(IconName::Square)
                                                            .size(px(11.0))
                                                            .text_color(pal.muted),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(pal.text)
                                                            .child("Stop"),
                                                    ),
                                            ),
                                    ),
                            )
                            // Protruding Playback Order dropdown key (directly on frosted card)
                            .child(order_popover)
                            .child(
                                h_flex()
                                    .flex_1()
                                    .items_center()
                                    .gap(px(10.0))
                                    .pl(px(4.0))
                                    .child(
                                        div()
                                            .font_family(FONT_MONO)
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(pal.muted)
                                            .child("LEVEL"),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .child(render_level_meter(
                                                self.spectrum.level_l,
                                                self.spectrum.level_r,
                                                self.spectrum.meter_peak_l,
                                                self.spectrum.meter_peak_r,
                                                pal,
                                            )),
                                    ),
                            )
                    }),
            )
    }

    pub(crate) fn render_cover_lightbox_modal(
        &self,
        lb: &CoverLightbox,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let d = pal_darkness(pal);
        let dims_label = lb
            .orig_dims
            .map(|(w, h)| format!("{w} × {h} px"))
            .unwrap_or_else(|| "Loading…".to_string());
        div()
            .id("cover-lightbox-backdrop")
            .absolute()
            .inset_0()
            .bg(Hsla::black().alpha(lerp_f32(0.45, 0.70, d)))
            .flex()
            .items_center()
            .justify_center()
            .on_click(cx.listener(|this, _, _, cx| {
                this.close_cover_lightbox(cx);
            }))
            .child(
                v_flex()
                    .id("cover-lightbox-card")
                    .w(px(468.0))
                    .p(px(16.0))
                    .gap(px(12.0))
                    .bg(pal.panel)
                    .rounded(px(11.0))
                    .shadow(glacial_popover_shadows(pal))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .size(px(436.0))
                            .rounded(px(8.0))
                            .overflow_hidden()
                            .bg(pal.panel_alt)
                            .flex()
                            .items_center()
                            .justify_center()
                            .when_some(lb.image.clone(), |box_el, image| {
                                box_el.child(
                                    img(ImageSource::Render(image))
                                        .size_full()
                                        .object_fit(ObjectFit::Contain),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .gap(px(12.0))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .font_family(FONT_TITLE)
                                            .font_weight(FontWeight::BOLD)
                                            .text_size(px(15.0))
                                            .text_color(pal.text)
                                            .truncate()
                                            .child(lb.title.clone()),
                                    )
                                    .when(!lb.subtitle.is_empty(), |col| {
                                        col.child(
                                            div()
                                                .text_xs()
                                                .text_color(pal.muted)
                                                .truncate()
                                                .child(lb.subtitle.clone()),
                                        )
                                    }),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .font_family(FONT_MONO)
                                            .text_size(px(10.5))
                                            .text_color(pal.muted)
                                            .child(dims_label),
                                    )
                                    .child(
                                        studio_key("cover-lb-close", StudioKeyTone::Neutral, pal)
                                            .h(px(26.0))
                                            .px(px(10.0))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.close_cover_lightbox(cx);
                                            }))
                                            .child(
                                                div()
                                                    .font_family(FONT_MONO)
                                                    .text_size(px(10.5))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(pal.text)
                                                    .child("ESC"),
                                            ),
                                    ),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{SignalPathInfo, format_signal_path_source};

    fn sample_info(rate: u32, ch: usize, is_dsd: bool, tier: Option<&str>) -> SignalPathInfo {
        SignalPathInfo {
            source_rate: rate,
            source_channels: ch,
            source_is_dsd: is_dsd,
            source_dsd_tier: tier.map(str::to_string),
            wasapi_mode: "WASAPI Exclusive (Event)".into(),
            output_rate: rate,
            output_format: "32-bit Int PCM".into(),
            buffer_frames: 1764,
            period_ms: 10.0,
            device_name: "MOONRIVER 3".into(),
            resampler_active: false,
            bit_perfect_dsd: is_dsd,
            fallback_note: None,
        }
    }

    #[test]
    fn signal_path_source_never_duplicates_sample_rate() {
        let hi_res = sample_info(176_400, 2, false, None);
        assert_eq!(
            format_signal_path_source("FLAC · 176.4 kHz · 24-bit", Some(&hi_res)),
            "FLAC · 176.4 kHz · 24-bit · 2 ch"
        );
        let no_rate = sample_info(44_100, 2, false, None);
        assert_eq!(
            format_signal_path_source("MP3 · 320 kbps", Some(&no_rate)),
            "MP3 · 320 kbps · 44.1 kHz · 2 ch"
        );
        let dsd = sample_info(2_822_400, 2, true, Some("DSD64"));
        assert_eq!(
            format_signal_path_source("DSD64", Some(&dsd)),
            "DSD64 · 2.82 MHz · 1-bit · 2 ch"
        );
    }
}

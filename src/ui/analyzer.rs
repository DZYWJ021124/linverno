use std::cell::{Cell, RefCell};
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
use crate::i18n::Lang;
use crate::library::fmt_time;
use crate::loudness_view::render_loudness_canvas;
use crate::spectrogram::render_fused_spec_canvas;
use crate::spectrum::{SpectrumState, SplitSpectrumStyle, render_spectrum_canvas};
use crate::stereo::{AnalyzerViewMode, StereoLayout, high_band_color, render_stereo_canvas};
use crate::tags::format_rate_khz;
use crate::theme::Palette;
use crate::ui::{
    SegmentedToggleSpec, StudioKeyTone, StudioPopoverTrigger, cool_shadow_base, glacial_card_bg,
    glacial_card_border, glacial_card_shadows, glacial_card_top_color, glacial_popover_shadows,
    lerp_f32, mix_col, pal_darkness, recessed_bay_bg, recessed_bay_shadows,
    sliding_segmented_toggle_3, studio_key,
};
use crate::waveform::{render_level_meter, render_waveform_canvas};
use crate::{CoverLightbox, LinvernoApp, PlayOrder};

/// Localizes known audio-engine fallback notices while preserving technical audio terminology.
fn format_fallback_note(note: &str, lang: Lang) -> String {
    if lang == Lang::En {
        return note.to_string();
    }
    match note {
        "DoP requires Exclusive · PCM" => "DoP 需要独占模式 · 已转为 PCM 软解".to_string(),
        "Native DSD requires Exclusive · PCM" => {
            "Native DSD 需要独占模式 · 已转为 PCM 软解".to_string()
        }
        "Native DSD unsupported · DoP fallback" => {
            "设备不支持 Native DSD · 已回退至 DoP".to_string()
        }
        _ => {
            if let Some(rest) = note.strip_prefix("Native DSD unsupported (") {
                if let Some(reason) = rest.strip_suffix(") · PCM fallback") {
                    return format!("设备不支持 Native DSD（{reason}）· 已转为 PCM 软解");
                }
            }
            if let Some(rest) = note.strip_prefix("DoP unsupported (") {
                if let Some(reason) = rest.strip_suffix(") · PCM") {
                    return format!("设备不支持 DoP（{reason}）· 已转为 PCM 软解");
                }
            }
            if let Some(reason) = note.strip_prefix("Exclusive fallback: ") {
                return format!("独占模式不可用，已回退共享模式：{reason}");
            }
            note.to_string()
        }
    }
}

/// Formats the `Source` line in `SIGNAL PATH DIAGNOSTICS` without duplicating sample rate
/// when the track's `spec` label already includes it (e.g. `FLAC · 176.4 kHz · 24-bit · 2 ch`).
fn format_signal_path_source(
    sp_src_codec: &str,
    info: Option<&SignalPathInfo>,
    lang: Lang,
) -> String {
    let Some(info) = info else {
        return sp_src_codec.to_string();
    };
    let ch_lbl = match info.source_channels {
        1 => lang.pick("Mono", "单声道").to_string(),
        n => match lang {
            Lang::En => format!("{n} ch"),
            Lang::Zh => format!("{n} 声道"),
        },
    };
    if info.source_is_dsd {
        let tier = info.source_dsd_tier.as_deref().unwrap_or("DSD");
        return format!(
            "{tier} · {:.2} MHz · 1-bit · {ch_lbl}",
            info.source_rate as f64 / 1_000_000.0
        );
    }
    let sr_s = format_rate_khz(info.source_rate);
    let spec = sp_src_codec.trim();
    if spec.is_empty() {
        format!("{sr_s} · {ch_lbl}")
    } else if spec.contains("kHz") || spec.contains("MHz") {
        format!("{spec} · {ch_lbl}")
    } else {
        format!("{spec} · {sr_s} · {ch_lbl}")
    }
}

struct MarqueeShapeCache {
    title: String,
    color_bits: [u32; 4],
    scale_bits: u32,
    shaped: Rc<ShapedLine>,
}

thread_local! {
    static MARQUEE_SHAPE_CACHE: RefCell<Option<MarqueeShapeCache>> = const { RefCell::new(None) };
}

/// Renders the track title with full `Pa1 Serif SC` 21px ExtraBold clarity and automatic
/// smooth marquee scrolling ONLY when the title overflows its container width.
fn render_title_marquee(
    title: String,
    pal: Palette,
    marquee_secs: f32,
    should_animate: bool,
    overflow_flag: Rc<Cell<bool>>,
) -> impl IntoElement {
    let clean_title = if title.contains(['\r', '\n']) {
        title.replace(['\r', '\n'], " ")
    } else {
        title
    };
    canvas(
        move |bounds, _window, _cx| bounds,
        move |bounds, _, window, cx| {
            let avail_w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            if avail_w <= 4.0 || h <= 4.0 {
                overflow_flag.set(false);
                return;
            }
            let color_bits = [
                pal.text.h.to_bits(),
                pal.text.s.to_bits(),
                pal.text.l.to_bits(),
                pal.text.a.to_bits(),
            ];
            let scale_bits = window.scale_factor().to_bits();
            let shaped = MARQUEE_SHAPE_CACHE.with(|cell| {
                let mut guard = cell.borrow_mut();
                if let Some(ref c) = *guard {
                    if c.title == clean_title
                        && c.color_bits == color_bits
                        && c.scale_bits == scale_bits
                    {
                        return c.shaped.clone();
                    }
                }
                let mut font = window.text_style().font();
                font.family = FONT_TITLE.into();
                font.weight = FontWeight::EXTRA_BOLD;
                font.fallbacks = Some(title_font_fallbacks());

                let run = TextRun {
                    len: clean_title.len(),
                    font,
                    color: pal.text,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let s = Rc::new(window.text_system().shape_line(
                    clean_title.clone().into(),
                    px(21.0),
                    &[run],
                    None,
                ));
                *guard = Some(MarqueeShapeCache {
                    title: clean_title.clone(),
                    color_bits,
                    scale_bits,
                    shaped: s.clone(),
                });
                s
            });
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

            let was_overflow = overflow_flag.replace(true);
            if !was_overflow && should_animate {
                window.request_animation_frame();
            }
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
        spec_snapshot: Arc<SpectrumState>,
        pal: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let lang = self.lang;
        let cur = self.current_track();
        let has_track = cur.is_some();
        let title = cur
            .map(|t| t.meta.title.clone())
            .unwrap_or_else(|| lang.no_disc().to_string());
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
            .unwrap_or_else(|| lang.drop_or_add_subtitle().to_string());

        let dur = self.effective_duration_secs();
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

        let view_mode = self.analyzer_view;
        let has_active_stream = self.snap.signal_path.is_some();
        let chain_text = match self.snap.error.as_deref() {
            Some(err) if !has_active_stream => format!("{}  ·  {err}", self.snap.chain_label),
            _ => self.snap.chain_label.to_string(),
        };
        let chain_has_warn = self.snap.error.is_some();
        let chain_hard_err = chain_has_warn && !has_active_stream;
        let chain_is_exclusive = self
            .snap
            .signal_path
            .as_deref()
            .is_some_and(|p| p.wasapi_mode.contains("Exclusive"));
        let e_sp = cx.entity().clone();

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
                            } else if chain_is_exclusive {
                                pal.accent
                            } else {
                                pal.muted.alpha(0.6)
                            }),
                    )
                    .child(
                        div()
                            .max_w(px(375.0))
                            .truncate()
                            .text_size(px(11.5))
                            .line_height(px(18.0))
                            .text_color(if chain_hard_err { pal.amber } else { pal.muted })
                            .child(chain_text),
                    ),
            );

        // Read all Signal Path diagnostics lazily inside `.content` so closed frames cost 0 allocations!
        let signal_path_popover = Popover::new("signal-path-pop")
            .anchor(Anchor::BottomRight)
            .appearance(false)
            .trigger(signal_path_trigger)
            .content(move |_, _, pop_cx| {
                let (
                    sp_lang,
                    sp_info,
                    sp_src_codec,
                    sp_norm_text,
                    sp_vol_text,
                    sp_src_clips,
                    sp_out_clips,
                    sp_err_fallback,
                ) = {
                    let app = e_sp.read(pop_cx);
                    let l = app.lang;
                    let src_codec = app
                        .current_track()
                        .map(|t| t.spec.clone())
                        .unwrap_or_else(|| l.pick("No active source", "无活动音频源").to_string());
                    let norm_txt = if !app.norm_on {
                        l.pick("Off", "关闭").to_string()
                    } else if app.snap.is_bit_perfect {
                        l.pick("Bypass (DSD Bitstream)", "旁路 (DSD Bitstream)")
                            .to_string()
                    } else if app.snap.norm_source.has_gain() {
                        let mode_lbl = if app.norm_album_mode {
                            l.pick("Album", "专辑")
                        } else {
                            l.pick("Track", "单曲")
                        };
                        format!(
                            "{} ({} · {} · {} LUFS)",
                            format_gain_db(app.snap.norm_gain_db),
                            app.snap.norm_source.short_label(),
                            mode_lbl,
                            app.norm_target_lufs as i32
                        )
                    } else if app.snap.norm_source == NormSource::Scanning {
                        l.pick("Scanning EBU R128…", "正在扫描 EBU R128…").to_string()
                    } else {
                        format!(
                            "{} ({} LUFS)",
                            l.pick("On", "开启"),
                            app.norm_target_lufs as i32
                        )
                    };
                    let vol_txt = if app.snap.is_bit_perfect {
                        l.pick("Direct (Hardware DAC)", "直通 (硬件 DAC)").to_string()
                    } else {
                        format!("{} ({:.0}%)", app.volume_db_text(), app.volume_pct)
                    };
                    (
                        l,
                        app.snap.signal_path.clone(),
                        src_codec,
                        norm_txt,
                        vol_txt,
                        app.snap.source_clip_events,
                        app.snap.output_clip_events,
                        app.snap.error.clone(),
                    )
                };
                let row_line_col = |k: &'static str, v: String, col: Hsla, bold: bool| {
                    let use_mono = crate::fonts::all_in_bundled_mono(&v);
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
                                .when(use_mono, |d| d.font_family(FONT_MONO))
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

                let src_line = format_signal_path_source(&sp_src_codec, sp_info.as_deref(), sp_lang);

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
                                    .when(sp_lang == Lang::En, |d| d.font_family(FONT_MONO))
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(pal.accent)
                                    .child(sp_lang.pick(
                                        "SIGNAL PATH DIAGNOSTICS",
                                        "信号通路诊断",
                                    )),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(FONT_MONO)
                                    .text_size(px(10.0))
                                    .text_color(pal.muted)
                                    .child(
                                        if sp_info.as_deref().is_some_and(|p| p.bit_perfect_dsd) {
                                            "BIT-PERFECT DSD"
                                        } else if sp_info
                                            .as_deref()
                                            .is_some_and(|p| p.wasapi_mode.contains("Exclusive"))
                                        {
                                            "EXCLUSIVE"
                                        } else {
                                            "SHARED"
                                        },
                                    ),
                            ),
                    )
                    .child(row_line(sp_lang.pick("Source", "音频源"), src_line, false));

                if let Some(ref info) = sp_info {
                    let out_rate_s = format_rate_khz(info.output_rate);
                    let buf_s = if info.buffer_frames > 0 {
                        match sp_lang {
                            Lang::En => {
                                format!("{} frames · {:.2} ms", info.buffer_frames, info.period_ms)
                            }
                            Lang::Zh => {
                                format!("{} 帧 · {:.2} ms", info.buffer_frames, info.period_ms)
                            }
                        }
                    } else {
                        "—".to_string()
                    };
                    let (rs_s, rs_accent) = if info.bit_perfect_dsd {
                        (
                            sp_lang
                                .pick("Bypass (1-bit Bitstream)", "旁路 (1-bit Bitstream)")
                                .to_string(),
                            true,
                        )
                    } else if info.source_is_dsd {
                        if info.resampler_active {
                            (format!("CIC3 DSD→PCM + Sinc → {out_rate_s}"), false)
                        } else {
                            (format!("CIC3 DSD→PCM → {out_rate_s}"), false)
                        }
                    } else if info.resampler_active {
                        (format!("64-tap Kaiser Sinc → {out_rate_s}"), false)
                    } else {
                        (
                            sp_lang
                                .pick("Bypass (1:1 Native Rate)", "旁路 (1:1 原生采样率)")
                                .to_string(),
                            true,
                        )
                    };
                    let (clip_txt, clip_col) = if sp_out_clips > 0 {
                        (
                            match sp_lang {
                                Lang::En => {
                                    format!("Output: {sp_out_clips} over · Src: {sp_src_clips}")
                                }
                                Lang::Zh => {
                                    format!("输出削波 {sp_out_clips} 次 · 源文件 {sp_src_clips} 次")
                                }
                            },
                            pal.danger,
                        )
                    } else if sp_src_clips > 0 {
                        (
                            match sp_lang {
                                Lang::En => {
                                    format!("Source: {sp_src_clips} flat-top · Out: 0")
                                }
                                Lang::Zh => {
                                    format!("源文件削波 {sp_src_clips} 次 · 输出 0 次")
                                }
                            },
                            pal.amber,
                        )
                    } else {
                        (
                            sp_lang.pick("Clean (0 events)", "正常 (0 次)").to_string(),
                            pal.text,
                        )
                    };
                    body = body
                        .child(row_line(
                            sp_lang.pick("Driver", "驱动模式"),
                            info.wasapi_mode.clone(),
                            true,
                        ))
                        .child(row_line(
                            sp_lang.pick("Output Format", "输出格式"),
                            format!("{out_rate_s} · {}", info.output_format),
                            false,
                        ))
                        .child(row_line(
                            sp_lang.pick("Buffer / Period", "缓冲 / 周期"),
                            buf_s,
                            false,
                        ))
                        .child(row_line(
                            sp_lang.pick("Resampler", "重采样器"),
                            rs_s,
                            rs_accent,
                        ))
                        .child(row_line(
                            sp_lang.pick("Loudness Norm", "响度归一化"),
                            sp_norm_text,
                            false,
                        ))
                        .child(row_line(
                            sp_lang.pick("Software Vol", "软件音量"),
                            sp_vol_text,
                            false,
                        ))
                        .child(row_line_col(
                            sp_lang.pick("Clipping", "削波检测"),
                            clip_txt,
                            clip_col,
                            sp_out_clips > 0 || sp_src_clips > 0,
                        ))
                        .child(row_line(
                            sp_lang.pick("Endpoint", "输出端点"),
                            info.device_name.clone(),
                            false,
                        ));
                    if let Some(ref note) = info.fallback_note {
                        let note_s = format_fallback_note(note, sp_lang);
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
                                .child(format!("{}{note_s}", sp_lang.pick("Note: ", "提示："))),
                        );
                    }
                } else {
                    body = body.child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .text_xs()
                            .text_color(pal.muted)
                            .child(sp_lang.pick(
                                "Start playback to inspect the active WASAPI output stream.",
                                "开始播放后可查看当前 WASAPI 输出流详情。",
                            )),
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
                                .child(err.to_string()),
                        );
                    }
                }
                body
            });

        let up_next_count = self.up_next.len();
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
                                        self.title_hovered || self.snap.is_playing,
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
                                                lang.pick("NORM SCAN…", "NORM 扫描…").to_string(),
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
                                                lang.pick("NORM ON", "NORM 开启").to_string(),
                                                pal.accent,
                                                pal.accent_soft,
                                                pal.accent.alpha(0.45),
                                            ),
                                        };
                                        let use_mono =
                                            crate::fonts::all_in_bundled_mono(&badge_txt);
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .px(px(6.0))
                                                .py(px(1.5))
                                                .rounded(px(3.0))
                                                .bg(bg)
                                                .border_1()
                                                .border_color(bdr)
                                                .when(use_mono, |d| d.font_family(FONT_MONO))
                                                .text_size(px(10.5))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(fg)
                                                .child(badge_txt),
                                        )
                                    })
                                    .when(up_next_count > 0, |row| {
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
                                                                .when(lang == Lang::En, |d| {
                                                                    d.font_family(FONT_MONO)
                                                                })
                                                                .text_size(px(10.5))
                                                                .font_weight(FontWeight::BOLD)
                                                                .text_color(pal.accent)
                                                                .child(format!(
                                                                    "{} {up_next_count}",
                                                                    lang.pick("NEXT", "待播")
                                                                )),
                                                        ),
                                                )
                                                .content(move |_, _, pop_cx| {
                                                    // Resolve queued titles lazily only while popover is open (0 cost when closed!)
                                                    let (q_lang, q_list): (Lang, Vec<(usize, String)>) = {
                                                        let app = e_q_clr.read(pop_cx);
                                                        (
                                                            app.lang,
                                                            app.up_next
                                                                .iter()
                                                                .filter_map(|&seq| {
                                                                    app.track_by_seq(seq)
                                                                        .map(|t| (seq, t.meta.title.clone()))
                                                                })
                                                                .collect(),
                                                        )
                                                    };
                                                    let q_live_count = q_list.len();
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
                                                                        .when(
                                                                            q_lang == Lang::En,
                                                                            |d| {
                                                                                d.font_family(
                                                                                    FONT_MONO,
                                                                                )
                                                                            },
                                                                        )
                                                                        .text_xs()
                                                                        .font_weight(FontWeight::BOLD)
                                                                        .text_color(pal.accent)
                                                                        .child(format!(
                                                                            "{} ({q_live_count})",
                                                                            q_lang.pick(
                                                                                "UP NEXT",
                                                                                "待播队列"
                                                                            )
                                                                        )),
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
                                                                        .child(q_lang.pick(
                                                                            "Clear",
                                                                            "清空",
                                                                        )),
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
                                if this.wave_scrubbing && !ev.dragging() {
                                    this.cancel_waveform_scrub(cx);
                                }
                                if let Some(r) = this.wave_x_to_ratio(ev.position.x) {
                                    this.wave_hover_ratio = Some(r);
                                    cx.notify();
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                    if !this.snap.is_loaded {
                                        return;
                                    }
                                    if let Some(r) = this.wave_x_to_ratio(ev.position.x) {
                                        this.wave_scrubbing = true;
                                        this.wave_hover_ratio = Some(r);
                                        cx.notify();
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
                                self.snap.waveform_version,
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
                        .item(
                            PopupMenuItem::new(lang.pick("Track Info… (I)", "曲目信息… (I)"))
                                .on_click(move |_, _, app| {
                                    e_info.update(app, |t, cx| {
                                        t.track_info_seq = Some(c_seq);
                                        cx.notify();
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new(lang.pick(
                                "Locate in Library (Ctrl+L)",
                                "在曲库中定位 (Ctrl+L)",
                            ))
                            .on_click(move |_, win, app| {
                                e_loc.update(app, |t, cx| {
                                    t.locate_current_track(win, cx);
                                });
                            }),
                        )
                        .separator()
                        .item(
                            PopupMenuItem::new(
                                lang.pick("Reveal in Explorer", "在资源管理器中显示"),
                            )
                            .on_click(move |_, _, app| {
                                let p = p_rev.clone();
                                e_rev.update(app, |t, _| t.reveal_in_explorer(&p));
                            }),
                        )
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
            // Glacial frosted-glass Analyzer display card (SPLIT / Fused SPEC / LUFS)
            .child({
                let high_dot_col = high_band_color(pal);
                let mode_heading: &'static str = match view_mode {
                    AnalyzerViewMode::Split => {
                        lang.pick("SPECTRUM  +  POLAR STEREO FIELD", "频谱  +  极坐标声场")
                    }
                    AnalyzerViewMode::Spectrum => {
                        if self.spectrum.hi_res_active {
                            lang.pick(
                                "SPECTRUM  +  SPECTROGRAM  ·  20 Hz–48 kHz",
                                "频谱  +  声谱图  ·  20 Hz–48 kHz",
                            )
                        } else {
                            lang.pick(
                                "SPECTRUM  +  SPECTROGRAM  ·  20 Hz–24 kHz",
                                "频谱  +  声谱图  ·  20 Hz–24 kHz",
                            )
                        }
                    }
                    AnalyzerViewMode::Loudness => {
                        lang.pick("LOUDNESS & DYNAMICS  ·  EBU R128", "响度与动态  ·  EBU R128")
                    }
                };
                let vp = window.viewport_size();
                let card_w = (f32::from(vp.width) - 52.0).max(400.0);
                let card_h = (f32::from(vp.height) - 340.0).max(200.0);
                let split_stacked = card_w / card_h < 1.55;
                let right_col_w = (card_w * 0.28).clamp(264.0, 380.0);
                let bottom_strip_h = (card_h * 0.31).clamp(174.0, 218.0);

                let band_dot = |col: Hsla, lbl: &'static str| {
                    let use_mono = lbl.is_ascii();
                    h_flex()
                        .items_center()
                        .gap(px(4.0))
                        .child(div().size(px(6.0)).rounded_full().bg(col))
                        .child(
                            div()
                                .when(use_mono, |d| d.font_family(FONT_MONO))
                                .text_size(px(9.5))
                                .text_color(pal.muted)
                                .child(lbl),
                        )
                };
                // 0.0 = SPLIT, 1.0 = SPEC, 2.0 = LUFS
                let view_slide = self.view_anim.pos();
                let e_view_split = cx.entity().clone();
                let e_view_spec = cx.entity().clone();
                let e_view_lufs = cx.entity().clone();
                let view_switcher = sliding_segmented_toggle_3(
                    SegmentedToggleSpec {
                        item_w: 52.0,
                        item_h: 22.0,
                        gap: 2.0,
                        pad: 2.0,
                        outer_r: 7.0,
                        thumb_r: 5.0,
                        font_size: 10.5,
                    },
                    view_slide,
                    pal,
                    (
                        "view-mode-split",
                        AnalyzerViewMode::Split.short_label(),
                        move |win, app| {
                            e_view_split.update(app, |this, cx| {
                                win.focus(&this.focus_handle, cx);
                                this.set_analyzer_view(AnalyzerViewMode::Split, win, cx);
                            });
                        },
                    ),
                    (
                        "view-mode-spec",
                        AnalyzerViewMode::Spectrum.short_label(),
                        move |win, app| {
                            e_view_spec.update(app, |this, cx| {
                                win.focus(&this.focus_handle, cx);
                                this.set_analyzer_view(AnalyzerViewMode::Spectrum, win, cx);
                            });
                        },
                    ),
                    (
                        "view-mode-lufs",
                        AnalyzerViewMode::Loudness.short_label(),
                        move |win, app| {
                            e_view_lufs.update(app, |this, cx| {
                                win.focus(&this.focus_handle, cx);
                                this.set_analyzer_view(AnalyzerViewMode::Loudness, win, cx);
                            });
                        },
                    ),
                );

                let style_slide = self.split_style_anim.pos();
                let main_vis_body: AnyElement = match view_mode {
                    AnalyzerViewMode::Spectrum => {
                        // Fused SPEC view: Left seam-anchored Vertical Spectrum (<- 0 dB) +
                        // Right 2D Scrolling Spectrogram (NOW ->) on a shared logarithmic Y-axis
                        div()
                            .id("fused-spec-pane")
                            .flex_1()
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            .size_full()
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
                            .child(render_fused_spec_canvas(
                                spec_snapshot,
                                self.spectrogram.clone(),
                                self.spectrogram_tex.clone(),
                                self.spec_hover_pos,
                                lang,
                                pal,
                            ))
                            .into_any_element()
                    }
                    AnalyzerViewMode::Loudness => {
                        let lufs_state = self.loudness.clone();
                        let target_lufs = self.norm_target_lufs as f32;
                        let has_content = self.spectrum.has_content;
                        div()
                            .id("lufs-pane")
                            .flex_1()
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            .size_full()
                            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                                if !*hovered && this.lufs_hover_pos.is_some() {
                                    this.lufs_hover_pos = None;
                                    cx.notify();
                                }
                            }))
                            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                                this.lufs_hover_pos = Some(ev.position);
                                cx.notify();
                            }))
                            .child(render_loudness_canvas(
                                lufs_state,
                                target_lufs,
                                has_content,
                                self.lufs_hover_pos,
                                lang,
                                pal,
                            ))
                            .into_any_element()
                    }
                    AnalyzerViewMode::Split => {
                        // Purely flat Level-3 HUD micro-chip (zero 3D shadows, zero hard border)
                        // with tight concentric micro-gap (`4.8 - 1.5 == 3.3`).
                        let chip_bg = mix_col(
                            mix_col(pal.track_bg, pal.bg, 0.38),
                            mix_col(pal.bg, rgb(0x060e18).into(), 0.28),
                            d,
                        )
                        .alpha(lerp_f32(0.78, 0.76, d));
                        let chip_thumb_bg = pal.accent.alpha(lerp_f32(0.16, 0.22, d));
                        let chip_item_w = 36.0_f32;
                        let chip_item_h = 18.0_f32;
                        let chip_gap = 1.5_f32;
                        let chip_pad = 1.5_f32;
                        let chip_outer_r = 4.8_f32;
                        let chip_r = 3.3_f32;
                        let thumb_left =
                            chip_pad + style_slide.clamp(0.0, 1.0) * (chip_item_w + chip_gap);

                        let style_chip_btn = |id: &'static str, target: SplitSpectrumStyle| {
                            let weight =
                                (1.0 - (style_slide - target.slide_pos()).abs()).clamp(0.0, 1.0);
                            let fg = mix_col(pal.muted, pal.accent, weight);
                            let hover_fg = mix_col(pal.text, pal.accent, weight);
                            div()
                                .id(id)
                                .w(px(chip_item_w))
                                .h(px(chip_item_h))
                                .rounded(px(chip_r))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .font_family(FONT_MONO)
                                .text_size(px(9.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(fg)
                                .hover(move |s| s.text_color(hover_fg))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, win, cx| {
                                    cx.stop_propagation();
                                    win.focus(&this.focus_handle, cx);
                                    this.set_split_style(target, win, cx);
                                }))
                                .child(target.short_label())
                        };
                        let style_micro_chip = div()
                            .id("split-style-micro-chip")
                            .absolute()
                            .top(px(19.0))
                            .right(px(62.0))
                            .p(px(chip_pad))
                            .rounded(px(chip_outer_r))
                            .bg(chip_bg)
                            .opacity(0.78)
                            .hover(|s| s.opacity(1.0))
                            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                                if *hovered && this.spec_hover_pos.is_some() {
                                    this.spec_hover_pos = None;
                                    cx.notify();
                                }
                            }))
                            .on_mouse_move(|_, _, cx| cx.stop_propagation())
                            .child(
                                div()
                                    .absolute()
                                    .top(px(chip_pad))
                                    .left(px(thumb_left))
                                    .w(px(chip_item_w))
                                    .h(px(chip_item_h))
                                    .rounded(px(chip_r))
                                    .bg(chip_thumb_bg),
                            )
                            .child(
                                h_flex()
                                    .relative()
                                    .items_center()
                                    .gap(px(chip_gap))
                                    .child(style_chip_btn(
                                        "split-style-bars",
                                        SplitSpectrumStyle::Bars,
                                    ))
                                    .child(style_chip_btn(
                                        "split-style-fft",
                                        SplitSpectrumStyle::Fft,
                                    )),
                            );

                        let spec_pane = div()
                            .id("spectrum-pane")
                            .relative()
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
                                style_slide,
                                self.spec_hover_pos,
                                lang,
                                pal,
                            ))
                            .child(style_micro_chip);
                        let stereo_snapshot = Arc::new(self.stereo.clone());
                        let build_stereo_pane = |id: &'static str, layout: StereoLayout| {
                            div()
                                .id(id)
                                .size_full()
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
                                    self.stereo_hover_pos,
                                    layout,
                                    lang,
                                    pal,
                                ))
                        };

                        if split_stacked {
                            v_flex()
                                .flex_1()
                                .min_h(px(0.0))
                                .w_full()
                                .overflow_hidden()
                                .child(spec_pane)
                                .child(
                                    div()
                                        .h(px(1.0))
                                        .flex_shrink_0()
                                        .w_full()
                                        .px(px(8.0))
                                        .child(
                                            div()
                                                .size_full()
                                                .bg(pal.line.alpha(lerp_f32(0.70, 0.55, d))),
                                        ),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(bottom_strip_h))
                                        .flex_shrink_0()
                                        .overflow_hidden()
                                        .child(build_stereo_pane(
                                            "stereo-pane-bottom",
                                            StereoLayout::BottomStrip,
                                        )),
                                )
                                .into_any_element()
                        } else {
                            h_flex()
                                .flex_1()
                                .min_w(px(0.0))
                                .h_full()
                                .overflow_hidden()
                                .child(spec_pane)
                                .child(
                                    div()
                                        .w(px(1.0))
                                        .flex_shrink_0()
                                        .h_full()
                                        .py(px(8.0))
                                        .child(
                                            div()
                                                .size_full()
                                                .bg(pal.line.alpha(lerp_f32(0.70, 0.55, d))),
                                        ),
                                )
                                .child(
                                    div()
                                        .w(px(right_col_w))
                                        .flex_shrink_0()
                                        .h_full()
                                        .overflow_hidden()
                                        .child(build_stereo_pane(
                                            "stereo-pane-side",
                                            StereoLayout::SideColumn,
                                        )),
                                )
                                .into_any_element()
                        }
                    }
                };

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
                    // Slim instrument header strip (mode label + contextual legend + 3D SPLIT|SPEC|LUFS switcher)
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
                                            .when(lang == Lang::En, |d| d.font_family(FONT_MONO))
                                            .text_size(px(if lang == Lang::En { 10.0 } else { 11.0 }))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(pal.muted)
                                            .child(mode_heading),
                                    )
                                    .when(view_mode == AnalyzerViewMode::Split, |row| {
                                        row.child(
                                            h_flex()
                                                .items_center()
                                                .gap(px(8.0))
                                                .child(band_dot(pal.amber, "LOW"))
                                                .child(band_dot(pal.accent, "MID"))
                                                .child(band_dot(high_dot_col, "HIGH")),
                                        )
                                    })
                                    .when(view_mode == AnalyzerViewMode::Spectrum, |row| {
                                        let floor_s = format!("{}dB", self.spectrum.db_floor as i32);
                                        row.child(
                                            h_flex()
                                                .items_center()
                                                .gap(px(5.0))
                                                .child(
                                                    div()
                                                        .font_family(FONT_MONO)
                                                        .text_size(px(9.0))
                                                        .text_color(pal.muted)
                                                        .child(floor_s),
                                                )
                                                .child(
                                                    div()
                                                        .w(px(52.0))
                                                        .h(px(6.0))
                                                        .rounded_full()
                                                        .bg(linear_gradient(
                                                            90.0,
                                                            linear_color_stop(pal.panel, 0.0),
                                                            linear_color_stop(pal.accent, 0.72),
                                                        ))
                                                        .border_1()
                                                        .border_color(pal.line.alpha(0.65)),
                                                )
                                                .child(
                                                    div()
                                                        .font_family(FONT_MONO)
                                                        .text_size(px(9.0))
                                                        .text_color(pal.amber)
                                                        .child("0dB"),
                                                ),
                                        )
                                    })
                                    .when(view_mode == AnalyzerViewMode::Loudness, |row| {
                                        row.child(
                                            h_flex()
                                                .items_center()
                                                .gap(px(8.0))
                                                .child(band_dot(
                                                    pal.accent,
                                                    lang.pick("SHORT-TERM", "短期 (ST)"),
                                                ))
                                                .child(band_dot(
                                                    high_dot_col,
                                                    lang.pick("MOMENTARY", "瞬时 (MOM)"),
                                                ))
                                                .child(band_dot(
                                                    pal.amber,
                                                    lang.pick("TRUE PEAK", "真峰值 (TP)"),
                                                )),
                                        )
                                    }),
                            )
                            .child(view_switcher),
                    )
                    // Main visualization body
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.0))
                            .w_full()
                            .overflow_hidden()
                            .flex()
                            .child(main_vis_body),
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
                                                .child(lang.pick(
                                                    "AUDIO DEVICE DISCONNECTED · WAITING FOR RECONNECT…",
                                                    "音频设备已断开 · 正在等待重新连接…",
                                                )),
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
                            .w(px(50.0))
                            .h(px(33.0))
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(4.0))
                                    .child(
                                        Icon::new(order_icon(cur_order))
                                            .size(px(14.0))
                                            .text_color(if cur_order != PlayOrder::Order {
                                                pal.accent
                                            } else {
                                                pal.text.alpha(0.84)
                                            }),
                                    )
                                    .child(
                                        Icon::new(if is_open {
                                            IconName::ChevronUp
                                        } else {
                                            IconName::ChevronDown
                                        })
                                        .size(px(11.0))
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
                                    .w(px(184.0))
                                    .p(px(5.0))
                                    .gap(px(2.0))
                                    .bg(pal.panel)
                                    .rounded(px(9.0))
                                    .shadow(glacial_popover_shadows(pal))
                                    .child(
                                        div()
                                            .px(px(8.0))
                                            .pt(px(3.0))
                                            .pb(px(4.0))
                                            .when(lang == Lang::En, |d| d.font_family(FONT_MONO))
                                            .text_size(px(if lang == Lang::En { 10.0 } else { 11.0 }))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(pal.muted)
                                            .child(lang.pick("PLAYBACK ORDER", "播放顺序")),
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
                                            .py(px(6.0))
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
                                                            .child(mode.menu_title_for(lang)),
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
                            // Protruding 3D icon-only hardware transport keys directly on frosted card
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        studio_key("btn-prev", StudioKeyTone::Neutral, pal)
                                            .w(px(42.0))
                                            .h(px(33.0))
                                            .on_click(cx.listener(|this, _, win, cx| {
                                                this.step_track(-1, win, cx);
                                            }))
                                            .child(
                                                Icon::new(IconName::SkipBack)
                                                    .size(px(14.5))
                                                    .text_color(pal.text.alpha(0.84)),
                                            ),
                                    )
                                    .child(
                                        studio_key("btn-play", play_tone, pal)
                                            .w(px(66.0))
                                            .h(px(33.0))
                                            .on_click(cx.listener(|this, _, win, cx| {
                                                this.toggle_play(win, cx);
                                            }))
                                            .child(
                                                div()
                                                    .pb(px(2.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .child(
                                                        Icon::new(if self.snap.is_playing {
                                                            IconName::Pause
                                                        } else {
                                                            IconName::Play
                                                        })
                                                        .size(px(15.5))
                                                        .text_color(play_fg),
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
                                                            .w(px(24.0))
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
                                            .w(px(42.0))
                                            .h(px(33.0))
                                            .on_click(cx.listener(|this, _, win, cx| {
                                                this.step_track(1, win, cx);
                                            }))
                                            .child(
                                                Icon::new(IconName::SkipForward)
                                                    .size(px(14.5))
                                                    .text_color(pal.text.alpha(0.84)),
                                            ),
                                    )
                                    .child(
                                        studio_key("btn-stop", StudioKeyTone::Neutral, pal)
                                            .w(px(42.0))
                                            .h(px(33.0))
                                            .on_click(cx.listener(|this, _, win, cx| {
                                                this.stop(win, cx);
                                            }))
                                            .child(
                                                Icon::new(IconName::Square)
                                                    .size(px(12.0))
                                                    .text_color(pal.text.alpha(0.80)),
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
        let lang = self.lang;
        let d = pal_darkness(pal);
        let dims_label = lb
            .orig_dims
            .map(|(w, h)| format!("{w} × {h} px"))
            .unwrap_or_else(|| lang.pick("Loading…", "加载中…").to_string());
        div()
            .id("cover-lightbox-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .bg(Hsla::black().alpha(lerp_f32(0.45, 0.70, d)))
            .flex()
            .items_center()
            .justify_center()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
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
                                            .font(Font {
                                                family: FONT_TITLE.into(),
                                                weight: FontWeight::BOLD,
                                                fallbacks: Some(title_font_fallbacks()),
                                                ..Default::default()
                                            })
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
                                            .when(lb.orig_dims.is_some(), |d| {
                                                d.font_family(FONT_MONO)
                                            })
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
    use super::{Lang, SignalPathInfo, format_fallback_note, format_signal_path_source};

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
            format_signal_path_source("FLAC · 176.4 kHz · 24-bit", Some(&hi_res), Lang::En),
            "FLAC · 176.4 kHz · 24-bit · 2 ch"
        );
        assert_eq!(
            format_signal_path_source("FLAC · 176.4 kHz · 24-bit", Some(&hi_res), Lang::Zh),
            "FLAC · 176.4 kHz · 24-bit · 2 声道"
        );
        let mono = sample_info(44_100, 1, false, None);
        assert_eq!(
            format_signal_path_source("MP3 · 320 kbps", Some(&mono), Lang::Zh),
            "MP3 · 320 kbps · 44.1 kHz · 单声道"
        );
        let no_rate = sample_info(44_100, 2, false, None);
        assert_eq!(
            format_signal_path_source("MP3 · 320 kbps", Some(&no_rate), Lang::En),
            "MP3 · 320 kbps · 44.1 kHz · 2 ch"
        );
        let dsd = sample_info(2_822_400, 2, true, Some("DSD64"));
        assert_eq!(
            format_signal_path_source("DSD64", Some(&dsd), Lang::En),
            "DSD64 · 2.82 MHz · 1-bit · 2 ch"
        );
    }

    #[test]
    fn fallback_note_localizes_dsd_and_exclusive_notices() {
        assert_eq!(
            format_fallback_note("DoP requires Exclusive · PCM", Lang::En),
            "DoP requires Exclusive · PCM"
        );
        assert_eq!(
            format_fallback_note("DoP requires Exclusive · PCM", Lang::Zh),
            "DoP 需要独占模式 · 已转为 PCM 软解"
        );
        assert_eq!(
            format_fallback_note("DoP unsupported (176.4 kHz rejected) · PCM", Lang::Zh),
            "设备不支持 DoP（176.4 kHz rejected）· 已转为 PCM 软解"
        );
    }
}

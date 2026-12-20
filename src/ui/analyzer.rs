use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::audio::{NormSource, format_gain_db};
use crate::fonts::{FONT_MONO, FONT_TITLE};
use crate::library::fmt_time;
use crate::spectrum::render_spectrum_canvas;
use crate::theme::Palette;
use crate::waveform::{render_level_meter, render_waveform_canvas};
use crate::{LinvernoApp, PlayOrder};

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
                let fade_w = 24.0_f32.min(avail_w * 0.12);
                window.paint_quad(fill(
                    Bounds::new(
                        point(px(ox + avail_w - fade_w), px(oy)),
                        size(px(fade_w), px(h)),
                    ),
                    linear_gradient(
                        90.0,
                        linear_color_stop(pal.panel.alpha(0.0), 0.0),
                        linear_color_stop(pal.panel, 1.0),
                    ),
                ));
                if shift > 2.0 {
                    let lf_alpha = ((shift - 2.0) / 14.0).clamp(0.0, 1.0);
                    window.paint_quad(fill(
                        Bounds::new(point(px(ox), px(oy)), size(px(fade_w * 0.75), px(h))),
                        linear_gradient(
                            90.0,
                            linear_color_stop(pal.panel.alpha(lf_alpha), 0.0),
                            linear_color_stop(pal.panel.alpha(0.0), 1.0),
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

        let mut chain_text = self.snap.chain_label.clone();
        if let Some(ref err) = self.snap.error {
            chain_text = format!("{chain_text}  ·  {err}");
        }

        let play_fg = if self.snap.is_playing {
            pal.amber
        } else {
            pal.accent
        };
        let play_hover = play_fg.alpha(if pal.dark { 0.32 } else { 0.26 });
        let play_active = play_fg.alpha(if pal.dark { 0.42 } else { 0.36 });
        let play_style = ButtonCustomVariant::new(cx)
            .color(play_fg.alpha(0.85))
            .foreground(play_fg)
            .hover(play_hover)
            .hover_foreground(play_fg)
            .active(play_active)
            .shadow(false);

        let hold_active_style = ButtonCustomVariant::new(cx)
            .color(pal.amber.alpha(0.85))
            .foreground(pal.amber)
            .hover(pal.amber.alpha(if pal.dark { 0.32 } else { 0.26 }))
            .hover_foreground(pal.amber)
            .active(pal.amber.alpha(if pal.dark { 0.42 } else { 0.36 }))
            .shadow(false);

        let cover_box = div()
            .size(px(78.0))
            .flex_shrink_0()
            .rounded(px(6.0))
            .overflow_hidden()
            .bg(pal.panel_alt)
            .border_1()
            .border_color(if self.snap.is_playing {
                pal.amber.alpha(0.65)
            } else {
                pal.line
            })
            .flex()
            .items_center()
            .justify_center()
            .child(if let Some(ref cover) = self.cover_image {
                img(ImageSource::Render(cover.clone()))
                    .size_full()
                    .rounded(px(5.0))
                    .object_fit(ObjectFit::Cover)
                    .into_any_element()
            } else {
                Icon::new(if has_track {
                    IconName::Disc3
                } else {
                    IconName::Snowflake
                })
                .size(px(30.0))
                .text_color(if has_track {
                    pal.accent_dim
                } else {
                    pal.muted.alpha(0.45)
                })
                .into_any_element()
            });

        v_flex()
            .flex_1()
            .w_full()
            .p(px(18.0))
            .gap(px(14.0))
            // Spectrum display card (+ floating device-disconnected recovery pill when applicable)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(230.0))
                    .w_full()
                    .bg(pal.panel)
                    .border_1()
                    .border_color(pal.line)
                    .rounded(px(6.0))
                    .p(px(8.0))
                    .child(render_spectrum_canvas(
                        spec_snapshot,
                        pal,
                        self.spec_bounds.clone(),
                    ))
                    .when(self.snap.device_lost, |card| {
                        card.child(
                            div()
                                .absolute()
                                .top(px(14.0))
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
                                        .rounded(px(5.0))
                                        .bg(pal.panel.alpha(0.95))
                                        .border_1()
                                        .border_color(pal.amber.alpha(0.75))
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
                    }),
            )
            // Transport + Album Cover + Waveform card
            .child(
                v_flex()
                    .w_full()
                    .bg(pal.panel)
                    .border_1()
                    .border_color(pal.line)
                    .rounded(px(6.0))
                    .px(px(20.0))
                    .py(px(15.0))
                    .gap(px(12.0))
                    .child(
                        h_flex()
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
                                                    .child(
                                                        div()
                                                            .max_w(px(360.0))
                                                            .truncate()
                                                            .text_size(px(11.5))
                                                            .line_height(px(18.0))
                                                            .text_color(pal.muted)
                                                            .child(chain_text),
                                                    ),
                                            ),
                                    )
                                    // Waveform scrub bar (pixel-accurate hover preview + click/drag seek)
                                    .child(
                                        div()
                                            .id("waveform-scrub")
                                            .h(px(42.0))
                                            .w_full()
                                            .cursor_pointer()
                                            .bg(pal.panel_alt)
                                            .rounded(px(4.0))
                                            .px(px(4.0))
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
                                                    if !this.wave_scrubbing {
                                                        return;
                                                    }
                                                    this.wave_scrubbing = false;
                                                    let ratio = this
                                                        .wave_bounds
                                                        .get()
                                                        .and_then(|b| {
                                                            let w: f32 = b.size.width.into();
                                                            if w > 4.0 {
                                                                let ox: f32 = b.origin.x.into();
                                                                let mx: f32 = ev.position.x.into();
                                                                Some(((mx - ox) / w).clamp(0.0, 1.0))
                                                            } else {
                                                                None
                                                            }
                                                        })
                                                        .or(this.wave_hover_ratio)
                                                        .unwrap_or(0.0);
                                                    let target = this.snap.duration_secs.max(0.0) * ratio;
                                                    this.engine.seek(target as f64);
                                                    this.snap.position_secs = target;
                                                    this.preloaded_for_seq = None;
                                                    cx.notify();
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
                            ),
                    )
                    // Bottom row: Precision studio transport buttons + Real-time LEVEL meter
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                Button::new("btn-prev")
                                    .rounded(px(4.0))
                                    .h(px(31.0))
                                    .px(px(12.0))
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
                                Button::new("btn-play")
                                    .custom(play_style)
                                    .rounded(px(4.0))
                                    .h(px(31.0))
                                    .min_w(px(102.0))
                                    .px(px(16.0))
                                    .border_1()
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        this.toggle_play(win, cx);
                                    }))
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .justify_center()
                                            .gap(px(6.0))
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
                                    ),
                            )
                            .child(
                                Button::new("btn-next")
                                    .rounded(px(4.0))
                                    .h(px(31.0))
                                    .px(px(12.0))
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
                                Button::new("btn-stop")
                                    .rounded(px(4.0))
                                    .h(px(31.0))
                                    .px(px(12.0))
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        this.stop(win, cx);
                                    }))
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                Icon::new(IconName::Square)
                                                    .size(px(11.5))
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
                            )
                            .child(div().w(px(1.0)).h(px(18.0)).mx(px(4.0)).bg(pal.line.alpha(0.85)))
                            .child(
                                Button::new("btn-order")
                                    .rounded(px(4.0))
                                    .h(px(31.0))
                                    .px(px(12.0))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.order = this.order.next();
                                        this.preloaded_for_seq = None;
                                        this.engine.clear_preload();
                                        if this.order == PlayOrder::Shuffle {
                                            let visible: Vec<usize> = this
                                                .filtered_sorted_tracks()
                                                .into_iter()
                                                .map(|t| t.seq)
                                                .collect();
                                            this.rebuild_shuffle_deck(&visible, this.current_seq, None);
                                        }
                                        this.persist_settings();
                                        cx.notify();
                                    }))
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                Icon::new(match self.order {
                                                    PlayOrder::Order | PlayOrder::AlbumOrder => {
                                                        IconName::ListMusic
                                                    }
                                                    PlayOrder::Shuffle => IconName::Shuffle,
                                                    PlayOrder::RepeatOne => IconName::Repeat1,
                                                })
                                                .size(px(12.5))
                                                .text_color(pal.muted),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(pal.text)
                                                    .child(self.order.label()),
                                            ),
                                    ),
                            )
                            .child(
                                Button::new("btn-hold")
                                    .when(self.spectrum.frozen, |b| b.custom(hold_active_style).border_1())
                                    .rounded(px(4.0))
                                    .h(px(31.0))
                                    .px(px(12.0))
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        this.spectrum.frozen = !this.spectrum.frozen;
                                        this.spectrum.settled = false;
                                        this.ensure_raf(win, cx);
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(if self.spectrum.frozen {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::MEDIUM
                                            })
                                            .text_color(if self.spectrum.frozen {
                                                pal.amber
                                            } else {
                                                pal.text
                                            })
                                            .child(if self.spectrum.frozen {
                                                "HOLD ON"
                                            } else {
                                                "Hold"
                                            }),
                                    ),
                            )
                            .child(div().w(px(1.0)).h(px(18.0)).mx(px(4.0)).bg(pal.line.alpha(0.85)))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(pal.muted)
                                            .child("LEVEL"),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .child(render_level_meter(
                                                self.spectrum.level,
                                                pal,
                                                self.meter_bounds.clone(),
                                            )),
                                    ),
                            ),
                    ),
            )
    }
}

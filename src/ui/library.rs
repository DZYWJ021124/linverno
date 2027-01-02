use std::collections::HashSet;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::{ContextMenuExt, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::component::{Icon, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::audio::loudness;
use crate::fonts::FONT_MONO;
use crate::i18n::Lang;
use crate::library::{PlaylistExportScope, SortMode, TrackEntry, fmt_time};
use crate::theme::Palette;
use crate::ui::{
    StudioKeyTone, StudioPopoverTrigger, cool_shadow_base, glacial_card_bg, glacial_card_border,
    glacial_card_shadows, glacial_popover_shadows, lerp_f32, mix_col, pal_darkness,
    recessed_bay_bg, recessed_bay_shadows, recessed_input_shadows, sliding_tab_thumb_style,
    studio_key,
};
use crate::{LinvernoApp, Page};

/// Exact vertical inset required at horizontal offset `dx` inside a rounded rectangle of width `w`
/// and corner radius `r` so a vertical line stays strictly inside all 4 circular corner arcs.
#[inline]
fn rounded_rect_corner_inset_y(dx: f32, w: f32, r: f32) -> f32 {
    if r <= 0.0 || w <= 0.0 {
        return 0.0;
    }
    let dx = dx.clamp(0.0, w);
    if dx < r {
        let u = r - dx;
        r - (r * r - u * u).max(0.0).sqrt()
    } else if dx > w - r {
        let u = dx - (w - r);
        r - (r * r - u * u).max(0.0).sqrt()
    } else {
        0.0
    }
}

/// Renders the Library mini-transport card's full-height left-to-right glacial progress fill,
/// strictly clipped to the card's exact inner rounded corners (`r = 7px`, matching outer
/// `rounded(8px)` minus `1px` border) so neither the fill nor its delicate leading-edge playhead
/// hairline ever protrudes past the rounded corners at any progress ratio from `0%` to `100%`.
fn render_mini_transport_fill(ratio: f32, playing: bool, pal: Palette) -> impl IntoElement {
    let ratio = ratio.clamp(0.0, 1.0);
    canvas(
        move |bounds, _window, _cx| bounds,
        move |bounds, _, window, _cx| {
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            if w <= 2.0 || h <= 2.0 || ratio <= 0.0005 {
                return;
            }
            let ox: f32 = bounds.origin.x.into();
            let oy: f32 = bounds.origin.y.into();
            let fill_w = (w * ratio).clamp(0.0, w);
            if fill_w < 0.5 {
                return;
            }
            let r = 7.0_f32.min(h * 0.5).min(w * 0.5);
            let d = pal_darkness(pal);
            let tint = if playing { pal.accent } else { pal.accent_dim };

            let (top_a, bot_a) = if playing {
                (lerp_f32(0.165, 0.225, d), lerp_f32(0.095, 0.125, d))
            } else {
                (lerp_f32(0.105, 0.145, d), lerp_f32(0.06, 0.075, d))
            };
            let fill_bg = linear_gradient(
                180.0,
                linear_color_stop(tint.alpha(top_a), 0.0),
                linear_color_stop(tint.alpha(bot_a), 1.0),
            );

            // Clip a full-width rounded quad to `[ox, ox + fill_w]`: yields exact circular-arc
            // corner clipping at BOTH left (`0..r`) and right (`w-r..w`) corners!
            let clip_bounds = Bounds::new(point(px(ox), px(oy)), size(px(fill_w), px(h)));
            window.with_content_mask(Some(ContentMask { bounds: clip_bounds }), |window| {
                window.paint_quad(PaintQuad {
                    bounds: Bounds::new(point(px(ox), px(oy)), size(px(w), px(h))),
                    corner_radii: Corners::all(px(r)),
                    background: fill_bg,
                    border_widths: Edges::default(),
                    border_color: transparent_black(),
                    border_style: BorderStyle::Solid,
                });

                // Subtle trailing frost sheen approaching the playhead edge (strictly inside the
                // flat `[ox + r, ox + w - r]` zone so it never intersects the rounded corners).
                let sheen_x0 = (ox + fill_w - 38.0).max(ox + r);
                let sheen_x1 = (ox + fill_w).min(ox + w - r);
                if sheen_x1 > sheen_x0 + 1.0 {
                    let sheen_a = if playing {
                        lerp_f32(0.08, 0.115, d)
                    } else {
                        lerp_f32(0.045, 0.065, d)
                    };
                    window.paint_quad(fill(
                        Bounds::new(
                            point(px(sheen_x0), px(oy)),
                            size(px(sheen_x1 - sheen_x0), px(h)),
                        ),
                        linear_gradient(
                            90.0,
                            linear_color_stop(tint.alpha(0.0), 0.0),
                            linear_color_stop(tint.alpha(sheen_a), 1.0),
                        ),
                    ));
                }
            });

            // Crisp 1.5px leading-edge playhead hairline, chord-clipped to exact circular arcs.
            let edge_w = 1.5_f32;
            if fill_w >= edge_w + 0.5 && fill_w <= w - 1.0 {
                let iy = rounded_rect_corner_inset_y(fill_w - edge_w, w, r)
                    .max(rounded_rect_corner_inset_y(fill_w, w, r))
                    .max(0.5);
                let line_h = h - 2.0 * iy;
                if line_h > 2.0 {
                    let (e_top, e_bot) = if playing {
                        (lerp_f32(0.58, 0.72, d), lerp_f32(0.32, 0.42, d))
                    } else {
                        (lerp_f32(0.36, 0.46, d), lerp_f32(0.20, 0.26, d))
                    };
                    window.paint_quad(fill(
                        Bounds::new(
                            point(px(ox + fill_w - edge_w), px(oy + iy)),
                            size(px(edge_w), px(line_h)),
                        ),
                        linear_gradient(
                            180.0,
                            linear_color_stop(tint.alpha(e_top), 0.0),
                            linear_color_stop(tint.alpha(e_bot), 1.0),
                        ),
                    ));
                }
            }
        },
    )
    .size_full()
}

fn fmt_total_duration(total_secs: f64) -> String {
    let secs = total_secs.round().max(0.0) as u64;
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}h {m:02}m")
    } else {
        format!("{m}:{s:02}")
    }
}

impl LinvernoApp {
    pub(crate) fn render_library_page(
        &self,
        pal: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let lang = self.lang;
        let sorted: Rc<Vec<TrackEntry>> = self.visible_entries_cache.clone();
        let sort_mode = self.sort_mode;

        let sort_icon = |asc: bool, desc: bool| -> Icon {
            if asc {
                Icon::new(IconName::ChevronUp)
                    .size(px(13.0))
                    .text_color(pal.accent)
            } else if desc {
                Icon::new(IconName::ChevronDown)
                    .size(px(13.0))
                    .text_color(pal.accent)
            } else {
                Icon::new(IconName::Minus)
                    .size(px(12.0))
                    .text_color(pal.muted.alpha(0.7))
            }
        };

        let header_cell = |id: &'static str,
                           label: &'static str,
                           width_pct: f32,
                           asc: bool,
                           desc: bool,
                           on_click: Box<dyn Fn(&mut Self)>| {
            h_flex()
                .id(id)
                .w(relative(width_pct))
                .cursor_pointer()
                .items_center()
                .gap(px(5.0))
                .px(px(10.0))
                .py(px(8.0))
                .text_size(px(11.0))
                .font_weight(FontWeight::BOLD)
                .text_color(if asc || desc { pal.accent } else { pal.muted })
                .on_click(cx.listener(move |this, _, win, cx| {
                    on_click(this);
                    this.mark_library_dirty();
                    this.persist_settings();
                    win.focus(&this.focus_handle, cx);
                    cx.notify();
                }))
                .child(label)
                .child(sort_icon(asc, desc))
        };

        let list_body: AnyElement = if sorted.is_empty() {
            v_flex()
                .flex_1()
                .w_full()
                .py(px(64.0))
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .child(
                    Icon::new(IconName::FolderOpen)
                        .size(px(32.0))
                        .text_color(pal.muted.alpha(0.5)),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(pal.muted)
                        .child(if self.tracks.is_empty() {
                            lang.pick(
                                "Drop audio files, playlists (.m3u8/.pls/.cue), or folders anywhere",
                                "将音频文件、播放列表 (.m3u8/.pls/.cue) 或文件夹拖放到此处",
                            )
                        } else {
                            lang.pick("No matching tracks", "未找到匹配的曲目")
                        }),
                )
                .when(self.tracks.is_empty(), |box_el| {
                    box_el.child(
                        h_flex()
                            .pt(px(6.0))
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                studio_key("empty-open-playlist", StudioKeyTone::Accent, pal)
                                    .h(px(30.0))
                                    .px(px(13.0))
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        this.open_load_playlist_as_library_dialog(win, cx);
                                    }))
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                Icon::new(IconName::ListMusic)
                                                    .size(px(13.0))
                                                    .text_color(pal.accent),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(pal.accent)
                                                    .child(lang.pick(
                                                        "New Library from Playlist…",
                                                        "从播放列表新建曲库…",
                                                    )),
                                            ),
                                    ),
                            )
                            .child(
                                studio_key("empty-add-folder", StudioKeyTone::Neutral, pal)
                                    .h(px(30.0))
                                    .px(px(13.0))
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        this.open_add_folder_dialog(win, cx);
                                    }))
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                Icon::new(IconName::FolderOpen)
                                                    .size(px(13.0))
                                                    .text_color(pal.muted),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(pal.text)
                                                    .child(lang.pick("Add Folder…", "添加文件夹…")),
                                            ),
                                    ),
                            ),
                    )
                })
                .into_any_element()
        } else {
            let item_count = sorted.len();
            let entity = cx.entity().clone();
            let current_seq = self.current_seq;
            let selected_seq = self.selected_seq;
            let selected_seqs: Option<Rc<HashSet<usize>>> =
                (!self.selected_seqs.is_empty()).then(|| Rc::new(self.selected_seqs.clone()));
            let queued_seqs: Option<Rc<HashSet<usize>>> =
                (!self.up_next.is_empty()).then(|| Rc::new(self.up_next.iter().copied().collect()));
            let show_track_num = matches!(sort_mode, SortMode::AlbumAsc | SortMode::AlbumDesc);
            let is_playing = self.snap.is_playing;
            let offline_count_menu = self.offline_count;
            let rows_data = sorted.clone();

            // O(1) virtualized uniform_list: renders ONLY visible viewport rows (~15) even with 10,000+ tracks!
            uniform_list("library-scroll", item_count, move |range, _window, _cx| {
                let mut out = Vec::with_capacity(range.len());
                for row_idx in range {
                    let Some(track) = rows_data.get(row_idx) else {
                        continue;
                    };
                    let seq = track.seq;
                    let is_cur = current_seq == Some(seq);
                    let is_sel = selected_seqs.as_ref().is_some_and(|s| s.contains(&seq))
                        || selected_seq == Some(seq);
                    let is_queued = queued_seqs.as_ref().is_some_and(|q| q.contains(&seq));
                    let is_offline = track.offline;
                    let tr_num = track.meta.track_number;
                    let title = track.meta.title.clone();
                    let artist = track.meta.artist.clone();
                    let album = track.meta.album.clone();
                    let spec = track.spec.clone();
                    let dur_text = if track.meta.duration_secs > 0.0 {
                        fmt_time(track.meta.duration_secs)
                    } else {
                        "—".to_string()
                    };
                    let path_for_menu = track.meta.path.clone();

                    let row_bg = if is_sel {
                        pal.accent_soft
                    } else if is_cur {
                        pal.amber_soft
                    } else {
                        transparent_black()
                    };

                    let left_bar_col = if is_sel {
                        pal.accent
                    } else if is_cur {
                        pal.amber
                    } else {
                        transparent_black()
                    };

                    let e_click = entity.clone();
                    let e_ctx = entity.clone();
                    let batch_n = if is_sel {
                        selected_seqs.as_ref().map_or(1, |s| s.len().max(1))
                    } else {
                        1
                    };
                    out.push(
                        h_flex()
                            .id(("track-row", seq))
                            .relative()
                            .w_full()
                            .h(px(38.0))
                            .pl(px(3.0))
                            .pr(px(10.0))
                            .flex_shrink_0()
                            .items_center()
                            .bg(row_bg)
                            .when(is_offline, |r| r.opacity(0.55))
                            .hover(move |s| {
                                s.bg(if is_sel {
                                    pal.accent_soft
                                } else if is_cur {
                                    pal.amber_soft
                                } else {
                                    pal.panel_alt
                                })
                            })
                            .border_b_1()
                            .border_color(pal.line.alpha(0.28))
                            .cursor_pointer()
                            .on_click(move |ev: &ClickEvent, win, app| {
                                e_click.update(app, |this, cx| {
                                    win.focus(&this.focus_handle, cx);
                                    let mods = ev.modifiers();
                                    let ctrl = mods.control || mods.platform;
                                    let shift = mods.shift;
                                    if ev.click_count() >= 2 && !ctrl && !shift {
                                        this.play_seq_from_view(seq, true, win, cx);
                                        return;
                                    }
                                    if shift {
                                        this.ensure_visible_cache();
                                        let visible: Vec<usize> = this
                                            .visible_entries_cache
                                            .iter()
                                            .map(|t| t.seq)
                                            .collect();
                                        let target_idx = visible
                                            .iter()
                                            .position(|&s| s == seq)
                                            .unwrap_or(row_idx.min(visible.len().saturating_sub(1)));
                                        this.select_range_to(&visible, target_idx);
                                    } else if ctrl {
                                        if this.selected_seqs.contains(&seq) {
                                            this.selected_seqs.remove(&seq);
                                            if this.selected_seq == Some(seq) {
                                                this.selected_seq =
                                                    this.selected_seqs.iter().next().copied();
                                            }
                                        } else {
                                            this.selected_seqs.insert(seq);
                                            this.selected_seq = Some(seq);
                                            this.selection_anchor = Some(seq);
                                        }
                                    } else {
                                        this.select_single(seq);
                                    }
                                    cx.notify();
                                });
                            })
                            .context_menu(move |menu, _, _| {
                                let e_play = e_ctx.clone();
                                let e_next = e_ctx.clone();
                                let e_add = e_ctx.clone();
                                let e_exp = e_ctx.clone();
                                let e_rev = e_ctx.clone();
                                let e_info = e_ctx.clone();
                                let e_rem = e_ctx.clone();
                                let e_off = e_ctx.clone();
                                let p_rev = path_for_menu.clone();
                                let next_lbl = match (lang, batch_n > 1) {
                                    (Lang::En, true) => format!("Play Next ({batch_n})"),
                                    (Lang::En, false) => "Play Next".to_string(),
                                    (Lang::Zh, true) => format!("下一首播放 ({batch_n})"),
                                    (Lang::Zh, false) => "下一首播放".to_string(),
                                };
                                let add_lbl = match (lang, batch_n > 1) {
                                    (Lang::En, true) => format!("Add {batch_n} Tracks to Up Next"),
                                    (Lang::En, false) => "Add to Up Next Queue".to_string(),
                                    (Lang::Zh, true) => format!("将 {batch_n} 首加入待播队列"),
                                    (Lang::Zh, false) => "加入待播队列".to_string(),
                                };
                                let exp_lbl = match (lang, batch_n > 1) {
                                    (Lang::En, true) => {
                                        format!("Export {batch_n} Tracks to Playlist…")
                                    }
                                    (Lang::En, false) => "Export Track to Playlist…".to_string(),
                                    (Lang::Zh, true) => {
                                        format!("导出 {batch_n} 首为播放列表…")
                                    }
                                    (Lang::Zh, false) => "导出曲目为播放列表…".to_string(),
                                };
                                fn collect_batch_targets(t: &mut LinvernoApp, seq: usize) -> Vec<usize> {
                                    if t.selected_seqs.contains(&seq) && t.selected_seqs.len() > 1 {
                                        t.ensure_visible_cache();
                                        t.visible_entries_cache
                                            .iter()
                                            .filter(|e| t.selected_seqs.contains(&e.seq))
                                            .map(|e| e.seq)
                                            .collect()
                                    } else {
                                        vec![seq]
                                    }
                                }
                                let mut m = menu.min_w(px(210.0))
                                    .item(
                                        PopupMenuItem::new(lang.pick("Play Now", "立即播放"))
                                            .on_click(move |_, win, app| {
                                                e_play.update(app, |t, cx| {
                                                    t.play_seq_from_view(seq, true, win, cx)
                                                });
                                            }),
                                    )
                                    .item(PopupMenuItem::new(next_lbl).on_click(
                                        move |_, _, app| {
                                            e_next.update(app, |t, cx| {
                                                let targets = collect_batch_targets(t, seq);
                                                t.queue_play_next_many(&targets, cx);
                                            });
                                        },
                                    ))
                                    .item(PopupMenuItem::new(add_lbl).on_click(
                                        move |_, _, app| {
                                            e_add.update(app, |t, cx| {
                                                let targets = collect_batch_targets(t, seq);
                                                t.queue_add_back_many(&targets, cx);
                                            });
                                        },
                                    ))
                                    .separator()
                                    .item(PopupMenuItem::new(exp_lbl).on_click(
                                        move |_, win, app| {
                                            e_exp.update(app, |t, cx| {
                                                let targets = collect_batch_targets(t, seq);
                                                t.open_export_playlist_dialog(
                                                    PlaylistExportScope::Selected,
                                                    Some(targets),
                                                    win,
                                                    cx,
                                                );
                                            });
                                        },
                                    ))
                                    .item(
                                        PopupMenuItem::new(lang.pick(
                                            "Reveal in Explorer",
                                            "在资源管理器中显示",
                                        ))
                                        .on_click(move |_, _, app| {
                                            let p = p_rev.clone();
                                            e_rev.update(app, |t, _| t.reveal_in_explorer(&p));
                                        }),
                                    )
                                    .item(
                                        PopupMenuItem::new(lang.pick("Track Info…", "曲目信息…"))
                                            .on_click(move |_, _, app| {
                                                e_info.update(app, |t, cx| {
                                                    t.track_info_seq = Some(seq);
                                                    cx.notify();
                                                });
                                            }),
                                    )
                                    .separator()
                                    .item(
                                        PopupMenuItem::new(
                                            lang.pick("Remove from Library", "从曲库移除"),
                                        )
                                        .on_click(move |_, win, app| {
                                            e_rem.update(app, |t, cx| {
                                                if !t.selected_seqs.contains(&seq) {
                                                    t.select_single(seq);
                                                }
                                                t.remove_selected_track(win, cx);
                                            });
                                        }),
                                    );
                                if offline_count_menu > 0 {
                                    m = m.item(
                                        PopupMenuItem::new(
                                            lang.format_clean_offline_menu(offline_count_menu),
                                        )
                                        .on_click(move |_, win, app| {
                                            e_off.update(app, |t, cx| {
                                                t.remove_offline_tracks(win, cx);
                                            });
                                        }),
                                    );
                                }
                                m
                            })
                            .child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .top_0()
                                    .bottom_0()
                                    .w(px(3.0))
                                    .bg(left_bar_col),
                            )
                            .child(
                                h_flex()
                                    .w(relative(0.33))
                                    .pl(px(10.0))
                                    .pr(px(6.0))
                                    .gap(px(7.0))
                                    .items_center()
                                    .overflow_hidden()
                                    .when(is_cur, |this| {
                                        this.child(
                                            Icon::new(if is_playing {
                                                IconName::Play
                                            } else {
                                                IconName::Pause
                                            })
                                            .size(px(11.5))
                                            .text_color(pal.amber),
                                        )
                                    })
                                    .when(!is_cur && show_track_num && tr_num > 0, |this| {
                                        this.child(
                                            div()
                                                .flex_shrink_0()
                                                .font_family(FONT_MONO)
                                                .text_size(px(11.0))
                                                .text_color(pal.muted.alpha(0.8))
                                                .child(format!("{tr_num:02}")),
                                        )
                                    })
                                    .child(
                                        div()
                                            .min_w(px(0.0))
                                            .text_size(px(13.5))
                                            .line_height(px(22.0))
                                            .truncate()
                                            .font_weight(if is_cur {
                                                FontWeight::BOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if is_cur { pal.amber } else { pal.text })
                                            .child(title),
                                    )
                                    .when(is_offline, |this| {
                                        this.child(
                                            div()
                                                .flex_shrink_0()
                                                .px(px(5.0))
                                                .py(px(1.0))
                                                .rounded(px(3.0))
                                                .bg(pal.panel_alt)
                                                .border_1()
                                                .border_color(pal.line)
                                                .when(lang == Lang::En, |d| d.font_family(FONT_MONO))
                                                .text_size(px(9.5))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(pal.muted)
                                                .child(lang.pick("OFFLINE", "离线")),
                                        )
                                    })
                                    .when(is_queued && !is_cur, |this| {
                                        this.child(
                                            div()
                                                .flex_shrink_0()
                                                .px(px(5.0))
                                                .py(px(1.0))
                                                .rounded(px(3.0))
                                                .bg(pal.accent_soft)
                                                .border_1()
                                                .border_color(pal.accent.alpha(0.45))
                                                .when(lang == Lang::En, |d| d.font_family(FONT_MONO))
                                                .text_size(px(9.5))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(pal.accent)
                                                .child(lang.pick("NEXT", "待播")),
                                        )
                                    })
                                    .when(is_cur, |this| {
                                        this.child(
                                            div()
                                                .flex_shrink_0()
                                                .px(px(5.0))
                                                .py(px(1.0))
                                                .rounded(px(3.0))
                                                .bg(pal.amber_soft)
                                                .border_1()
                                                .border_color(pal.amber.alpha(0.5))
                                                .when(lang == Lang::En, |d| d.font_family(FONT_MONO))
                                                .text_size(px(9.5))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(pal.amber)
                                                .child(if is_playing {
                                                    lang.pick("PLAYING", "播放中")
                                                } else {
                                                    lang.pick("PAUSED", "已暂停")
                                                }),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .w(relative(0.21))
                                    .px(px(10.0))
                                    .text_size(px(13.0))
                                    .line_height(px(21.0))
                                    .truncate()
                                    .text_color(if is_cur { pal.text } else { pal.muted })
                                    .child(artist),
                            )
                            .child(
                                div()
                                    .w(relative(0.20))
                                    .px(px(10.0))
                                    .text_size(px(13.0))
                                    .line_height(px(21.0))
                                    .truncate()
                                    .text_color(if is_cur { pal.text } else { pal.muted })
                                    .child(album),
                            )
                            .child(
                                div()
                                    .w(relative(0.18))
                                    .px(px(10.0))
                                    .when(crate::fonts::all_in_bundled_mono(&spec), |d| {
                                        d.font_family(FONT_MONO)
                                    })
                                    .text_size(px(11.5))
                                    .line_height(px(18.0))
                                    .truncate()
                                    .text_color(pal.accent_dim)
                                    .child(spec),
                            )
                            .child(
                                div()
                                    .w(relative(0.08))
                                    .px(px(8.0))
                                    .font_family(FONT_MONO)
                                    .text_size(px(11.5))
                                    .line_height(px(18.0))
                                    .text_right()
                                    .text_color(if is_cur { pal.amber } else { pal.muted })
                                    .child(dur_text),
                            ),
                    );
                }
                out
            })
            .flex_1()
            .w_full()
            .h_full()
            .track_scroll(&self.lib_scroll)
            .into_any_element()
        };

        let sel_count = self.selected_seqs.len().max(usize::from(self.selected_seq.is_some()));
        let remove_lbl = lang.format_remove_btn(sel_count);
        let clear_confirm = self.is_clear_confirm_active();
        let offline_count = self.offline_count;
        let q_count = self.up_next.len();
        let is_filtered = !self.search_query.trim().is_empty();
        let vis_dur_secs = self.visible_dur_secs;
        let base_count = lang.format_track_count(sorted.len(), self.tracks.len(), is_filtered);
        let stats = if sel_count > 1 {
            format!("{base_count}  ·  {}", lang.format_selected_count(sel_count))
        } else if let Some(ref hint) = self.status_hint {
            format!("{base_count}  ·  {hint}")
        } else if vis_dur_secs >= 1.0 {
            format!("{base_count}  ·  {}", fmt_total_duration(vis_dur_secs))
        } else {
            base_count
        };
        let search_focused = self.search_input.focus_handle(cx).is_focused(window);
        let total_tracks_count = self.tracks.len();
        let filtered_tracks_count = sorted.len();
        let e_pl = cx.entity().clone();
        let d_pl = pal_darkness(pal);

        let playlist_trigger = StudioPopoverTrigger::new(move |is_open| {
            studio_key(
                "lib-playlist-menu",
                if is_open {
                    StudioKeyTone::Accent
                } else {
                    StudioKeyTone::Neutral
                },
                pal,
            )
            .h(px(30.0))
            .px(px(11.0))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(5.5))
                    .child(
                        Icon::new(IconName::ListMusic)
                            .size(px(12.5))
                            .text_color(if is_open { pal.accent } else { pal.muted }),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if is_open { pal.accent } else { pal.text })
                            .child(lang.pick("Playlist", "播放列表")),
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

        let playlist_popover = Popover::new("lib-playlist-pop")
            .anchor(Anchor::TopLeft)
            .offset(px(6.0))
            .appearance(false)
            .trigger(playlist_trigger)
            .content(move |_, _, pop_cx| {
                let hover_row = mix_col(pal.panel, pal.accent, lerp_f32(0.08, 0.14, d_pl));
                let can_export_all = total_tracks_count > 0;
                let can_export_filtered = is_filtered && filtered_tracks_count > 0;
                let can_export_sel = sel_count > 0 && total_tracks_count > 0;

                let e_new_empty = e_pl.clone();
                let e_new_tab = e_pl.clone();
                let e_load = e_pl.clone();
                let e_imp = e_pl.clone();
                let e_exp_all = e_pl.clone();
                let e_exp_flt = e_pl.clone();
                let e_exp_sel = e_pl.clone();

                let make_row = |id: &'static str, icon: IconName, title: String, enabled: bool| {
                    h_flex()
                        .id(id)
                        .w_full()
                        .items_center()
                        .gap(px(9.0))
                        .px(px(9.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .when(enabled, |r| {
                            r.cursor_pointer().hover(move |s| s.bg(hover_row))
                        })
                        .when(!enabled, |r| r.opacity(0.45))
                        .child(
                            Icon::new(icon)
                                .size(px(13.5))
                                .text_color(if enabled { pal.accent } else { pal.muted }),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.text)
                                .child(title),
                        )
                };

                let mut menu = v_flex()
                    .w(px(248.0))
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
                            .child(lang.pick("PLAYLIST", "播放列表")),
                    )
                    .child(
                        make_row(
                            "pl-act-new-tab-file",
                            IconName::FolderInput,
                            lang.pick("New Playlist Tab from File…", "从播放列表新建歌单…")
                                .to_string(),
                            true,
                        )
                        .on_click(pop_cx.listener(move |state, _, win, cx| {
                            e_new_tab.update(cx, |this, cx| {
                                this.open_new_playlist_from_file_dialog(win, cx);
                            });
                            state.dismiss(win, cx);
                        })),
                    )
                    .child(
                        make_row(
                            "pl-act-new-empty",
                            IconName::Plus,
                            lang.pick("New Empty Playlist", "新建空白歌单").to_string(),
                            true,
                        )
                        .on_click(pop_cx.listener(move |state, _, win, cx| {
                            e_new_empty.update(cx, |this, cx| {
                                this.create_new_playlist(None, false, win, cx);
                            });
                            state.dismiss(win, cx);
                        })),
                    )
                    .child(
                        make_row(
                            "pl-act-load-replace",
                            IconName::ListMusic,
                            lang.pick("Replace Current from File…", "从文件替换当前歌单…")
                                .to_string(),
                            true,
                        )
                        .on_click(pop_cx.listener(move |state, _, win, cx| {
                            e_load.update(cx, |this, cx| {
                                this.open_load_playlist_as_library_dialog(win, cx);
                            });
                            state.dismiss(win, cx);
                        })),
                    )
                    .child(
                        make_row(
                            "pl-act-import-append",
                            IconName::ListPlus,
                            lang.pick("Import Playlist (Append)…", "导入播放列表（追加）…")
                                .to_string(),
                            true,
                        )
                        .on_click(pop_cx.listener(move |state, _, win, cx| {
                            e_imp.update(cx, |this, cx| {
                                this.open_import_playlist_dialog(win, cx);
                            });
                            state.dismiss(win, cx);
                        })),
                    )
                    .child(
                        div()
                            .my(px(4.0))
                            .mx(px(6.0))
                            .h(px(1.0))
                            .bg(pal.line.alpha(0.6)),
                    )
                    .child({
                        let lbl = match (lang, can_export_all) {
                            (Lang::En, true) => {
                                format!("Export Current Playlist ({total_tracks_count})…")
                            }
                            (Lang::En, false) => "Export Current Playlist…".to_string(),
                            (Lang::Zh, true) => {
                                format!("导出当前歌单 ({total_tracks_count})…")
                            }
                            (Lang::Zh, false) => "导出当前歌单…".to_string(),
                        };
                        let row = make_row(
                            "pl-act-export-all",
                            IconName::Save,
                            lbl,
                            can_export_all,
                        );
                        if can_export_all {
                            row.on_click(pop_cx.listener(move |state, _, win, cx| {
                                e_exp_all.update(cx, |this, cx| {
                                    this.open_export_playlist_dialog(
                                        PlaylistExportScope::FullLibrary,
                                        None,
                                        win,
                                        cx,
                                    );
                                });
                                state.dismiss(win, cx);
                            }))
                        } else {
                            row
                        }
                    });

                if can_export_filtered {
                    menu = menu.child(
                        make_row(
                            "pl-act-export-filtered",
                            IconName::ListFilter,
                            match lang {
                                Lang::En => {
                                    format!("Export Filtered View ({filtered_tracks_count})…")
                                }
                                Lang::Zh => {
                                    format!("导出当前筛选 ({filtered_tracks_count})…")
                                }
                            },
                            true,
                        )
                        .on_click(pop_cx.listener(move |state, _, win, cx| {
                            e_exp_flt.update(cx, |this, cx| {
                                this.open_export_playlist_dialog(
                                    PlaylistExportScope::VisibleFiltered,
                                    None,
                                    win,
                                    cx,
                                );
                            });
                            state.dismiss(win, cx);
                        })),
                    );
                }

                if can_export_sel {
                    menu = menu.child(
                        make_row(
                            "pl-act-export-selected",
                            IconName::FileDown,
                            match lang {
                                Lang::En => format!("Export Selected ({sel_count})…"),
                                Lang::Zh => format!("导出已选曲目 ({sel_count})…"),
                            },
                            true,
                        )
                        .on_click(pop_cx.listener(move |state, _, win, cx| {
                            e_exp_sel.update(cx, |this, cx| {
                                this.open_export_playlist_dialog(
                                    PlaylistExportScope::Selected,
                                    None,
                                    win,
                                    cx,
                                );
                            });
                            state.dismiss(win, cx);
                        })),
                    );
                }

                menu
            });

        // Native borderless recessed trough + critically-damped sliding matte satin thumb
        // (matching `ANALYZER | LIBRARY` and `SPLIT | SPEC | LUFS` physics and concentric radii),
        // with invariant per-tab widths (zero layout jump on switch) and a quiet `+` trigger beside it.
        let card_playlist_shelf = {
            let d_strip = pal_darkness(pal);
            let (thumb_bg, thumb_shadows) = sliding_tab_thumb_style(pal);
            let add_hover_bg = mix_col(pal.panel, pal.accent, lerp_f32(0.08, 0.14, d_strip))
                .alpha(lerp_f32(0.75, 0.55, d_strip));
            let pl_count = self.playlists.len().max(1);
            let playing_pl_id = if pl_count > 1 && self.current_seq.is_some() {
                self.playing_playlist_id.as_deref()
            } else {
                None
            };
            let is_playing_now = self.snap.is_playing;
            let entity_pl = cx.entity().clone();

            const ITEM_H: f32 = 23.0;
            const GAP: f32 = 2.0;
            const PAD: f32 = 2.0;
            const OUTER_R: f32 = 7.5;
            const THUMB_R: f32 = 5.5;
            const FONT_SZ: f32 = 11.5;

            let max_tab_w: f32 = if pl_count > 6 {
                (660.0 / pl_count as f32).clamp(64.0, 156.0)
            } else {
                172.0
            };

            let mut tab_font = crate::fonts::ui_font();
            tab_font.weight = FontWeight::SEMIBOLD;

            let mut tab_x = Vec::with_capacity(pl_count);
            let mut tab_w = Vec::with_capacity(pl_count);
            let mut labels = Vec::with_capacity(pl_count);
            let mut any_renaming = false;
            let mut cursor_x = PAD;

            for pl in &self.playlists {
                let is_renaming = self.renaming_playlist_id.as_deref() == Some(pl.id.as_str());
                let is_playing_pl = playing_pl_id == Some(pl.id.as_str());
                let label = pl.display_name(lang);
                let w = if is_renaming {
                    any_renaming = true;
                    136.0_f32
                } else {
                    let text_w: f32 = if label.is_empty() {
                        0.0
                    } else {
                        let run = [TextRun {
                            len: label.len(),
                            font: tab_font.clone(),
                            color: pal.text,
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        }];
                        window
                            .text_system()
                            .shape_line(SharedString::from(label.clone()), px(FONT_SZ), &run, None)
                            .width
                            .into()
                    };
                    let dot_w = if is_playing_pl { 4.5 + 5.5 } else { 0.0 };
                    // Identical width across active & inactive states: zero horizontal jump!
                    (22.0 + dot_w + text_w.ceil() + 2.0).clamp(54.0, max_tab_w)
                };
                tab_x.push(cursor_x);
                tab_w.push(w);
                labels.push(label);
                cursor_x += w + GAP;
            }

            let slide = self
                .playlist_anim
                .pos()
                .clamp(0.0, pl_count.saturating_sub(1) as f32);
            let i0 = (slide.floor() as usize).min(tab_x.len().saturating_sub(1));
            let i1 = (i0 + 1).min(tab_x.len().saturating_sub(1));
            let frac = (slide - i0 as f32).clamp(0.0, 1.0);
            let thumb_left = tab_x
                .get(i0)
                .zip(tab_x.get(i1))
                .map(|(&a, &b)| lerp_f32(a, b, frac))
                .unwrap_or(PAD);
            let thumb_w = tab_w
                .get(i0)
                .zip(tab_w.get(i1))
                .map(|(&a, &b)| lerp_f32(a, b, frac))
                .unwrap_or(72.0);

            let mut tabs_row = h_flex().relative().items_center().gap(px(GAP));

            for (pl_idx, pl) in self.playlists.iter().enumerate() {
                let is_playing_pl = playing_pl_id == Some(pl.id.as_str());
                let is_renaming = self.renaming_playlist_id.as_deref() == Some(pl.id.as_str());
                let w = tab_w[pl_idx];
                let label = labels[pl_idx].clone();
                let pl_id_click = pl.id.clone();
                let pl_id_ctx = pl.id.clone();

                if is_renaming {
                    tabs_row = tabs_row.child(
                        div()
                            .id(("pl-tab-rename", pl_idx))
                            .w(px(w))
                            .h(px(ITEM_H))
                            .flex_shrink_0()
                            .px(px(6.0))
                            .rounded(px(THUMB_R))
                            .bg(pal.panel)
                            .border_1()
                            .border_color(pal.accent.alpha(0.65))
                            .flex()
                            .items_center()
                            .child(
                                Input::new(&self.playlist_rename_input)
                                    .appearance(false)
                                    .xsmall(),
                            ),
                    );
                    continue;
                }

                let weight = (1.0 - (slide - pl_idx as f32).abs()).clamp(0.0, 1.0);
                let fg = mix_col(pal.muted, pal.accent, weight);
                let hover_fg = mix_col(pal.text, pal.accent, weight);
                let dot_col = if is_playing_now {
                    pal.amber
                } else {
                    pal.amber.alpha(0.55)
                };

                let e_ctx = entity_pl.clone();
                let can_delete = pl_count > 1;
                tabs_row = tabs_row.child(
                    h_flex()
                        .id(("pl-tab", pl_idx))
                        .w(px(w))
                        .h(px(ITEM_H))
                        .flex_shrink_0()
                        .px(px(10.0))
                        .gap(px(5.5))
                        .items_center()
                        .justify_center()
                        .rounded(px(THUMB_R))
                        .cursor_pointer()
                        .text_size(px(FONT_SZ))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(fg)
                        .hover(move |s| s.text_color(hover_fg))
                        .on_click(cx.listener(move |this, ev: &ClickEvent, win, cx| {
                            if ev.click_count() >= 2 && pl_idx == this.active_playlist_idx {
                                this.start_rename_playlist(pl_id_click.clone(), win, cx);
                            } else {
                                this.switch_playlist(pl_idx, win, cx);
                            }
                        }))
                        .context_menu(move |menu, _, _| {
                            let e_ren = e_ctx.clone();
                            let e_dup = e_ctx.clone();
                            let e_exp = e_ctx.clone();
                            let e_del = e_ctx.clone();
                            let id_ren = pl_id_ctx.clone();
                            let mut m = menu
                                .item(
                                    PopupMenuItem::new(lang.pick("Rename…", "重命名…")).on_click(
                                        move |_, win, app| {
                                            e_ren.update(app, |this, cx| {
                                                this.start_rename_playlist(
                                                    id_ren.clone(),
                                                    win,
                                                    cx,
                                                );
                                            });
                                        },
                                    ),
                                )
                                .item(
                                    PopupMenuItem::new(lang.pick("Duplicate", "复制副本"))
                                        .on_click(move |_, win, app| {
                                            e_dup.update(app, |this, cx| {
                                                this.duplicate_playlist(pl_idx, win, cx);
                                            });
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new(lang.pick(
                                        "Export Playlist…",
                                        "导出歌单…",
                                    ))
                                    .on_click(move |_, win, app| {
                                        e_exp.update(app, |this, cx| {
                                            this.open_export_specific_playlist_dialog(
                                                pl_idx, win, cx,
                                            );
                                        });
                                    }),
                                );
                            if can_delete {
                                m = m.separator().item(
                                    PopupMenuItem::new(lang.pick(
                                        "Delete Playlist",
                                        "删除歌单",
                                    ))
                                    .on_click(move |_, win, app| {
                                        e_del.update(app, |this, cx| {
                                            this.delete_playlist(pl_idx, win, cx);
                                        });
                                    }),
                                );
                            }
                            m
                        })
                        .when(is_playing_pl, |el| {
                            el.child(
                                div()
                                    .size(px(4.5))
                                    .rounded(px(2.25))
                                    .flex_shrink_0()
                                    .bg(dot_col),
                            )
                        })
                        .child(div().min_w(px(0.0)).truncate().child(label)),
                );
            }

            let trough = div()
                .relative()
                .flex_shrink_0()
                .p(px(PAD))
                .rounded(px(OUTER_R))
                .bg(recessed_bay_bg(pal))
                .shadow(recessed_bay_shadows(pal))
                .when(!any_renaming, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top(px(PAD))
                            .left(px(thumb_left))
                            .w(px(thumb_w))
                            .h(px(ITEM_H))
                            .rounded(px(THUMB_R))
                            .bg(thumb_bg)
                            .shadow(thumb_shadows),
                    )
                })
                .child(tabs_row);

            // Quiet inline `+` trigger sitting outside the segmented trough (same 27px height)
            let add_btn = div()
                .id("pl-tab-add")
                .size(px(ITEM_H + PAD * 2.0))
                .flex_shrink_0()
                .rounded(px(7.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_color(pal.muted)
                .hover(move |s| s.bg(add_hover_bg).text_color(pal.accent))
                .on_click(cx.listener(|this, _, win, cx| {
                    this.create_new_playlist(None, false, win, cx);
                }))
                .child(Icon::new(IconName::Plus).size(px(13.0)));

            h_flex()
                .flex_shrink_0()
                .w_full()
                .rounded_t(px(7.0))
                .px(px(12.0))
                .py(px(7.0))
                .gap(px(12.0))
                .bg(pal.panel_alt.alpha(lerp_f32(0.56, 0.50, d_strip)))
                .border_b_1()
                .border_color(pal.line.alpha(0.55))
                .justify_between()
                .items_center()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w(px(0.0))
                        .items_center()
                        .gap(px(6.0))
                        .child(trough)
                        .child(add_btn),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(pal.muted)
                        .child(stats),
                )
        };

        v_flex()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .p(px(18.0))
            .gap(px(12.0))
            // Library toolbar: Sculpted 3D action bay + Search input
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        studio_key("lib-add-files", StudioKeyTone::Neutral, pal)
                                            .h(px(30.0))
                                            .px(px(12.0))
                                            .on_click(cx.listener(|this, _, win, cx| {
                                                this.open_add_files_dialog(win, cx);
                                            }))
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap(px(6.0))
                                                    .child(
                                                        Icon::new(IconName::FolderPlus)
                                                            .size(px(12.5))
                                                            .text_color(pal.muted),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(12.0))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(pal.text)
                                                            .child(lang.pick(
                                                                "Add Files",
                                                                "添加文件",
                                                            )),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        studio_key("lib-add-folder", StudioKeyTone::Neutral, pal)
                                            .h(px(30.0))
                                            .px(px(12.0))
                                            .on_click(cx.listener(|this, _, win, cx| {
                                                this.open_add_folder_dialog(win, cx);
                                            }))
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap(px(6.0))
                                                    .child(
                                                        Icon::new(IconName::FolderOpen)
                                                            .size(px(12.5))
                                                            .text_color(pal.muted),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(12.0))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(pal.text)
                                                            .child(lang.pick(
                                                                "Add Folder",
                                                                "添加文件夹",
                                                            )),
                                                    ),
                                            ),
                                    )
                                    .child(playlist_popover)
                                    .child(
                                        studio_key("lib-remove", StudioKeyTone::Neutral, pal)
                                            .h(px(30.0))
                                            .px(px(12.0))
                                            .on_click(cx.listener(|this, _, win, cx| {
                                                this.remove_selected_track(win, cx);
                                            }))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(pal.text)
                                                    .child(remove_lbl),
                                            ),
                                    )
                                    .child(
                                        studio_key(
                                            "lib-clear",
                                            if clear_confirm {
                                                StudioKeyTone::Amber
                                            } else {
                                                StudioKeyTone::Neutral
                                            },
                                            pal,
                                        )
                                        .h(px(30.0))
                                        .px(px(12.0))
                                        .on_click(cx.listener(|this, _, win, cx| {
                                            this.request_clear_library(win, cx);
                                        }))
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .font_weight(if clear_confirm {
                                                    FontWeight::BOLD
                                                } else {
                                                    FontWeight::MEDIUM
                                                })
                                                .text_color(if clear_confirm {
                                                    pal.amber
                                                } else {
                                                    pal.muted
                                                })
                                                .child(if clear_confirm {
                                                    lang.pick("Confirm Clear?", "确认清空？")
                                                } else {
                                                    lang.pick("Clear", "清空")
                                                }),
                                        ),
                                    ),
                            )
                            .when(offline_count > 0, |row| {
                                row.child(
                                    studio_key("lib-clean-offline", StudioKeyTone::Amber, pal)
                                        .flex_shrink_0()
                                        .h(px(28.0))
                                        .px(px(10.0))
                                        .on_click(cx.listener(|this, _, win, cx| {
                                            this.remove_offline_tracks(win, cx);
                                        }))
                                        .child(
                                            div()
                                                .when(lang == Lang::En, |d| d.font_family(FONT_MONO))
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(pal.amber)
                                                .child(lang.format_clean_offline_btn(offline_count)),
                                        ),
                                )
                            })
                            .when(q_count > 0, |row| {
                                row.child(
                                    div()
                                        .id("lib-queue-clear")
                                        .flex_shrink_0()
                                        .cursor_pointer()
                                        .px(px(8.0))
                                        .py(px(4.0))
                                        .rounded(px(4.0))
                                        .bg(pal.accent_soft)
                                        .border_1()
                                        .border_color(pal.accent.alpha(0.45))
                                        .when(lang == Lang::En, |d| d.font_family(FONT_MONO))
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(pal.accent)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.clear_up_next(cx);
                                        }))
                                        .child(format!(
                                            "{} {q_count} ×",
                                            lang.pick("NEXT", "待播")
                                        )),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .w(px(236.0))
                            .h(px(30.0))
                            .px(px(6.0))
                            .rounded(px(7.0))
                            .bg(recessed_bay_bg(pal))
                            .shadow(recessed_input_shadows(pal, search_focused))
                            .flex()
                            .items_center()
                            .child(
                                Input::new(&self.search_input)
                                    .appearance(false)
                                    .small()
                                    .prefix(
                                        Icon::new(IconName::Search)
                                            .size(px(13.0))
                                            .text_color(if search_focused {
                                                pal.accent
                                            } else {
                                                pal.muted
                                            }),
                                    )
                                    .cleanable(true),
                            ),
                    ),
            )
            // Glacial frosted-glass track list card
            .child(
                v_flex()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .bg(glacial_card_bg(pal, 0.85))
                    .border_1()
                    .border_color(glacial_card_border(pal))
                    .rounded(px(8.0))
                    .shadow(glacial_card_shadows(pal))
                    .overflow_hidden()
                    .child(card_playlist_shelf)
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .w_full()
                            .bg(pal.panel_alt.alpha(0.82))
                            .border_b_1()
                            .border_color(pal.line)
                            .pl(px(3.0))
                            .pr(px(10.0))
                            .child(header_cell(
                                "hdr-title",
                                lang.pick("TITLE", "标题"),
                                0.33,
                                sort_mode == SortMode::TitleAsc,
                                sort_mode == SortMode::TitleDesc,
                                Box::new(|this| this.sort_mode = this.sort_mode.cycle_title()),
                            ))
                            .child(header_cell(
                                "hdr-artist",
                                lang.pick("ARTIST", "艺术家"),
                                0.21,
                                sort_mode == SortMode::ArtistAsc,
                                sort_mode == SortMode::ArtistDesc,
                                Box::new(|this| this.sort_mode = this.sort_mode.cycle_artist()),
                            ))
                            .child(header_cell(
                                "hdr-album",
                                lang.pick("ALBUM", "专辑"),
                                0.20,
                                sort_mode == SortMode::AlbumAsc,
                                sort_mode == SortMode::AlbumDesc,
                                Box::new(|this| this.sort_mode = this.sort_mode.cycle_album()),
                            ))
                            .child(
                                div()
                                    .w(relative(0.18))
                                    .px(px(10.0))
                                    .py(px(8.0))
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(pal.muted)
                                    .child(lang.pick("SPEC", "规格")),
                            )
                            .child(
                                header_cell(
                                    "hdr-time",
                                    lang.pick("TIME", "时长"),
                                    0.08,
                                    sort_mode == SortMode::DurationAsc,
                                    sort_mode == SortMode::DurationDesc,
                                    Box::new(|this| this.sort_mode = this.sort_mode.cycle_duration()),
                                )
                                .justify_end()
                                .px(px(8.0)),
                            ),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h(px(0.0))
                            .w_full()
                            .flex()
                            .flex_col()
                            .opacity(if self.playlist_anim.is_active() {
                                let t = (self.playlist_anim.elapsed() / 0.16).clamp(0.0, 1.0);
                                let u = 1.0 - t;
                                0.32 + 0.68 * (1.0 - u * u * u * u)
                            } else {
                                1.0
                            })
                            .child(list_body)
                            .child(Scrollbar::vertical(&self.lib_scroll)),
                    ),
            )
            // Compact frosted-glass Mini Transport Strip always reserved at bottom of Library
            // (renders a calm `— NO DISC —` standby deck when idle so the track list never jumps).
            .child({
                let cur = self.current_track();
                let has_track = cur.is_some();
                let has_library = !self.tracks.is_empty();
                let dur = if has_track {
                    self.effective_duration_secs()
                } else {
                    0.0
                };
                let pos = if has_track {
                    self.snap.position_secs.clamp(0.0, dur.max(0.0))
                } else {
                    0.0
                };
                let ratio = if has_track && dur > 0.0 {
                    (pos / dur).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let playing = has_track && self.snap.is_playing;
                let mini_title = cur
                    .map(|t| t.meta.title.clone())
                    .unwrap_or_else(|| lang.no_disc().to_string());
                let mini_sub = match cur {
                    Some(t) if !t.meta.artist.is_empty() => {
                        format!("{}  ·  {}", t.meta.artist, t.spec)
                    }
                    Some(t) => t.spec.clone(),
                    None if has_library => lang
                        .pick("Select a track or press Play", "请选择一首曲目或点击播放")
                        .to_string(),
                    None => lang
                        .pick(
                            "Add files or open a playlist to begin",
                            "添加音频文件或打开播放列表开始聆听",
                        )
                        .to_string(),
                };
                let play_tone = if playing {
                    StudioKeyTone::Amber
                } else if has_track || has_library {
                    StudioKeyTone::Accent
                } else {
                    StudioKeyTone::Neutral
                };
                let play_fg = if playing {
                    pal.amber
                } else if has_track || has_library {
                    pal.accent
                } else {
                    pal.muted
                };
                let d = pal_darkness(pal);
                let sh = cool_shadow_base(d);

                div()
                    .relative()
                    .flex_shrink_0()
                    .w_full()
                    .bg(glacial_card_bg(pal, 0.86))
                    .border_1()
                    .border_color(glacial_card_border(pal))
                    .rounded(px(8.0))
                    .shadow(glacial_card_shadows(pal))
                    // Background full-card left-to-right glacial progress fill (strictly clipped
                    // to inner 7px rounded corners, painted beneath cover/text/controls)
                    .when(has_track, |card| {
                        card.child(
                            div()
                                .absolute()
                                .inset_0()
                                .child(render_mini_transport_fill(ratio, playing, pal)),
                        )
                    })
                    // Foreground layer: cover art, metadata, timecode & 3D transport keys on top
                    .child(
                        h_flex()
                            .relative()
                            .w_full()
                            .h(px(48.0))
                            .px(px(14.0))
                            .justify_between()
                            .items_center()
                            .gap(px(14.0))
                            // Clickable track preview -> jumps back to Analyzer smoothly
                            .child(
                                h_flex()
                                    .id("lib-mini-now-playing")
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .items_center()
                                    .gap(px(10.0))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        win.focus(&this.focus_handle, cx);
                                        this.switch_page(Page::Analyzer, win, cx);
                                    }))
                                    .child(
                                        div()
                                            .size(px(32.0))
                                            .flex_shrink_0()
                                            .rounded(px(5.0))
                                            .bg(pal.panel_alt)
                                            .shadow(vec![
                                                BoxShadow::new(
                                                    px(0.0),
                                                    px(2.0),
                                                    sh.alpha(lerp_f32(0.16, 0.48, d)),
                                                )
                                                .blur_radius(px(5.0))
                                                .spread_radius(px(-1.0)),
                                                BoxShadow::new(
                                                    px(0.0),
                                                    px(1.0),
                                                    sh.alpha(lerp_f32(0.12, 0.36, d)),
                                                )
                                                .blur_radius(px(2.0)),
                                            ])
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
                                                Icon::new(IconName::Disc3)
                                                    .size(px(15.0))
                                                    .text_color(if has_track {
                                                        pal.accent_dim
                                                    } else {
                                                        pal.muted.alpha(0.45)
                                                    })
                                                    .into_any_element()
                                            }),
                                    )
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .gap(px(1.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(if has_track {
                                                        pal.text
                                                    } else {
                                                        pal.muted
                                                    })
                                                    .truncate()
                                                    .child(mini_title),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(pal.muted)
                                                    .truncate()
                                                    .child(mini_sub),
                                            ),
                                    ),
                            )
                            // Compact transport keys + timecode
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(
                                        h_flex()
                                            .gap(px(3.0))
                                            .font_family(FONT_MONO)
                                            .text_xs()
                                            .child(
                                                div()
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(if has_track {
                                                        pal.accent
                                                    } else {
                                                        pal.muted.alpha(0.65)
                                                    })
                                                    .child(fmt_time(pos)),
                                            )
                                            .child(div().text_color(pal.muted).child("/"))
                                            .child(
                                                div()
                                                    .text_color(pal.muted)
                                                    .child(fmt_time(dur)),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                studio_key(
                                                    "mini-locate",
                                                    StudioKeyTone::Neutral,
                                                    pal,
                                                )
                                                .size(px(28.0))
                                                .when(!has_track, |b| b.opacity(0.45))
                                                .when(has_track, |b| {
                                                    b.on_click(cx.listener(|this, _, win, cx| {
                                                        this.locate_current_track(win, cx);
                                                    }))
                                                })
                                                .child(
                                                    Icon::new(IconName::LocateFixed)
                                                        .size(px(12.5))
                                                        .text_color(if has_track {
                                                            pal.accent
                                                        } else {
                                                            pal.muted
                                                        }),
                                                ),
                                            )
                                            .child(
                                                studio_key(
                                                    "mini-prev",
                                                    StudioKeyTone::Neutral,
                                                    pal,
                                                )
                                                .size(px(28.0))
                                                .when(!has_library, |b| b.opacity(0.45))
                                                .when(has_library, |b| {
                                                    b.on_click(cx.listener(|this, _, win, cx| {
                                                        this.step_track(-1, win, cx);
                                                    }))
                                                })
                                                .child(
                                                    Icon::new(IconName::SkipBack)
                                                        .size(px(12.0))
                                                        .text_color(if has_library {
                                                            pal.text
                                                        } else {
                                                            pal.muted
                                                        }),
                                                ),
                                            )
                                            .child(
                                                studio_key("mini-play", play_tone, pal)
                                                    .h(px(28.0))
                                                    .w(px(36.0))
                                                    .when(!has_track && !has_library, |b| {
                                                        b.opacity(0.45)
                                                    })
                                                    .when(has_track || has_library, |b| {
                                                        b.on_click(cx.listener(
                                                            |this, _, win, cx| {
                                                                this.toggle_play(win, cx);
                                                            },
                                                        ))
                                                    })
                                                    .child(
                                                        Icon::new(if playing {
                                                            IconName::Pause
                                                        } else {
                                                            IconName::Play
                                                        })
                                                        .size(px(12.5))
                                                        .text_color(play_fg),
                                                    ),
                                            )
                                            .child(
                                                studio_key(
                                                    "mini-next",
                                                    StudioKeyTone::Neutral,
                                                    pal,
                                                )
                                                .size(px(28.0))
                                                .when(!has_library, |b| b.opacity(0.45))
                                                .when(has_library, |b| {
                                                    b.on_click(cx.listener(|this, _, win, cx| {
                                                        this.step_track(1, win, cx);
                                                    }))
                                                })
                                                .child(
                                                    Icon::new(IconName::SkipForward)
                                                        .size(px(12.0))
                                                        .text_color(if has_library {
                                                            pal.text
                                                        } else {
                                                            pal.muted
                                                        }),
                                                ),
                                            ),
                                    ),
                            ),
                    )
            })
    }

    pub(crate) fn render_track_info_modal(
        &self,
        entry: &TrackEntry,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let lang = self.lang;
        let m = &entry.meta;
        let path_str = m.path.display().to_string();
        let path_open = m.path.clone();
        let size_str = if m.file_size >= 1024 * 1024 * 1024 {
            format!("{:.2} GB", m.file_size as f64 / (1024.0 * 1024.0 * 1024.0))
        } else if m.file_size >= 1024 * 1024 {
            format!("{:.2} MB", m.file_size as f64 / (1024.0 * 1024.0))
        } else if m.file_size >= 1024 {
            format!("{:.1} KB", m.file_size as f64 / 1024.0)
        } else {
            format!("{} B", m.file_size)
        };
        let disc_trk = lang.format_disc_track(m.disc_number, m.track_number);
        let rg_track = lang.format_rg_value(m.rg_gain_db, m.rg_peak);
        let rg_album = lang.format_rg_value(m.rg_album_gain_db, m.rg_album_peak);
        let lufs_key = loudness::cache_key_for(
            &m.path,
            m.cue_start_secs.unwrap_or(0.0),
            m.cue_end_secs,
        );
        let r128_str = match loudness::cache_get_key(&m.path, &lufs_key) {
            Some((lufs, pk_db)) => {
                format!("{lufs:.2} LUFS  ·  {} {pk_db:+.2} dBFS", lang.pick("Peak", "峰值"))
            }
            None => lang.pick("Not scanned", "未扫描").to_string(),
        };

        let info_row = |label: &'static str, val: String, mono: bool| {
            let use_mono = mono && crate::fonts::all_in_bundled_mono(&val);
            h_flex()
                .w_full()
                .items_start()
                .gap(px(12.0))
                .child(
                    div()
                        .w(px(110.0))
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(pal.muted)
                        .child(label),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .when(use_mono, |d| d.font_family(FONT_MONO))
                        .text_xs()
                        .text_color(pal.text)
                        .child(val),
                )
        };

        div()
            .id("track-info-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .bg(Hsla::black().alpha(lerp_f32(0.35, 0.58, pal_darkness(pal))))
            .flex()
            .items_center()
            .justify_center()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                this.track_info_seq = None;
                cx.notify();
            }))
            .child(
                v_flex()
                    .id("track-info-card")
                    .w(px(520.0))
                    .p(px(18.0))
                    .gap(px(8.0))
                    .overflow_hidden()
                    .bg(pal.panel)
                    .rounded(px(10.0))
                    .shadow(glacial_popover_shadows(pal))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .pb(px(6.0))
                            .border_b_1()
                            .border_color(pal.line.alpha(0.7))
                            .child(
                                div()
                                    .when(lang == Lang::En, |d| d.font_family(FONT_MONO))
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(pal.accent)
                                    .child(lang.pick("TRACK INFORMATION", "曲目信息")),
                            )
                            .child(
                                div()
                                    .id("track-info-x")
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(pal.muted)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.track_info_seq = None;
                                        cx.notify();
                                    }))
                                    .child("ESC"),
                            ),
                    )
                    .child(info_row(lang.pick("Title", "标题"), m.title.clone(), false))
                    .child(info_row(
                        lang.pick("Artist", "艺术家"),
                        if m.artist.is_empty() { "—".into() } else { m.artist.clone() },
                        false,
                    ))
                    .child(info_row(
                        lang.pick("Album", "专辑"),
                        if m.album.is_empty() { "—".into() } else { m.album.clone() },
                        false,
                    ))
                    .child(info_row(lang.pick("Disc / Track", "碟片 / 音轨"), disc_trk, true))
                    .child(info_row(lang.pick("Audio Spec", "音频规格"), entry.spec.clone(), true))
                    .child(info_row(
                        lang.pick("Duration / Size", "时长 / 大小"),
                        format!("{}  ·  {}", fmt_time(m.duration_secs), size_str),
                        true,
                    ))
                    .child(info_row(lang.pick("RG Track", "ReplayGain 单曲"), rg_track, true))
                    .child(info_row(lang.pick("RG Album", "ReplayGain 专辑"), rg_album, true))
                    .child(info_row("EBU R128", r128_str, true))
                    .child(info_row(lang.pick("File Path", "文件路径"), path_str, true))
                    .child(
                        h_flex()
                            .w_full()
                            .pt(px(8.0))
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                studio_key("info-reveal", StudioKeyTone::Neutral, pal)
                                    .h(px(29.0))
                                    .px(px(12.0))
                                    .on_click(cx.listener(move |this, _, _, _| {
                                        this.reveal_in_explorer(&path_open);
                                    }))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(pal.text)
                                            .child(lang.pick(
                                                "Reveal in Explorer",
                                                "在资源管理器中显示",
                                            )),
                                    ),
                            )
                            .child(
                                studio_key("info-close", StudioKeyTone::Accent, pal)
                                    .h(px(29.0))
                                    .px(px(14.0))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.track_info_seq = None;
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(pal.accent)
                                            .child(lang.pick("Close", "关闭")),
                                    ),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::rounded_rect_corner_inset_y;

    #[test]
    fn corner_inset_tracks_circular_arcs_symmetrically() {
        let w = 800.0_f32;
        let r = 7.0_f32;
        assert!((rounded_rect_corner_inset_y(0.0, w, r) - r).abs() < 1e-4);
        assert!((rounded_rect_corner_inset_y(w, w, r) - r).abs() < 1e-4);
        assert_eq!(rounded_rect_corner_inset_y(r, w, r), 0.0);
        assert_eq!(rounded_rect_corner_inset_y(w * 0.5, w, r), 0.0);
        assert_eq!(rounded_rect_corner_inset_y(w - r, w, r), 0.0);
        let left_mid = rounded_rect_corner_inset_y(2.0, w, r);
        let right_mid = rounded_rect_corner_inset_y(w - 2.0, w, r);
        assert!((left_mid - right_mid).abs() < 1e-4);
        assert!(left_mid > 0.0 && left_mid < r);
    }
}

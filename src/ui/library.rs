use std::collections::HashSet;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::Input;
use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::component::{Icon, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::LinvernoApp;
use crate::fonts::FONT_MONO;
use crate::library::{SortMode, TrackEntry};
use crate::theme::Palette;

impl LinvernoApp {
    pub(crate) fn render_library_page(
        &self,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let sorted: Rc<Vec<TrackEntry>> = Rc::new(
            self.filtered_sorted_tracks()
                .into_iter()
                .cloned()
                .collect(),
        );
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
                            "Drop audio files, playlists (.m3u8/.cue), or folders anywhere"
                        } else {
                            "No matching tracks"
                        }),
                )
                .into_any_element()
        } else {
            let item_count = sorted.len();
            let entity = cx.entity().clone();
            let current_seq = self.current_seq;
            let selected_seq = self.selected_seq;
            let selected_seqs: Rc<HashSet<usize>> = Rc::new(self.selected_seqs.clone());
            let is_playing = self.snap.is_playing;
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
                    let is_sel = selected_seqs.contains(&seq) || selected_seq == Some(seq);
                    let title = track.meta.title.clone();
                    let artist = track.meta.artist.clone();
                    let album = track.meta.album.clone();
                    let spec = track.spec.clone();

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
                    out.push(
                        h_flex()
                            .id(("track-row", seq))
                            .w_full()
                            .h(px(38.0))
                            .pr(px(10.0))
                            .flex_shrink_0()
                            .items_center()
                            .bg(row_bg)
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
                                        this.play_seq(seq, true, win, cx);
                                        return;
                                    }
                                    if shift {
                                        let visible: Vec<usize> = this
                                            .filtered_sorted_tracks()
                                            .into_iter()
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
                            .child(div().w(px(3.0)).h_full().flex_shrink_0().bg(left_bar_col))
                            .child(
                                h_flex()
                                    .w(relative(0.36))
                                    .pl(px(9.0))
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
                                                .font_family(FONT_MONO)
                                                .text_size(px(9.5))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(pal.amber)
                                                .child(if is_playing {
                                                    "PLAYING"
                                                } else {
                                                    "PAUSED"
                                                }),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .w(relative(0.24))
                                    .px(px(10.0))
                                    .text_size(px(13.0))
                                    .line_height(px(21.0))
                                    .truncate()
                                    .text_color(if is_cur { pal.text } else { pal.muted })
                                    .child(artist),
                            )
                            .child(
                                div()
                                    .w(relative(0.22))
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
                                    .font_family(FONT_MONO)
                                    .text_size(px(11.5))
                                    .line_height(px(18.0))
                                    .truncate()
                                    .text_color(pal.accent_dim)
                                    .child(spec),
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
        let remove_lbl = if sel_count > 1 {
            format!("Remove ({sel_count})")
        } else {
            "Remove".to_string()
        };
        let stats = if sel_count > 1 {
            format!("{} TRACKS  ·  {} SELECTED", self.tracks.len(), sel_count)
        } else if let Some(ref hint) = self.status_hint {
            format!("{} TRACKS  ·  {}", self.tracks.len(), hint)
        } else {
            format!("{} TRACKS", self.tracks.len())
        };

        v_flex()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .p(px(18.0))
            .gap(px(12.0))
            // Library toolbar: Import / Remove / Clear + Search input
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                Button::new("lib-add-files")
                                    .rounded(px(4.0))
                                    .h(px(30.0))
                                    .px(px(11.0))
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
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(pal.text)
                                                    .child("Add Files"),
                                            ),
                                    ),
                            )
                            .child(
                                Button::new("lib-add-folder")
                                    .rounded(px(4.0))
                                    .h(px(30.0))
                                    .px(px(11.0))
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
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(pal.text)
                                                    .child("Add Folder"),
                                            ),
                                    ),
                            )
                            .child(
                                Button::new("lib-remove")
                                    .rounded(px(4.0))
                                    .h(px(30.0))
                                    .px(px(11.0))
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        this.remove_selected_track(win, cx);
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(pal.text)
                                            .child(remove_lbl),
                                    ),
                            )
                            .child(
                                Button::new("lib-clear")
                                    .rounded(px(4.0))
                                    .h(px(30.0))
                                    .px(px(11.0))
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        this.clear_library(win, cx);
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(pal.muted)
                                            .child("Clear"),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(pal.muted)
                                    .pl(px(4.0))
                                    .child(stats),
                            ),
                    )
                    .child(
                        div().w(px(230.0)).child(
                            Input::new(&self.search_input)
                                .small()
                                .prefix(Icon::new(IconName::Search).size(px(13.0)))
                                .cleanable(true),
                        ),
                    ),
            )
            // Track list card
            .child(
                v_flex()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .bg(pal.panel)
                    .border_1()
                    .border_color(pal.line)
                    .rounded(px(6.0))
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .w_full()
                            .bg(pal.panel_alt)
                            .border_b_1()
                            .border_color(pal.line)
                            .pl(px(6.0))
                            .pr(px(10.0))
                            .child(header_cell(
                                "hdr-title",
                                "TITLE",
                                0.36,
                                sort_mode == SortMode::TitleAsc,
                                sort_mode == SortMode::TitleDesc,
                                Box::new(|this| this.sort_mode = this.sort_mode.cycle_title()),
                            ))
                            .child(header_cell(
                                "hdr-artist",
                                "ARTIST",
                                0.24,
                                sort_mode == SortMode::ArtistAsc,
                                sort_mode == SortMode::ArtistDesc,
                                Box::new(|this| this.sort_mode = this.sort_mode.cycle_artist()),
                            ))
                            .child(header_cell(
                                "hdr-album",
                                "ALBUM",
                                0.22,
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
                                    .child("SPEC"),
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
                            .child(list_body)
                            .child(Scrollbar::vertical(&self.lib_scroll)),
                    ),
            )
    }
}

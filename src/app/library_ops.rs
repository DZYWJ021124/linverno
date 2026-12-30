use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::*;

use crate::library::{
    PlaylistExportScope, SortMode, TrackEntry, canonical_key, collect_track_metas,
    load_playlist_tracks, write_playlist_file,
};
use crate::stereo::StereoState;
use crate::tags::{AUDIO_EXTS, PLAYLIST_EXTS, TrackMeta};
use crate::waveform::WaveformData;

use super::{LinvernoApp, Page};

impl LinvernoApp {
    pub(super) fn start_async_availability_check(&self, cx: &mut Context<Self>) {
        if self.tracks.is_empty() {
            return;
        }
        // Deduplicate backing file paths (CUE slices share one file) & key by path instead of seq
        let mut unique_paths: Vec<(String, PathBuf)> = Vec::new();
        let mut seen = HashSet::new();
        for t in &self.tracks {
            let k = canonical_key(&t.meta.path);
            if seen.insert(k.clone()) {
                unique_paths.push((k, t.meta.path.clone()));
            }
        }
        let check_gen = self.library_gen;
        cx.spawn(async move |weak, cx| {
            let missing_keys: HashSet<String> = cx
                .background_executor()
                .spawn(async move {
                    unique_paths
                        .into_iter()
                        .filter_map(|(k, p)| if p.exists() { None } else { Some(k) })
                        .collect()
                })
                .await;
            if missing_keys.is_empty() {
                return;
            }
            let _ = weak.update(cx, |this, cx| {
                if this.library_gen != check_gen {
                    return;
                }
                let mut changed = false;
                for t in &mut this.tracks {
                    if missing_keys.contains(&canonical_key(&t.meta.path)) && !t.offline {
                        t.offline = true;
                        changed = true;
                    }
                }
                if changed {
                    this.mark_library_dirty();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn reveal_in_explorer(&self, path: &std::path::Path) {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let norm = path.to_string_lossy().replace('/', "\\");
            let arg = format!("/select,\"{norm}\"");
            let _ = std::process::Command::new("explorer.exe")
                .raw_arg(arg)
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
        }
    }

    pub(crate) fn mark_library_dirty(&mut self) {
        self.visible_cache_dirty = true;
    }

    /// Prunes hidden tracks out of `selected_seqs`/`selected_seq`/`selection_anchor` whenever the
    /// active search filter changes so `Delete`, `Enter`, `Ctrl+A`, and `Export Selected` only act
    /// on visible tracks.
    pub(crate) fn prune_selection_to_visible(&mut self) {
        self.ensure_visible_cache();
        let vis_set: HashSet<usize> = self.visible_entries_cache.iter().map(|t| t.seq).collect();
        self.selected_seqs.retain(|s| vis_set.contains(s));
        if self.selected_seq.is_some_and(|s| !vis_set.contains(&s)) {
            self.selected_seq = self.selected_seqs.iter().next().copied();
        }
        if self
            .selection_anchor
            .is_some_and(|s| !vis_set.contains(&s))
        {
            self.selection_anchor = self.selected_seq;
        }
    }

    pub(crate) fn ensure_visible_cache(&mut self) {
        if !self.visible_cache_dirty {
            return;
        }
        let rows: Vec<TrackEntry> = self
            .filtered_sorted_tracks()
            .into_iter()
            .cloned()
            .collect();
        self.visible_dur_secs = rows
            .iter()
            .map(|t| t.meta.duration_secs.max(0.0) as f64)
            .sum();
        self.offline_count = self.tracks.iter().filter(|t| t.offline).count();
        self.visible_entries_cache = Rc::new(rows);
        self.visible_cache_dirty = false;
    }

    /// Unloads the audio engine and clears all active-track UI state (including waveform, duration,
    /// cover lightbox & in-flight artwork loads) whenever the playing track is removed or cleared.
    fn clear_current_track_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.engine.unload();
        self.snap.is_loaded = false;
        self.snap.is_playing = false;
        self.snap.position_secs = 0.0;
        self.snap.duration_secs = 0.0;
        self.snap.waveform = Arc::new(WaveformData::empty());
        self.snap.wave_scanning = false;
        self.is_stopped = true;
        self.wave_scrubbing = false;
        self.wave_hover_ratio = None;
        self.preloaded_for_seq = None;
        self.current_seq = None;
        self.spectrum.has_content = false;
        self.spectrum.settled = false;
        self.spec_snapshot_dirty = true;
        self.stereo = StereoState::new(self.stereo.db_floor);
        self.spectrogram.borrow_mut().clear();
        self.cover_gen = self.cover_gen.wrapping_add(1);
        self.cover_lightbox_gen = self.cover_lightbox_gen.wrapping_add(1);
        self.cover_image = None;
        self.cover_png = None;
        self.cover_lightbox = None;
        self.sync_smtc();
        self.persist_settings();
        self.ensure_raf(window, cx);
    }

    fn sort_track_refs(&self, list: &mut Vec<&TrackEntry>) {
        match self.sort_mode {
            SortMode::Import => list.sort_by_key(|t| t.seq),
            SortMode::TitleAsc => list.sort_by(|a, b| a.title_lc.cmp(&b.title_lc)),
            SortMode::TitleDesc => list.sort_by(|a, b| b.title_lc.cmp(&a.title_lc)),
            SortMode::ArtistAsc => list.sort_by(|a, b| a.artist_lc.cmp(&b.artist_lc)),
            SortMode::ArtistDesc => list.sort_by(|a, b| b.artist_lc.cmp(&a.artist_lc)),
            SortMode::AlbumAsc => list.sort_by(|a, b| {
                a.album_lc
                    .cmp(&b.album_lc)
                    .then_with(|| a.meta.disc_number.cmp(&b.meta.disc_number))
                    .then_with(|| a.meta.track_number.cmp(&b.meta.track_number))
                    .then_with(|| a.title_lc.cmp(&b.title_lc))
            }),
            SortMode::AlbumDesc => list.sort_by(|a, b| {
                b.album_lc
                    .cmp(&a.album_lc)
                    .then_with(|| a.meta.disc_number.cmp(&b.meta.disc_number))
                    .then_with(|| a.meta.track_number.cmp(&b.meta.track_number))
                    .then_with(|| a.title_lc.cmp(&b.title_lc))
            }),
            SortMode::DurationAsc => list.sort_by(|a, b| {
                a.meta
                    .duration_secs
                    .total_cmp(&b.meta.duration_secs)
                    .then_with(|| a.title_lc.cmp(&b.title_lc))
            }),
            SortMode::DurationDesc => list.sort_by(|a, b| {
                b.meta
                    .duration_secs
                    .total_cmp(&a.meta.duration_secs)
                    .then_with(|| a.title_lc.cmp(&b.title_lc))
            }),
        }
    }

    pub(crate) fn filtered_sorted_tracks(&self) -> Vec<&TrackEntry> {
        let q = self.search_query.trim().to_lowercase();
        let mut list: Vec<&TrackEntry> = self
            .tracks
            .iter()
            .filter(|t| {
                if q.is_empty() {
                    return true;
                }
                t.title_lc.contains(&q)
                    || t.artist_lc.contains(&q)
                    || t.album_lc.contains(&q)
                    || t.spec_lc.contains(&q)
            })
            .collect();

        self.sort_track_refs(&mut list);
        list
    }

    fn all_sorted_tracks(&self) -> Vec<&TrackEntry> {
        let mut list: Vec<&TrackEntry> = self.tracks.iter().collect();
        self.sort_track_refs(&mut list);
        list
    }

    pub(crate) fn import_paths_async(
        &mut self,
        inputs: Vec<PathBuf>,
        auto_play_first: bool,
        force_play_first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if inputs.is_empty() {
            return;
        }
        if let Some(first_dir) = inputs.iter().find_map(|p| {
            if p.is_dir() {
                Some(p.clone())
            } else {
                p.parent().map(|pp| pp.to_path_buf())
            }
        }) {
            self.last_dir = Some(first_dir);
            self.persist_settings();
        }

        let existing: HashSet<String> = self.tracks.iter().map(|t| t.path_key.clone()).collect();
        let first_input_key = inputs.first().map(|p| crate::library::canonical_key(p));
        let req_lib_gen = self.library_gen;
        self.status_hint = Some(
            self.lang
                .pick("Scanning audio files...", "正在扫描音频文件…")
                .into(),
        );
        cx.notify();

        let win_handle = window.window_handle();
        cx.spawn(async move |weak, cx| {
            let metas = cx
                .background_executor()
                .spawn(async move {
                    let mut seen = existing;
                    collect_track_metas(&inputs, &mut seen)
                })
                .await;

            let _ = cx.update(|app| {
                let _ = win_handle.update(app, |_, window, app| {
                    let _ = weak.update(app, |this, cx| {
                        if this.library_gen != req_lib_gen {
                            return;
                        }
                        let (added, mut skipped) = metas;
                        // Re-deduplicate against live `this.tracks` to prevent duplicates from
                        // concurrent imports finishing back-to-back.
                        let mut live_keys: HashSet<String> =
                            this.tracks.iter().map(|t| t.path_key.clone()).collect();
                        let mut added_count = 0_usize;
                        let mut first_new_seq = None;
                        for meta in added {
                            let key = crate::library::track_key(&meta);
                            if !live_keys.insert(key) {
                                skipped += 1;
                                continue;
                            }
                            let seq = this.next_seq;
                            if first_new_seq.is_none() {
                                first_new_seq = Some(seq);
                            }
                            this.tracks.push(TrackEntry::new(seq, meta));
                            this.next_seq += 1;
                            added_count += 1;
                        }
                        this.mark_library_dirty();
                        this.persist_library();
                        this.status_hint = Some(this.lang.format_added_hint(added_count, skipped));
                        if force_play_first {
                            let target = first_new_seq.or_else(|| {
                                first_input_key.as_ref().and_then(|k| {
                                    this.tracks
                                        .iter()
                                        .find(|t| &t.path_key == k)
                                        .map(|t| t.seq)
                                })
                            });
                            if let Some(seq) = target {
                                this.play_seq(seq, true, window, cx);
                            }
                        } else if auto_play_first && this.current_seq.is_none() {
                            if let Some(seq) = first_new_seq {
                                this.play_seq(seq, true, window, cx);
                            }
                        }
                        cx.notify();
                    });
                });
            });
        })
        .detach();
    }

    pub(crate) fn open_add_files_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let start_dir = self.last_dir.clone();
        let lang = self.lang;
        let win_handle = window.window_handle();
        cx.spawn(async move |weak, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move {
                    let mut all_exts: Vec<&str> = Vec::with_capacity(AUDIO_EXTS.len() + PLAYLIST_EXTS.len());
                    all_exts.extend_from_slice(AUDIO_EXTS);
                    all_exts.extend_from_slice(PLAYLIST_EXTS);
                    let mut dlg = rfd::FileDialog::new()
                        .add_filter(
                            lang.pick("Audio & Playlists", "音频与播放列表"),
                            &all_exts,
                        )
                        .add_filter(
                            lang.pick("Playlists & CUE", "播放列表与 CUE"),
                            PLAYLIST_EXTS,
                        );
                    if let Some(dir) = start_dir {
                        if dir.exists() {
                            dlg = dlg.set_directory(dir);
                        }
                    }
                    dlg.pick_files().unwrap_or_default()
                })
                .await;
            if !picked.is_empty() {
                let _ = cx.update(|app| {
                    let _ = win_handle.update(app, |_, window, app| {
                        let _ = weak.update(app, |this, cx| {
                            this.import_paths_async(picked, true, false, window, cx);
                        });
                    });
                });
            }
        })
        .detach();
    }

    pub(crate) fn open_add_folder_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let start_dir = self.last_dir.clone();
        let win_handle = window.window_handle();
        cx.spawn(async move |weak, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move {
                    let mut dlg = rfd::FileDialog::new();
                    if let Some(dir) = start_dir {
                        if dir.exists() {
                            dlg = dlg.set_directory(dir);
                        }
                    }
                    dlg.pick_folder()
                })
                .await;
            if let Some(folder) = picked {
                let _ = cx.update(|app| {
                    let _ = win_handle.update(app, |_, window, app| {
                        let _ = weak.update(app, |this, cx| {
                            this.import_paths_async(vec![folder], false, false, window, cx);
                        });
                    });
                });
            }
        })
        .detach();
    }

    /// Creates/replaces the current Library strictly from a standard playlist file
    /// (`.m3u8`, `.m3u`, `.pls`, or `.cue`), preserving the playlist's exact track order.
    pub(crate) fn open_load_playlist_as_library_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let start_dir = self.last_dir.clone();
        let lang = self.lang;
        let win_handle = window.window_handle();
        cx.spawn(async move |weak, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move {
                    let mut dlg = rfd::FileDialog::new()
                        .set_title(lang.pick(
                            "New Library from Standard Playlist",
                            "从标准播放列表新建曲库",
                        ))
                        .add_filter(
                            lang.pick(
                                "Standard Playlists (*.m3u8, *.m3u, *.pls, *.cue)",
                                "标准播放列表 (*.m3u8, *.m3u, *.pls, *.cue)",
                            ),
                            PLAYLIST_EXTS,
                        );
                    if let Some(dir) = start_dir {
                        if dir.exists() {
                            dlg = dlg.set_directory(dir);
                        }
                    }
                    dlg.pick_file()
                })
                .await;
            if let Some(path) = picked {
                let _ = cx.update(|app| {
                    let _ = win_handle.update(app, |_, window, app| {
                        let _ = weak.update(app, |this, cx| {
                            this.load_playlist_as_library_async(path, window, cx);
                        });
                    });
                });
            }
        })
        .detach();
    }

    pub(crate) fn load_playlist_as_library_async(
        &mut self,
        playlist_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(parent) = playlist_path.parent() {
            self.last_dir = Some(parent.to_path_buf());
            self.persist_settings();
        }
        self.library_gen = self.library_gen.wrapping_add(1);
        let req_lib_gen = self.library_gen;
        let file_label = playlist_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("playlist")
            .to_string();
        self.status_hint = Some(self.lang.format_loading_file(&file_label));
        cx.notify();

        let win_handle = window.window_handle();
        cx.spawn(async move |weak, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { load_playlist_tracks(&playlist_path) })
                .await;
            let _ = cx.update(|app| {
                let _ = win_handle.update(app, |_, window, app| {
                    let _ = weak.update(app, |this, cx| {
                        if this.library_gen != req_lib_gen {
                            return;
                        }
                        if result.metas.is_empty() {
                            this.status_hint = Some(
                                this.lang
                                    .format_playlist_empty(&file_label, result.missing_count),
                            );
                            cx.notify();
                            return;
                        }

                        // Replace current library cleanly while preserving playlist track order
                        // (keep `next_seq` monotonic so stale seqs never collide across libraries).
                        this.clear_current_track_state(window, cx);
                        this.tracks.clear();
                        this.shuffle_deck.clear();
                        this.shuffle_pos = 0;
                        this.up_next.clear();
                        this.clear_confirm_until = None;
                        this.track_info_seq = None;
                        this.preloaded_for_seq = None;
                        this.engine.clear_preload();

                        for meta in result.metas {
                            let seq = this.next_seq;
                            this.tracks.push(TrackEntry::new(seq, meta));
                            this.next_seq += 1;
                        }

                        this.sort_mode = SortMode::Import;
                        if !this.search_query.is_empty() {
                            this.search_query.clear();
                            this.search_input
                                .update(cx, |s, cx| s.set_value("", window, cx));
                        }
                        this.mark_library_dirty();
                        this.ensure_visible_cache();

                        if let Some(first) = this.tracks.first() {
                            this.select_single(first.seq);
                            this.lib_scroll.scroll_to_item(0, ScrollStrategy::Top);
                        } else {
                            this.selected_seq = None;
                            this.selected_seqs.clear();
                            this.selection_anchor = None;
                        }

                        let loaded = this.tracks.len();
                        this.status_hint = Some(this.lang.format_playlist_loaded(
                            loaded,
                            result.missing_count,
                            &file_label,
                        ));
                        this.persist_library();
                        this.persist_settings();
                        if this.page != Page::Library {
                            this.switch_page(Page::Library, window, cx);
                        }
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    });
                });
            });
        })
        .detach();
    }

    /// Picks one or more standard playlist files and appends their tracks to the existing Library.
    pub(crate) fn open_import_playlist_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let start_dir = self.last_dir.clone();
        let lang = self.lang;
        let win_handle = window.window_handle();
        cx.spawn(async move |weak, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move {
                    let mut dlg = rfd::FileDialog::new()
                        .set_title(lang.pick(
                            "Import Playlist into Library",
                            "导入播放列表到曲库",
                        ))
                        .add_filter(
                            lang.pick(
                                "Standard Playlists (*.m3u8, *.m3u, *.pls, *.cue)",
                                "标准播放列表 (*.m3u8, *.m3u, *.pls, *.cue)",
                            ),
                            PLAYLIST_EXTS,
                        );
                    if let Some(dir) = start_dir {
                        if dir.exists() {
                            dlg = dlg.set_directory(dir);
                        }
                    }
                    dlg.pick_files().unwrap_or_default()
                })
                .await;
            if !picked.is_empty() {
                let _ = cx.update(|app| {
                    let _ = win_handle.update(app, |_, window, app| {
                        let _ = weak.update(app, |this, cx| {
                            this.import_paths_async(picked, true, false, window, cx);
                        });
                    });
                });
            }
        })
        .detach();
    }

    /// Exports tracks from the Library (full library, filtered search view, or selection) to a
    /// standard playlist file (`.m3u8`, `.m3u`, or `.pls`).
    pub(crate) fn open_export_playlist_dialog(
        &mut self,
        scope: PlaylistExportScope,
        explicit_seqs: Option<Vec<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let metas: Vec<TrackMeta> = match scope {
            PlaylistExportScope::FullLibrary => self
                .all_sorted_tracks()
                .into_iter()
                .map(|t| t.meta.clone())
                .collect(),
            PlaylistExportScope::VisibleFiltered => {
                self.ensure_visible_cache();
                self.visible_entries_cache
                    .iter()
                    .map(|t| t.meta.clone())
                    .collect()
            }
            PlaylistExportScope::Selected => {
                self.ensure_visible_cache();
                let target_set: HashSet<usize> = if let Some(seqs) = explicit_seqs {
                    seqs.into_iter().collect()
                } else {
                    let mut s = self.selected_seqs.clone();
                    if let Some(sel) = self.selected_seq {
                        s.insert(sel);
                    }
                    s
                };
                self.visible_entries_cache
                    .iter()
                    .filter(|t| target_set.contains(&t.seq))
                    .map(|t| t.meta.clone())
                    .collect()
            }
        };

        if metas.is_empty() {
            self.status_hint = Some(self.lang.pick("No tracks to export", "没有可导出的曲目").into());
            cx.notify();
            return;
        }

        let start_dir = self.last_dir.clone();
        let lang = self.lang;
        let default_name = match scope {
            PlaylistExportScope::Selected => "L'inverno Selection.m3u8",
            PlaylistExportScope::VisibleFiltered => "L'inverno Filtered.m3u8",
            PlaylistExportScope::FullLibrary => "L'inverno Library.m3u8",
        };
        let win_handle = window.window_handle();

        cx.spawn(async move |weak, cx| {
            let save_res = cx
                .background_executor()
                .spawn(async move {
                    let mut dlg = rfd::FileDialog::new()
                        .set_title(lang.pick("Export Standard Playlist", "导出标准播放列表"))
                        .set_file_name(default_name)
                        .add_filter(
                            lang.pick(
                                "Extended M3U8 Playlist (*.m3u8)",
                                "扩展 M3U8 播放列表 (*.m3u8)",
                            ),
                            &["m3u8"],
                        )
                        .add_filter(
                            lang.pick("M3U Playlist (*.m3u)", "M3U 播放列表 (*.m3u)"),
                            &["m3u"],
                        )
                        .add_filter(
                            lang.pick("PLS Playlist (*.pls)", "PLS 播放列表 (*.pls)"),
                            &["pls"],
                        );
                    if let Some(dir) = start_dir {
                        if dir.exists() {
                            dlg = dlg.set_directory(dir);
                        }
                    }
                    let mut out_path = dlg.save_file()?;
                    let valid_ext = out_path
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|e| matches!(e.to_ascii_lowercase().as_str(), "m3u8" | "m3u" | "pls"))
                        .unwrap_or(false);
                    if !valid_ext {
                        let mut name = out_path.as_os_str().to_os_string();
                        name.push(".m3u8");
                        out_path = PathBuf::from(name);
                    }
                    let refs: Vec<&TrackMeta> = metas.iter().collect();
                    let res = write_playlist_file(&out_path, &refs);
                    Some((out_path, res))
                })
                .await;

            if let Some((out_path, write_res)) = save_res {
                let _ = cx.update(|app| {
                    let _ = win_handle.update(app, |_, _, app| {
                        let _ = weak.update(app, |this, cx| {
                            if let Some(parent) = out_path.parent() {
                                this.last_dir = Some(parent.to_path_buf());
                                this.persist_settings();
                            }
                            let file_label = out_path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("playlist");
                            this.status_hint = Some(match write_res {
                                Ok(stats) => this.lang.format_export_done(
                                    stats.written,
                                    stats.cue_collapsed,
                                    file_label,
                                ),
                                Err(e) => this.lang.format_export_failed(&e),
                            });
                            cx.notify();
                        });
                    });
                });
            }
        })
        .detach();
    }

    pub(crate) fn select_single(&mut self, seq: usize) {
        self.selected_seqs.clear();
        self.selected_seqs.insert(seq);
        self.selected_seq = Some(seq);
        self.selection_anchor = Some(seq);
    }

    pub(crate) fn select_range_to(&mut self, visible: &[usize], target_idx: usize) {
        if visible.is_empty() || target_idx >= visible.len() {
            return;
        }
        let anchor_idx = self
            .selection_anchor
            .and_then(|a| visible.iter().position(|&s| s == a))
            .unwrap_or(target_idx);
        let lo = anchor_idx.min(target_idx);
        let hi = anchor_idx.max(target_idx);
        self.selected_seqs.clear();
        for &s in &visible[lo..=hi] {
            self.selected_seqs.insert(s);
        }
        self.selected_seq = Some(visible[target_idx]);
        if self.selection_anchor.is_none() {
            self.selection_anchor = Some(visible[anchor_idx]);
        }
    }

    pub(super) fn move_library_selection(
        &mut self,
        delta: isize,
        extend: bool,
        jump_edge: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        self.ensure_visible_cache();
        let visible: Vec<usize> = self.visible_entries_cache.iter().map(|t| t.seq).collect();
        if visible.is_empty() {
            return;
        }
        let cur_idx = self
            .selected_seq
            .and_then(|s| visible.iter().position(|&v| v == s));

        let new_idx = match jump_edge {
            Some(false) => 0,
            Some(true) => visible.len() - 1,
            None => match cur_idx {
                Some(i) => (i as isize + delta).clamp(0, visible.len() as isize - 1) as usize,
                None => {
                    if delta >= 0 {
                        0
                    } else {
                        visible.len() - 1
                    }
                }
            },
        };

        if extend {
            if self.selection_anchor.is_none() {
                if let Some(i) = cur_idx {
                    self.selection_anchor = Some(visible[i]);
                } else {
                    self.selection_anchor = Some(visible[new_idx]);
                }
            }
            self.select_range_to(&visible, new_idx);
        } else {
            self.select_single(visible[new_idx]);
        }
        self.lib_scroll
            .scroll_to_item(new_idx, ScrollStrategy::Nearest);
        cx.notify();
    }

    pub(crate) fn remove_selected_track(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut to_remove = self.selected_seqs.clone();
        if let Some(seq) = self.selected_seq {
            to_remove.insert(seq);
        }
        if to_remove.is_empty() {
            return;
        }

        self.ensure_visible_cache();
        let visible_before: Vec<usize> = self.visible_entries_cache.iter().map(|t| t.seq).collect();
        let first_idx = visible_before
            .iter()
            .position(|s| to_remove.contains(s))
            .unwrap_or(0);

        if let Some(cur) = self.current_seq {
            if to_remove.contains(&cur) {
                self.clear_current_track_state(window, cx);
            }
        }

        let before_len = self.tracks.len();
        self.tracks.retain(|t| !to_remove.contains(&t.seq));
        self.mark_library_dirty();
        self.up_next.retain(|s| !to_remove.contains(s));
        if self.track_info_seq.is_some_and(|s| to_remove.contains(&s)) {
            self.track_info_seq = None;
        }
        let removed_count = before_len.saturating_sub(self.tracks.len());

        self.ensure_visible_cache();
        let visible_after: Vec<usize> = self.visible_entries_cache.iter().map(|t| t.seq).collect();
        self.selected_seqs.clear();
        if !visible_after.is_empty() {
            let next_idx = first_idx.min(visible_after.len() - 1);
            let next_seq = visible_after[next_idx];
            self.select_single(next_seq);
            self.lib_scroll
                .scroll_to_item(next_idx, ScrollStrategy::Nearest);
        } else {
            self.selected_seq = None;
            self.selection_anchor = None;
        }

        if removed_count > 0 {
            self.status_hint = Some(self.lang.format_removed_hint(removed_count));
        }
        self.preloaded_for_seq = None;
        self.engine.clear_preload();
        self.persist_library();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(crate) fn remove_offline_tracks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let to_remove: HashSet<usize> = self
            .tracks
            .iter()
            .filter(|t| t.offline)
            .map(|t| t.seq)
            .collect();
        if to_remove.is_empty() {
            return;
        }
        if let Some(cur) = self.current_seq {
            if to_remove.contains(&cur) {
                self.clear_current_track_state(window, cx);
            }
        }
        let count = to_remove.len();
        self.tracks.retain(|t| !to_remove.contains(&t.seq));
        self.up_next.retain(|s| !to_remove.contains(s));
        self.selected_seqs.retain(|s| !to_remove.contains(s));
        if self.selected_seq.is_some_and(|s| to_remove.contains(&s)) {
            self.selected_seq = self.selected_seqs.iter().next().copied();
        }
        if self.selection_anchor.is_some_and(|s| to_remove.contains(&s)) {
            self.selection_anchor = self.selected_seq;
        }
        if self.track_info_seq.is_some_and(|s| to_remove.contains(&s)) {
            self.track_info_seq = None;
        }
        self.mark_library_dirty();
        self.preloaded_for_seq = None;
        self.engine.clear_preload();
        self.status_hint = Some(self.lang.format_offline_cleaned_hint(count));
        self.persist_library();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(crate) fn is_clear_confirm_active(&self) -> bool {
        self.clear_confirm_until
            .is_some_and(|deadline| Instant::now() < deadline)
    }

    pub(crate) fn request_clear_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tracks.is_empty() {
            return;
        }
        if self.is_clear_confirm_active() {
            self.clear_confirm_until = None;
            self.clear_library(window, cx);
            return;
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        self.clear_confirm_until = Some(deadline);
        cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(3100))
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.clear_confirm_until == Some(deadline) {
                    this.clear_confirm_until = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn clear_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.library_gen = self.library_gen.wrapping_add(1);
        self.clear_current_track_state(window, cx);
        self.tracks.clear();
        self.shuffle_deck.clear();
        self.shuffle_pos = 0;
        self.mark_library_dirty();
        self.up_next.clear();
        self.clear_confirm_until = None;
        self.track_info_seq = None;
        self.selected_seq = None;
        self.selected_seqs.clear();
        self.selection_anchor = None;
        self.status_hint = None;
        self.persist_library();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }
}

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

use super::{LinvernoApp, LocalPlaylist, Page};

fn sanitize_playlist_filename(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control()
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "L'inverno Playlist".to_string()
    } else {
        trimmed.to_string()
    }
}

impl LinvernoApp {
    pub(super) fn start_async_availability_check(&self, cx: &mut Context<Self>) {
        use std::collections::HashMap;
        // Deduplicate backing file paths across ALL saved playlists (CUE slices share one file).
        // Record `(stored_mtime, stored_size, is_cue_slice)` so externally re-tagged non-CUE files
        // refresh their metadata incrementally without re-scanning untouched files.
        let mut unique_paths: Vec<(String, PathBuf, u64, u64, bool)> = Vec::new();
        let mut seen = HashSet::new();
        for t in self
            .tracks
            .iter()
            .chain(self.playlists.iter().flat_map(|pl| pl.tracks.iter()))
        {
            let k = canonical_key(&t.meta.path);
            if seen.insert(k.clone()) {
                unique_paths.push((
                    k,
                    t.meta.path.clone(),
                    t.meta.mtime_secs,
                    t.meta.file_size,
                    t.meta.cue_start_secs.is_some(),
                ));
            }
        }
        if unique_paths.is_empty() {
            return;
        }
        let check_gen = self.library_gen;
        cx.spawn(async move |weak, cx| {
            let (missing_keys, refreshed_metas): (HashSet<String>, HashMap<String, TrackMeta>) = cx
                .background_executor()
                .spawn(async move {
                    let mut missing = HashSet::new();
                    let mut refreshed = HashMap::new();
                    for (k, p, stored_mtime, stored_size, is_cue) in unique_paths {
                        match crate::storage::file_sig(&p) {
                            None => {
                                missing.insert(k);
                            }
                            Some((cur_mtime, cur_size)) => {
                                if !is_cue
                                    && stored_mtime > 0
                                    && stored_size > 0
                                    && (cur_mtime != stored_mtime || cur_size != stored_size)
                                {
                                    refreshed.insert(k, crate::tags::read_track_meta(&p));
                                }
                            }
                        }
                    }
                    (missing, refreshed)
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.library_gen != check_gen {
                    return;
                }
                let mut active_changed = false;
                let mut any_meta_refreshed = false;
                let apply_to = |entries: &mut [TrackEntry],
                                is_active_list: bool,
                                active_changed: &mut bool,
                                any_meta_refreshed: &mut bool| {
                    for t in entries {
                        let k = canonical_key(&t.meta.path);
                        let is_missing = missing_keys.contains(&k);
                        if t.offline != is_missing {
                            t.offline = is_missing;
                            if is_active_list {
                                *active_changed = true;
                            }
                        }
                        if !is_missing && t.meta.cue_start_secs.is_none() {
                            if let Some(fresh) = refreshed_metas.get(&k) {
                                let seq = t.seq;
                                *t = TrackEntry::new(seq, fresh.clone());
                                *any_meta_refreshed = true;
                                if is_active_list {
                                    *active_changed = true;
                                }
                            }
                        }
                    }
                };

                apply_to(
                    &mut this.tracks,
                    true,
                    &mut active_changed,
                    &mut any_meta_refreshed,
                );
                for pl in &mut this.playlists {
                    apply_to(
                        &mut pl.tracks,
                        false,
                        &mut active_changed,
                        &mut any_meta_refreshed,
                    );
                }
                if any_meta_refreshed {
                    this.persist_library();
                }
                if active_changed {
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
        self.playing_playlist_id = None;
        self.playback_filter_query = None;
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

    pub(super) fn sort_track_refs_with_mode(sort_mode: SortMode, list: &mut Vec<&TrackEntry>) {
        match sort_mode {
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

    fn sort_track_refs(&self, list: &mut Vec<&TrackEntry>) {
        Self::sort_track_refs_with_mode(self.sort_mode, list);
    }

    fn alloc_playlist_id(&mut self) -> String {
        loop {
            let candidate = format!("pl_{}", self.next_playlist_uid);
            self.next_playlist_uid = self.next_playlist_uid.wrapping_add(1);
            if !self.playlists.iter().any(|p| p.id == candidate) {
                return candidate;
            }
        }
    }

    /// Switches the active Library view to playlist `target_idx` without interrupting playback.
    pub(crate) fn switch_playlist(
        &mut self,
        target_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.renaming_playlist_id.is_some() {
            self.commit_rename_playlist(window, cx);
        }
        if target_idx == self.active_playlist_idx || target_idx >= self.playlists.len() {
            return;
        }
        let prev_idx = self.active_playlist_idx;
        self.playlists[prev_idx].sort_mode = self.sort_mode;
        std::mem::swap(&mut self.tracks, &mut self.playlists[prev_idx].tracks);

        self.active_playlist_idx = target_idx;
        std::mem::swap(&mut self.tracks, &mut self.playlists[target_idx].tracks);
        self.sort_mode = self.playlists[target_idx].sort_mode;

        if !self.search_query.is_empty() {
            self.search_query.clear();
            self.search_input
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.selected_seq = None;
        self.selected_seqs.clear();
        self.selection_anchor = None;
        self.clear_confirm_until = None;
        self.track_info_seq = None;
        self.status_hint = None;
        self.mark_library_dirty();
        self.ensure_visible_cache();
        self.lib_scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.playlist_anim
            .set_max_pos(self.playlists.len().saturating_sub(1) as f32);
        self.playlist_anim.animate_to(target_idx as f32);
        self.ensure_raf(window, cx);
        self.persist_library();
        self.persist_settings();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(crate) fn create_new_playlist(
        &mut self,
        name: Option<String>,
        start_rename: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.alloc_playlist_id();
        let label = name.unwrap_or_else(|| {
            let n = self.playlists.len() + 1;
            match self.lang {
                crate::i18n::Lang::En => format!("Playlist {n}"),
                crate::i18n::Lang::Zh => format!("歌单 {n}"),
            }
        });
        self.playlists.push(LocalPlaylist {
            id: id.clone(),
            name: label,
            tracks: Vec::new(),
            sort_mode: SortMode::Import,
        });
        let new_idx = self.playlists.len() - 1;
        self.switch_playlist(new_idx, window, cx);
        if start_rename {
            self.start_rename_playlist(id, window, cx);
        }
    }

    pub(crate) fn duplicate_playlist(
        &mut self,
        idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if idx >= self.playlists.len() {
            return;
        }
        let base_name = self.playlists[idx].display_name(self.lang);
        let sort_mode = if idx == self.active_playlist_idx {
            self.sort_mode
        } else {
            self.playlists[idx].sort_mode
        };
        let metas: Vec<TrackMeta> = if idx == self.active_playlist_idx {
            self.tracks.iter().map(|t| t.meta.clone()).collect()
        } else {
            self.playlists[idx]
                .tracks
                .iter()
                .map(|t| t.meta.clone())
                .collect()
        };
        let mut cloned_entries = Vec::with_capacity(metas.len());
        for meta in metas {
            let seq = self.next_seq;
            self.next_seq += 1;
            cloned_entries.push(TrackEntry::new(seq, meta));
        }
        let id = self.alloc_playlist_id();
        let copy_name = match self.lang {
            crate::i18n::Lang::En => format!("{base_name} (Copy)"),
            crate::i18n::Lang::Zh => format!("{base_name}（副本）"),
        };
        self.playlists.push(LocalPlaylist {
            id,
            name: copy_name,
            tracks: cloned_entries,
            sort_mode,
        });
        let new_idx = self.playlists.len() - 1;
        self.switch_playlist(new_idx, window, cx);
    }

    pub(crate) fn start_rename_playlist(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pl) = self.playlists.iter().find(|p| p.id == id) else {
            return;
        };
        let cur_name = pl.display_name(self.lang);
        self.renaming_playlist_id = Some(id);
        self.playlist_rename_input.update(cx, |s, cx| {
            s.set_value(cur_name, window, cx);
        });
        let fh = self.playlist_rename_input.focus_handle(cx);
        window.focus(&fh, cx);
        cx.notify();
    }

    pub(crate) fn commit_rename_playlist(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.renaming_playlist_id.take() else {
            return;
        };
        let raw = self.playlist_rename_input.read(cx).value().trim().to_string();
        if !raw.is_empty() {
            if let Some(pl) = self.playlists.iter_mut().find(|p| p.id == id) {
                pl.name = raw;
            }
            self.persist_library();
        }
        self.playlist_anim
            .set_max_pos(self.playlists.len().saturating_sub(1) as f32);
        self.playlist_anim.snap_to(self.active_playlist_idx as f32);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(crate) fn cancel_rename_playlist(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming_playlist_id.take().is_some() {
            self.playlist_anim
                .set_max_pos(self.playlists.len().saturating_sub(1) as f32);
            self.playlist_anim.snap_to(self.active_playlist_idx as f32);
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    pub(crate) fn delete_playlist(
        &mut self,
        idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.playlists.len() <= 1 || idx >= self.playlists.len() {
            return;
        }
        let target_id = self.playlists[idx].id.clone();
        if self.renaming_playlist_id.as_deref() == Some(target_id.as_str()) {
            self.renaming_playlist_id = None;
        }
        let removed_seqs: HashSet<usize> = if idx == self.active_playlist_idx {
            self.tracks.iter().map(|t| t.seq).collect()
        } else {
            self.playlists[idx].tracks.iter().map(|t| t.seq).collect()
        };
        if self.current_seq.is_some_and(|s| removed_seqs.contains(&s)) {
            self.clear_current_track_state(window, cx);
        }
        self.up_next.retain(|s| !removed_seqs.contains(s));
        if self.track_info_seq.is_some_and(|s| removed_seqs.contains(&s)) {
            self.track_info_seq = None;
        }

        if idx == self.active_playlist_idx {
            self.tracks.clear();
            self.playlists.remove(idx);
            let next_idx = idx.min(self.playlists.len() - 1);
            self.active_playlist_idx = next_idx;
            std::mem::swap(&mut self.tracks, &mut self.playlists[next_idx].tracks);
            self.sort_mode = self.playlists[next_idx].sort_mode;
            if !self.search_query.is_empty() {
                self.search_query.clear();
                self.search_input
                    .update(cx, |s, cx| s.set_value("", window, cx));
            }
            self.selected_seq = None;
            self.selected_seqs.clear();
            self.selection_anchor = None;
            self.clear_confirm_until = None;
            self.status_hint = None;
            self.mark_library_dirty();
            self.ensure_visible_cache();
            self.lib_scroll.scroll_to_item(0, ScrollStrategy::Top);
        } else {
            self.playlists.remove(idx);
            if idx < self.active_playlist_idx {
                self.active_playlist_idx -= 1;
            }
        }
        self.preloaded_for_seq = None;
        self.engine.clear_preload();
        self.playlist_anim
            .set_max_pos(self.playlists.len().saturating_sub(1) as f32);
        self.playlist_anim.snap_to(self.active_playlist_idx as f32);
        self.persist_library();
        self.persist_settings();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Picks a standard playlist file (`.m3u8`, `.m3u`, `.pls`, `.cue`) and opens it as a new
    /// named local playlist tab without replacing any existing playlist.
    pub(crate) fn open_new_playlist_from_file_dialog(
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
                            "New Playlist Tab from File",
                            "从播放列表文件新建歌单",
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
                            this.load_playlist_as_new_tab_async(path, window, cx);
                        });
                    });
                });
            }
        })
        .detach();
    }

    pub(crate) fn load_playlist_as_new_tab_async(
        &mut self,
        playlist_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(parent) = playlist_path.parent() {
            self.last_dir = Some(parent.to_path_buf());
            self.persist_settings();
        }
        let file_label = playlist_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("playlist")
            .to_string();
        let tab_name = playlist_path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Playlist")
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
                        if result.metas.is_empty() {
                            this.status_hint = Some(
                                this.lang
                                    .format_playlist_empty(&file_label, result.missing_count),
                            );
                            cx.notify();
                            return;
                        }
                        let mut entries = Vec::with_capacity(result.metas.len());
                        for meta in result.metas {
                            let seq = this.next_seq;
                            this.next_seq += 1;
                            entries.push(TrackEntry::new(seq, meta));
                        }
                        let loaded = entries.len();
                        let id = this.alloc_playlist_id();
                        this.playlists.push(LocalPlaylist {
                            id,
                            name: tab_name.clone(),
                            tracks: entries,
                            sort_mode: SortMode::Import,
                        });
                        let new_idx = this.playlists.len() - 1;
                        this.switch_playlist(new_idx, window, cx);
                        if let Some(first) = this.tracks.first() {
                            this.select_single(first.seq);
                        }
                        this.status_hint = Some(this.lang.format_playlist_created(
                            &tab_name,
                            loaded,
                            result.missing_count,
                        ));
                        if this.page != Page::Library {
                            this.switch_page(Page::Library, window, cx);
                        }
                        cx.notify();
                    });
                });
            });
        })
        .detach();
    }

    pub(crate) fn open_export_specific_playlist_dialog(
        &mut self,
        idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if idx >= self.playlists.len() {
            return;
        }
        if idx == self.active_playlist_idx {
            self.open_export_playlist_dialog(PlaylistExportScope::FullLibrary, None, window, cx);
            return;
        }
        let pl = &self.playlists[idx];
        let mut refs: Vec<&TrackEntry> = pl.tracks.iter().collect();
        Self::sort_track_refs_with_mode(pl.sort_mode, &mut refs);
        let metas: Vec<TrackMeta> = refs.into_iter().map(|t| t.meta.clone()).collect();
        if metas.is_empty() {
            self.status_hint = Some(self.lang.pick("No tracks to export", "没有可导出的曲目").into());
            cx.notify();
            return;
        }
        let default_name = format!("{}.m3u8", sanitize_playlist_filename(&pl.display_name(self.lang)));
        self.spawn_export_metas_dialog(metas, default_name, window, cx);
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
        let target_pl_id = self.active_playlist_id().to_string();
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
                        let Some(target_idx) =
                            this.playlists.iter().position(|p| p.id == target_pl_id)
                        else {
                            return;
                        };
                        let is_active = target_idx == this.active_playlist_idx;
                        let (added, mut skipped) = metas;
                        // Re-deduplicate against live tracks in the target playlist to prevent
                        // duplicates from concurrent imports finishing back-to-back.
                        let mut live_keys: HashSet<String> = if is_active {
                            this.tracks.iter().map(|t| t.path_key.clone()).collect()
                        } else {
                            this.playlists[target_idx]
                                .tracks
                                .iter()
                                .map(|t| t.path_key.clone())
                                .collect()
                        };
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
                            if is_active {
                                this.tracks.push(TrackEntry::new(seq, meta));
                            } else {
                                this.playlists[target_idx]
                                    .tracks
                                    .push(TrackEntry::new(seq, meta));
                            }
                            this.next_seq += 1;
                            added_count += 1;
                        }
                        if is_active {
                            this.mark_library_dirty();
                            this.status_hint =
                                Some(this.lang.format_added_hint(added_count, skipped));
                        }
                        this.persist_library();
                        if force_play_first {
                            let target = first_new_seq.or_else(|| {
                                first_input_key.as_ref().and_then(|k| {
                                    let list = if is_active {
                                        this.tracks.as_slice()
                                    } else {
                                        this.playlists[target_idx].tracks.as_slice()
                                    };
                                    list.iter().find(|t| &t.path_key == k).map(|t| t.seq)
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

                        // Replace current playlist cleanly while preserving playlist track order
                        // (keep `next_seq` monotonic so stale seqs never collide across libraries).
                        let replaced_seqs: HashSet<usize> =
                            this.tracks.iter().map(|t| t.seq).collect();
                        if this.current_seq.is_some_and(|s| replaced_seqs.contains(&s)) {
                            this.clear_current_track_state(window, cx);
                        }
                        this.tracks.clear();
                        this.shuffle_deck.clear();
                        this.shuffle_pos = 0;
                        this.up_next.retain(|s| !replaced_seqs.contains(s));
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

        let base_pl = sanitize_playlist_filename(&self.active_playlist_display_name());
        let default_name = match scope {
            PlaylistExportScope::Selected => format!("{base_pl} Selection.m3u8"),
            PlaylistExportScope::VisibleFiltered => format!("{base_pl} Filtered.m3u8"),
            PlaylistExportScope::FullLibrary => format!("{base_pl}.m3u8"),
        };
        self.spawn_export_metas_dialog(metas, default_name, window, cx);
    }

    fn spawn_export_metas_dialog(
        &mut self,
        metas: Vec<TrackMeta>,
        default_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let start_dir = self.last_dir.clone();
        let lang = self.lang;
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
        let cleared_seqs: HashSet<usize> = self.tracks.iter().map(|t| t.seq).collect();
        if self.current_seq.is_some_and(|s| cleared_seqs.contains(&s)) {
            self.clear_current_track_state(window, cx);
        }
        self.tracks.clear();
        self.shuffle_deck.clear();
        self.shuffle_pos = 0;
        self.mark_library_dirty();
        self.up_next.retain(|s| !cleared_seqs.contains(s));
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

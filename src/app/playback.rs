use std::collections::HashSet;
use std::path::PathBuf;

use gpui_kit::*;

use crate::library::TrackEntry;
use crate::stereo::StereoState;
use crate::tags::{TrackMeta, read_cover_art, read_cover_art_hires};
use crate::ui::format_volume_db;

use super::{CoverLightbox, LinvernoApp, Page, PlayOrder};

impl LinvernoApp {
    pub(crate) fn effective_rg_for(&self, meta: &TrackMeta) -> (Option<f32>, Option<f32>) {
        if self.norm_album_mode && meta.rg_album_gain_db.is_some() {
            (meta.rg_album_gain_db, meta.rg_album_peak.or(meta.rg_peak))
        } else {
            (meta.rg_gain_db, meta.rg_peak)
        }
    }

    pub(crate) fn current_track_rg(&self) -> (Option<f32>, Option<f32>) {
        self.current_track()
            .map(|tr| self.effective_rg_for(&tr.meta))
            .unwrap_or((None, None))
    }

    pub(crate) fn set_volume_with_slider(
        &mut self,
        next: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let clamped = next.clamp(0.0, 100.0);
        if clamped > 0.5 {
            self.muted_prev_vol = None;
        }
        self.volume_pct = clamped;
        self.vol_slider
            .update(cx, |s, cx| s.set_value(clamped, window, cx));
        self.engine.set_volume_pct(clamped);
        self.persist_settings_debounced(cx);
        cx.notify();
    }

    pub(crate) fn toggle_mute(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.snap.is_bit_perfect {
            return;
        }
        if self.volume_pct > 0.5 {
            self.muted_prev_vol = Some(self.volume_pct);
            self.volume_pct = 0.0;
        } else {
            let restore = self.muted_prev_vol.take().unwrap_or(80.0).clamp(5.0, 100.0);
            self.volume_pct = restore;
        }
        let v = self.volume_pct;
        self.vol_slider
            .update(cx, |s, cx| s.set_value(v, window, cx));
        self.engine.set_volume_pct(v);
        self.persist_settings();
        cx.notify();
    }

    pub(crate) fn volume_db_text(&self) -> String {
        format_volume_db(self.volume_pct)
    }

    pub(crate) fn adjust_volume_by_scroll(
        &mut self,
        ev: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.snap.is_bit_perfect {
            return;
        }
        let dy: f32 = ev.delta.pixel_delta(px(20.0)).y.into();
        if dy.abs() < 0.1 {
            return;
        }
        let step = if dy > 0.0 { 2.0_f32 } else { -2.0_f32 };
        let next = (self.volume_pct + step).clamp(0.0, 100.0);
        if (next - self.volume_pct).abs() > 0.01 {
            self.set_volume_with_slider(next, window, cx);
        }
    }

    pub(crate) fn effective_duration_secs(&self) -> f32 {
        if self.snap.duration_secs > 0.0 {
            self.snap.duration_secs
        } else {
            self.current_track()
                .map(|t| t.meta.duration_secs)
                .unwrap_or(0.0)
        }
    }

    /// Seeks the active track and immediately synchronizes SMTC timeline & Taskbar progress.
    pub(crate) fn seek_to(&mut self, secs: f64, cx: &mut Context<Self>) {
        let dur = self.effective_duration_secs().max(0.0) as f64;
        let target = if secs.is_finite() {
            secs.clamp(0.0, dur)
        } else {
            0.0
        };
        self.engine.seek(target);
        self.engine.clear_preload();
        self.snap.position_secs = target as f32;
        self.is_stopped = false;
        self.preloaded_for_seq = None;
        self.spectrogram.borrow_mut().clear();
        self.sync_smtc_timeline(true);
        self.sync_taskbar_progress(true);
        cx.notify();
    }

    #[inline]
    pub(crate) fn wave_x_to_ratio(&self, mouse_x: Pixels) -> Option<f32> {
        let b = self.wave_bounds.get()?;
        let w: f32 = b.size.width.into();
        if w <= 4.0 {
            return None;
        }
        let ox: f32 = b.origin.x.into();
        let mx: f32 = mouse_x.into();
        Some(((mx - ox) / w).clamp(0.0, 1.0))
    }

    pub(crate) fn commit_waveform_scrub(&mut self, mouse_x: Pixels, cx: &mut Context<Self>) {
        if !self.wave_scrubbing {
            return;
        }
        self.wave_scrubbing = false;
        let ratio = self
            .wave_x_to_ratio(mouse_x)
            .or(self.wave_hover_ratio)
            .unwrap_or(0.0);
        self.wave_hover_ratio = None;
        let target = (self.effective_duration_secs().max(0.0) * ratio) as f64;
        self.seek_to(target, cx);
    }

    pub(crate) fn cancel_waveform_scrub(&mut self, cx: &mut Context<Self>) {
        if self.wave_scrubbing || self.wave_hover_ratio.is_some() {
            self.wave_scrubbing = false;
            self.wave_hover_ratio = None;
            cx.notify();
        }
    }

    pub(crate) fn update_waveform_scrub_hover(&mut self, mouse_x: Pixels, cx: &mut Context<Self>) {
        if !self.wave_scrubbing {
            return;
        }
        if let Some(r) = self.wave_x_to_ratio(mouse_x) {
            self.wave_hover_ratio = Some(r);
            cx.notify();
        }
    }

    pub(crate) fn queue_play_next_many(&mut self, seqs: &[usize], cx: &mut Context<Self>) {
        let all_seqs: HashSet<usize> = self.tracks.iter().map(|t| t.seq).collect();
        let valid: Vec<usize> = seqs
            .iter()
            .copied()
            .filter(|seq| all_seqs.contains(seq))
            .collect();
        if valid.is_empty() {
            return;
        }
        let valid_set: HashSet<usize> = valid.iter().copied().collect();
        self.up_next.retain(|s| !valid_set.contains(s));
        for &seq in valid.iter().rev() {
            self.up_next.push_front(seq);
        }
        self.preloaded_for_seq = None;
        self.engine.clear_preload();
        if valid.len() == 1 {
            if let Some(t) = self.tracks.iter().find(|t| t.seq == valid[0]) {
                self.status_hint = Some(self.lang.format_play_next_one(&t.meta.title));
            }
        } else {
            self.status_hint = Some(self.lang.format_play_next_many(valid.len()));
        }
        cx.notify();
    }

    pub(crate) fn queue_add_back_many(&mut self, seqs: &[usize], cx: &mut Context<Self>) {
        let all_seqs: HashSet<usize> = self.tracks.iter().map(|t| t.seq).collect();
        let valid: Vec<usize> = seqs
            .iter()
            .copied()
            .filter(|seq| all_seqs.contains(seq))
            .collect();
        if valid.is_empty() {
            return;
        }
        let was_empty = self.up_next.is_empty();
        for seq in valid {
            self.up_next.push_back(seq);
        }
        if was_empty {
            self.preloaded_for_seq = None;
            self.engine.clear_preload();
        }
        self.status_hint = Some(self.lang.format_up_next_queued(self.up_next.len()));
        cx.notify();
    }

    pub(crate) fn move_up_next(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        let len = self.up_next.len();
        if from >= len || to >= len || from == to {
            return;
        }
        if let Some(item) = self.up_next.remove(from) {
            self.up_next.insert(to, item);
            if from == 0 || to == 0 {
                self.preloaded_for_seq = None;
                self.engine.clear_preload();
            }
            cx.notify();
        }
    }

    pub(crate) fn locate_current_track(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cur_seq) = self.current_seq else {
            return;
        };
        if let Some(pl_idx) = self.playlist_idx_of_seq(cur_seq) {
            if pl_idx != self.active_playlist_idx {
                self.switch_playlist(pl_idx, window, cx);
            }
        }
        if self.page != Page::Library {
            self.switch_page(Page::Library, window, cx);
        }
        self.ensure_visible_cache();
        let mut pos = self
            .visible_entries_cache
            .iter()
            .position(|t| t.seq == cur_seq);
        if pos.is_none() && !self.search_query.is_empty() {
            // Current track is hidden by active search query: clear search to reveal it cleanly
            self.search_query.clear();
            self.search_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.mark_library_dirty();
            self.ensure_visible_cache();
            pos = self
                .visible_entries_cache
                .iter()
                .position(|t| t.seq == cur_seq);
        }
        self.select_single(cur_seq);
        if let Some(idx) = pos {
            self.lib_scroll.scroll_to_item(idx, ScrollStrategy::Center);
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(crate) fn open_track_info_for_active(&mut self, cx: &mut Context<Self>) {
        let target = match self.page {
            Page::Analyzer => self.current_seq.or(self.selected_seq),
            Page::Library => self.selected_seq.or(self.current_seq),
        };
        let Some(seq) = target else {
            return;
        };
        if self.track_info_seq == Some(seq) {
            self.track_info_seq = None;
        } else {
            self.track_info_seq = Some(seq);
        }
        cx.notify();
    }

    pub(crate) fn clear_up_next(&mut self, cx: &mut Context<Self>) {
        self.up_next.clear();
        self.preloaded_for_seq = None;
        self.engine.clear_preload();
        self.status_hint = Some(
            self.lang
                .pick("Up Next queue cleared", "已清空待播队列")
                .into(),
        );
        cx.notify();
    }

    pub(crate) fn remove_up_next_at(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx < self.up_next.len() {
            self.up_next.remove(idx);
            if idx == 0 {
                self.preloaded_for_seq = None;
                self.engine.clear_preload();
            }
            cx.notify();
        }
    }

    pub(crate) fn play_from_up_next(
        &mut self,
        idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(seq) = self.up_next.remove(idx) {
            self.play_seq(seq, true, window, cx);
        }
    }

    pub(crate) fn open_cover_lightbox(&mut self, cx: &mut Context<Self>) {
        let Some(cur) = self.current_track().cloned() else {
            return;
        };
        if self.cover_image.is_none() {
            return;
        }
        self.cover_lightbox_gen = self.cover_lightbox_gen.wrapping_add(1);
        let my_gen = self.cover_lightbox_gen;
        let mut sub_parts = Vec::new();
        if !cur.meta.artist.is_empty() {
            sub_parts.push(cur.meta.artist.clone());
        }
        if !cur.meta.album.is_empty() {
            sub_parts.push(cur.meta.album.clone());
        }
        self.cover_lightbox = Some(CoverLightbox {
            image: self.cover_image.clone(),
            orig_dims: None,
            title: cur.meta.title.clone(),
            subtitle: sub_parts.join("  ·  "),
        });
        let path = cur.meta.path.clone();
        cx.spawn(async move |weak, cx| {
            let hi = cx
                .background_executor()
                .spawn(async move { read_cover_art_hires(&path) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.cover_lightbox_gen == my_gen {
                    if let (Some(lb), Some((img, w, h))) = (this.cover_lightbox.as_mut(), hi) {
                        lb.image = Some(img);
                        lb.orig_dims = Some((w, h));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn close_cover_lightbox(&mut self, cx: &mut Context<Self>) {
        if self.cover_lightbox.is_some() {
            self.cover_lightbox_gen = self.cover_lightbox_gen.wrapping_add(1);
            self.cover_lightbox = None;
            cx.notify();
        }
    }

    pub(crate) fn current_track(&self) -> Option<&TrackEntry> {
        let seq = self.current_seq?;
        self.track_by_seq(seq)
    }

    /// Returns the ordered playback pool for the playlist currently owning `current_seq`
    /// (or the active playlist when idle). Strictly decoupled from live `self.search_query` so
    /// typing in `Ctrl+F` to look up another track never crops ShuffleDeck or hijacks gapless
    /// preloading — only a filter explicitly locked via `play_seq_from_view` narrows the pool.
    fn playback_pool(&self) -> Vec<TrackEntry> {
        let pl_idx = self
            .current_seq
            .and_then(|s| self.playlist_idx_of_seq(s))
            .unwrap_or(self.active_playlist_idx);
        let (tracks_slice, sort_mode): (&[TrackEntry], crate::library::SortMode) =
            if pl_idx == self.active_playlist_idx {
                (&self.tracks, self.sort_mode)
            } else if let Some(pl) = self.playlists.get(pl_idx) {
                (&pl.tracks, pl.sort_mode)
            } else {
                (&self.tracks, self.sort_mode)
            };

        let filter_q = self.playback_filter_query.as_deref().unwrap_or("");
        let mut refs: Vec<&TrackEntry> = tracks_slice
            .iter()
            .filter(|t| {
                if filter_q.is_empty() {
                    return true;
                }
                t.title_lc.contains(filter_q)
                    || t.artist_lc.contains(filter_q)
                    || t.album_lc.contains(filter_q)
                    || t.spec_lc.contains(filter_q)
            })
            .collect();
        // If the locked search filter no longer matches anything (or excludes the active track),
        // fall back seamlessly to the full playlist so playback never stalls.
        if refs.is_empty()
            || self
                .current_seq
                .is_some_and(|cur| !refs.iter().any(|t| t.seq == cur))
        {
            refs = tracks_slice.iter().collect();
        }
        Self::sort_track_refs_with_mode(sort_mode, &mut refs);
        refs.into_iter().cloned().collect()
    }

    /// Shared sequential / AlbumOrder / RepeatAll track stepping used by both live track
    /// stepping (`pick_next_seq`) and gapless lookahead preloading (`peek_next_seq_for_gapless`).
    /// Borrows `visible` directly (zero `album` String clones) and skips offline tracks when `auto`.
    fn step_linear_order(
        &self,
        visible: &[TrackEntry],
        cur_seq: Option<usize>,
        delta: isize,
        auto: bool,
    ) -> Option<usize> {
        if visible.is_empty() {
            return None;
        }
        let step_pool = |pool: &[(usize, bool)]| -> Option<usize> {
            let n = pool.len() as isize;
            if n == 0 {
                return None;
            }
            let cur_idx = cur_seq.and_then(|s| pool.iter().position(|&(seq, _)| seq == s));
            let mut idx = match cur_idx {
                Some(i) => i as isize + delta,
                None if delta >= 0 => 0,
                None => n - 1,
            };
            let wrap = !auto || self.order == PlayOrder::RepeatAll;
            let step = if delta >= 0 { 1 } else { -1 };
            for _ in 0..pool.len() {
                if !wrap && (idx < 0 || idx >= n) {
                    return None;
                }
                let w = idx.rem_euclid(n) as usize;
                let (cand, offline) = pool[w];
                if !auto || !offline {
                    return Some(cand);
                }
                idx += step;
            }
            None
        };

        if self.order == PlayOrder::AlbumOrder {
            if let Some(cur) = self.current_track() {
                let alb = &cur.meta.album;
                if !alb.is_empty() {
                    let mut album_tracks: Vec<&TrackEntry> = visible
                        .iter()
                        .filter(|t| &t.meta.album == alb)
                        .collect();
                    if !album_tracks.is_empty() {
                        album_tracks.sort_by(|a, b| {
                            a.meta
                                .disc_number
                                .cmp(&b.meta.disc_number)
                                .then_with(|| a.meta.track_number.cmp(&b.meta.track_number))
                                .then_with(|| a.seq.cmp(&b.seq))
                        });
                        let pool: Vec<(usize, bool)> =
                            album_tracks.iter().map(|t| (t.seq, t.offline)).collect();
                        return step_pool(&pool);
                    }
                }
            }
        }
        let pool: Vec<(usize, bool)> = visible.iter().map(|t| (t.seq, t.offline)).collect();
        step_pool(&pool)
    }

    /// Peeks the next automatic track for gapless preloading without breaking shuffle history.
    pub(super) fn peek_next_seq_for_gapless(&mut self) -> Option<usize> {
        let cur_seq = self.current_seq?;
        if self.order == PlayOrder::RepeatOne {
            return Some(cur_seq);
        }
        if let Some(&queued) = self
            .up_next
            .iter()
            .find(|&&s| self.track_by_seq(s).is_some_and(|t| !t.offline))
        {
            return Some(queued);
        }
        let vis = self.playback_pool();
        if vis.is_empty() {
            return None;
        }
        if self.order == PlayOrder::Shuffle {
            let visible: Vec<usize> = vis
                .iter()
                .filter(|t| !t.offline || Some(t.seq) == self.current_seq)
                .map(|t| t.seq)
                .collect();
            if visible.is_empty() {
                return None;
            }
            if visible.len() == 1 {
                return Some(visible[0]);
            }
            self.sync_shuffle_deck(&visible);
            if self.shuffle_pos + 1 < self.shuffle_deck.len() {
                return Some(self.shuffle_deck[self.shuffle_pos + 1]);
            }
            return None;
        }
        self.step_linear_order(&vis, Some(cur_seq), 1, true)
    }

    pub(crate) fn set_play_order(&mut self, order: PlayOrder, cx: &mut Context<Self>) {
        if self.order == order {
            return;
        }
        self.order = order;
        self.preloaded_for_seq = None;
        self.engine.clear_preload();
        if self.order == PlayOrder::Shuffle {
            let pool = self.playback_pool();
            let visible: Vec<usize> = pool.iter().map(|t| t.seq).collect();
            self.rebuild_shuffle_deck(&visible, self.current_seq, None);
        }
        self.persist_settings();
        cx.notify();
    }

    pub(super) fn on_gapless_advanced(&mut self, next_seq: usize, cx: &mut Context<Self>) {
        let Some(track) = self.track_by_seq(next_seq).cloned() else {
            self.engine.unload();
            self.current_seq = None;
            self.playing_playlist_id = None;
            self.is_stopped = true;
            self.wave_scrubbing = false;
            self.wave_hover_ratio = None;
            self.sync_smtc();
            cx.notify();
            return;
        };
        if self.order != PlayOrder::RepeatOne && self.up_next.front() == Some(&next_seq) {
            self.up_next.pop_front();
        }
        if self.order == PlayOrder::Shuffle {
            if let Some(pos) = self.shuffle_deck.iter().position(|&s| s == next_seq) {
                self.shuffle_pos = pos;
            }
        }
        self.current_seq = Some(next_seq);
        if let Some(pl_idx) = self.playlist_idx_of_seq(next_seq) {
            self.playing_playlist_id = self.playlists.get(pl_idx).map(|p| p.id.clone());
            if pl_idx == self.active_playlist_idx {
                self.select_single(next_seq);
            }
        }
        self.preloaded_for_seq = None;
        self.wave_scrubbing = false;
        self.wave_hover_ratio = None;
        self.is_stopped = false;
        self.title_marquee_secs = 0.0;
        self.status_hint = None;
        self.spectrogram.borrow_mut().clear();
        self.spawn_cover_load(track.meta.path.clone(), cx);
        self.sync_smtc();
        self.persist_settings();
        cx.notify();
    }

    pub(super) fn on_track_ended(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cur_seq) = self.current_seq else {
            return;
        };
        if self.order == PlayOrder::RepeatOne {
            self.play_seq(cur_seq, true, window, cx);
            return;
        }
        if let Some(next) = self.pick_next_seq(1, true) {
            self.play_seq(next, true, window, cx);
        } else {
            self.is_stopped = true;
            self.spectrum.settled = false;
            self.sync_smtc();
            self.ensure_raf(window, cx);
            cx.notify();
        }
    }

    fn pick_next_seq(&mut self, delta: isize, auto: bool) -> Option<usize> {
        if delta > 0 {
            while let Some(queued) = self.up_next.pop_front() {
                if self
                    .track_by_seq(queued)
                    .is_some_and(|t| !auto || !t.offline)
                {
                    return Some(queued);
                }
            }
        }
        let vis = self.playback_pool();
        if vis.is_empty() {
            return None;
        }
        if self.order == PlayOrder::Shuffle {
            let visible: Vec<usize> = vis
                .iter()
                .filter(|t| !auto || !t.offline || Some(t.seq) == self.current_seq)
                .map(|t| t.seq)
                .collect();
            if visible.is_empty() {
                return None;
            }
            if visible.len() == 1 {
                return Some(visible[0]);
            }
            self.sync_shuffle_deck(&visible);
            let next_pos = self.shuffle_pos as isize + delta;
            if next_pos >= 0 && (next_pos as usize) < self.shuffle_deck.len() {
                self.shuffle_pos = next_pos as usize;
                return Some(self.shuffle_deck[self.shuffle_pos]);
            }
            if delta > 0 {
                let avoid_first = self.current_seq;
                self.rebuild_shuffle_deck(&visible, None, avoid_first);
                self.shuffle_pos = 0;
                return self.shuffle_deck.first().copied();
            } else {
                self.shuffle_pos = self.shuffle_deck.len().saturating_sub(1);
                return self.shuffle_deck.get(self.shuffle_pos).copied();
            }
        }

        self.step_linear_order(&vis, self.current_seq, delta, auto)
    }

    fn spawn_cover_load(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.cover_gen = self.cover_gen.wrapping_add(1);
        let my_gen = self.cover_gen;
        self.cover_image = None;
        self.cover_png = None;
        self.cover_lightbox = None;
        self.cover_lightbox_gen = self.cover_lightbox_gen.wrapping_add(1);
        cx.spawn(async move |weak, cx| {
            let art = cx
                .background_executor()
                .spawn(async move { read_cover_art(&path) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.cover_gen == my_gen {
                    if let Some((img, png)) = art {
                        this.cover_image = Some(img);
                        this.cover_png = Some(png);
                    }
                    this.sync_smtc();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Starts playback initiated directly from the Library UI (double-click, Enter, Play Now),
    /// locking the current `Ctrl+F` search filter ONLY if the user explicitly launched playback
    /// from filtered results.
    pub(crate) fn play_seq_from_view(
        &mut self,
        seq: usize,
        auto_play: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let q = self.search_query.trim();
        self.playback_filter_query = if q.is_empty() {
            None
        } else {
            Some(q.to_lowercase())
        };
        self.play_seq(seq, auto_play, window, cx);
    }

    pub(crate) fn play_seq(
        &mut self,
        seq: usize,
        auto_play: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.play_seq_at(seq, auto_play, 0.0, window, cx);
    }

    pub(super) fn play_seq_at(
        &mut self,
        seq: usize,
        auto_play: bool,
        initial_pos_secs: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(track) = self.track_by_seq(seq).cloned() else {
            return;
        };
        let clamped_pos = if initial_pos_secs.is_finite() {
            let p = initial_pos_secs.max(0.0);
            if track.meta.duration_secs > 0.0 {
                p.min((track.meta.duration_secs as f64 - 0.1).max(0.0))
            } else {
                p
            }
        } else {
            0.0
        };
        self.current_seq = Some(seq);
        if let Some(pl_idx) = self.playlist_idx_of_seq(seq) {
            let new_pl_id = self.playlists.get(pl_idx).map(|p| p.id.clone());
            if self.playing_playlist_id != new_pl_id && pl_idx != self.active_playlist_idx {
                self.playback_filter_query = None;
            }
            self.playing_playlist_id = new_pl_id;
            if pl_idx == self.active_playlist_idx {
                self.select_single(seq);
            }
        }
        self.preloaded_for_seq = None;
        self.wave_scrubbing = false;
        self.wave_hover_ratio = None;
        self.is_stopped = !auto_play && clamped_pos <= 0.01;
        self.title_marquee_secs = 0.0;
        self.status_hint = None;
        let (rg_g, rg_p) = self.effective_rg_for(&track.meta);
        self.engine.load_file(
            track.meta.path.clone(),
            auto_play,
            rg_g,
            rg_p,
            self.norm_on,
            track.meta.cue_start_secs.unwrap_or(0.0),
            track.meta.cue_end_secs,
            clamped_pos,
        );
        self.snap.is_loaded = true;
        self.snap.is_playing = auto_play;
        self.snap.duration_secs = track.meta.duration_secs;
        self.snap.position_secs = clamped_pos as f32;
        self.spectrum.has_content = true;
        self.spectrum.settled = false;
        self.stereo = StereoState::new(self.stereo.db_floor);
        self.spectrogram.borrow_mut().clear();
        self.ensure_raf(window, cx);
        self.spawn_cover_load(track.meta.path, cx);
        self.sync_smtc();
        self.persist_settings();
        cx.notify();
    }

    pub(crate) fn rebuild_shuffle_deck(
        &mut self,
        visible: &[usize],
        pin_first: Option<usize>,
        avoid_first: Option<usize>,
    ) {
        self.shuffle_deck.clear();
        self.shuffle_deck.extend_from_slice(visible);
        self.shuffle_rng.shuffle(&mut self.shuffle_deck);
        if let Some(pin) = pin_first {
            if let Some(pos) = self.shuffle_deck.iter().position(|&s| s == pin) {
                self.shuffle_deck.swap(0, pos);
            }
            self.shuffle_pos = 0;
        } else if let Some(avoid) = avoid_first {
            if self.shuffle_deck.len() > 1 && self.shuffle_deck[0] == avoid {
                let swap_idx = 1 + self.shuffle_rng.gen_range(self.shuffle_deck.len() - 1);
                self.shuffle_deck.swap(0, swap_idx);
            }
            self.shuffle_pos = 0;
        } else {
            self.shuffle_pos = 0;
        }
    }

    fn sync_shuffle_deck(&mut self, visible: &[usize]) {
        if self.shuffle_deck.is_empty() {
            self.rebuild_shuffle_deck(visible, self.current_seq, None);
            return;
        }
        let vis_set: HashSet<usize> = visible.iter().copied().collect();
        self.shuffle_deck.retain(|s| vis_set.contains(s));
        let deck_set: HashSet<usize> = self.shuffle_deck.iter().copied().collect();
        let added: Vec<usize> = visible
            .iter()
            .copied()
            .filter(|s| !deck_set.contains(s))
            .collect();
        if !added.is_empty() {
            let tail_start = (self.shuffle_pos + 1).min(self.shuffle_deck.len());
            self.shuffle_deck.extend(added);
            self.shuffle_rng.shuffle(&mut self.shuffle_deck[tail_start..]);
        }
        if let Some(cur) = self.current_seq {
            if let Some(pos) = self.shuffle_deck.iter().position(|&s| s == cur) {
                self.shuffle_pos = pos;
            } else {
                self.shuffle_pos = self.shuffle_pos.min(self.shuffle_deck.len().saturating_sub(1));
            }
        } else {
            self.shuffle_pos = self.shuffle_pos.min(self.shuffle_deck.len().saturating_sub(1));
        }
    }

    pub(crate) fn toggle_play(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.current_seq.is_none() {
            self.ensure_visible_cache();
            let visible: Vec<usize> = self.visible_entries_cache.iter().map(|t| t.seq).collect();
            if visible.is_empty() {
                return;
            }
            let start_seq = if self.order == PlayOrder::Shuffle {
                self.rebuild_shuffle_deck(&visible, None, None);
                self.shuffle_deck[0]
            } else {
                self.selected_seq
                    .filter(|s| visible.contains(s))
                    .unwrap_or(visible[0])
            };
            self.play_seq_from_view(start_seq, true, window, cx);
            return;
        }
        // Recover cleanly when the active track previously failed to load (e.g. reconnected drive)
        if !self.snap.is_loaded && self.snap.applied_gen >= self.engine.pending_gen() {
            if let Some(cur_seq) = self.current_seq {
                self.play_seq(cur_seq, true, window, cx);
                return;
            }
        }
        if self.snap.is_playing {
            self.engine.pause();
            self.snap.is_playing = false;
            self.is_stopped = false;
            self.persist_settings();
        } else {
            self.engine.play();
            self.snap.is_playing = true;
            self.is_stopped = false;
        }
        self.spectrum.settled = false;
        self.sync_smtc();
        self.ensure_raf(window, cx);
        cx.notify();
    }

    pub(crate) fn stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.engine.stop();
        self.snap.is_playing = false;
        self.snap.position_secs = 0.0;
        self.is_stopped = true;
        self.wave_scrubbing = false;
        self.wave_hover_ratio = None;
        self.preloaded_for_seq = None;
        self.spectrum.settled = false;
        self.stereo = StereoState::new(self.stereo.db_floor);
        self.spectrogram.borrow_mut().clear();
        self.sync_smtc();
        self.persist_settings();
        self.ensure_raf(window, cx);
        cx.notify();
    }

    pub(crate) fn step_track(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(seq) = self.pick_next_seq(delta, false) {
            let auto_play = self.snap.is_playing || self.current_seq.is_none();
            self.play_seq(seq, auto_play, window, cx);
        }
    }
}

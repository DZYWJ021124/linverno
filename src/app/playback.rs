use std::collections::HashSet;
use std::path::PathBuf;

use gpui_kit::*;

use crate::library::TrackEntry;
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
        self.persist_settings();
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
        let dur = self.snap.duration_secs.max(0.0) as f64;
        let target = secs.clamp(0.0, dur);
        self.engine.seek(target);
        self.snap.position_secs = target as f32;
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
        let target = (self.snap.duration_secs.max(0.0) * ratio) as f64;
        self.seek_to(target, cx);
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
        let valid: Vec<usize> = seqs
            .iter()
            .copied()
            .filter(|&seq| self.tracks.iter().any(|t| t.seq == seq))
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
        let valid: Vec<usize> = seqs
            .iter()
            .copied()
            .filter(|&seq| self.tracks.iter().any(|t| t.seq == seq))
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
        self.tracks.iter().find(|t| t.seq == seq)
    }

    /// Shared sequential / AlbumOrder / RepeatAll track stepping used by both live track
    /// stepping (`pick_next_seq`) and gapless lookahead preloading (`peek_next_seq_for_gapless`).
    fn step_linear_order(
        &self,
        list: &[(usize, String)],
        cur_seq: Option<usize>,
        delta: isize,
        auto: bool,
    ) -> Option<usize> {
        if list.is_empty() {
            return None;
        }
        if self.order == PlayOrder::AlbumOrder {
            if let Some(cur) = self.current_track() {
                let alb = &cur.meta.album;
                let pool: Vec<usize> = list
                    .iter()
                    .filter(|(_, a)| a == alb)
                    .map(|(s, _)| *s)
                    .collect();
                if !pool.is_empty() {
                    let pos = pool
                        .iter()
                        .position(|&s| Some(s) == cur_seq)
                        .unwrap_or(0) as isize;
                    let next = pos + delta;
                    if auto && (next < 0 || next >= pool.len() as isize) {
                        return None;
                    }
                    let wrapped = next.rem_euclid(pool.len() as isize) as usize;
                    return Some(pool[wrapped]);
                }
            }
        }
        let cur_idx = cur_seq.and_then(|s| list.iter().position(|(seq, _)| *seq == s));
        let pos = cur_idx.unwrap_or(0) as isize;
        let next = pos + delta;
        if auto && self.order != PlayOrder::RepeatAll && (next < 0 || next >= list.len() as isize) {
            return None;
        }
        let wrapped = next.rem_euclid(list.len() as isize) as usize;
        Some(list[wrapped].0)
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
            .find(|&&s| self.tracks.iter().any(|t| t.seq == s))
        {
            return Some(queued);
        }
        self.ensure_visible_cache();
        let list: Vec<(usize, String)> = self
            .visible_entries_cache
            .iter()
            .map(|t| (t.seq, t.meta.album.clone()))
            .collect();
        if list.is_empty() {
            return None;
        }
        if self.order == PlayOrder::Shuffle {
            let visible: Vec<usize> = list.iter().map(|(s, _)| *s).collect();
            if visible.len() == 1 {
                return Some(visible[0]);
            }
            self.sync_shuffle_deck(&visible);
            if self.shuffle_pos + 1 < self.shuffle_deck.len() {
                return Some(self.shuffle_deck[self.shuffle_pos + 1]);
            }
            return None;
        }
        self.step_linear_order(&list, Some(cur_seq), 1, true)
    }

    pub(crate) fn set_play_order(&mut self, order: PlayOrder, cx: &mut Context<Self>) {
        if self.order == order {
            return;
        }
        self.order = order;
        self.preloaded_for_seq = None;
        self.engine.clear_preload();
        if self.order == PlayOrder::Shuffle {
            self.ensure_visible_cache();
            let visible: Vec<usize> = self.visible_entries_cache.iter().map(|t| t.seq).collect();
            self.rebuild_shuffle_deck(&visible, self.current_seq, None);
        }
        self.persist_settings();
        cx.notify();
    }

    pub(super) fn on_gapless_advanced(&mut self, next_seq: usize, cx: &mut Context<Self>) {
        let Some(track) = self.tracks.iter().find(|t| t.seq == next_seq).cloned() else {
            return;
        };
        if self.up_next.front() == Some(&next_seq) {
            self.up_next.pop_front();
        }
        if self.order == PlayOrder::Shuffle {
            if let Some(pos) = self.shuffle_deck.iter().position(|&s| s == next_seq) {
                self.shuffle_pos = pos;
            }
        }
        self.current_seq = Some(next_seq);
        self.select_single(next_seq);
        self.preloaded_for_seq = None;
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
            self.spectrum.settled = false;
            self.sync_smtc();
            self.ensure_raf(window, cx);
            cx.notify();
        }
    }

    fn pick_next_seq(&mut self, delta: isize, auto: bool) -> Option<usize> {
        if delta > 0 {
            while let Some(queued) = self.up_next.pop_front() {
                if self.tracks.iter().any(|t| t.seq == queued) {
                    return Some(queued);
                }
            }
        }
        self.ensure_visible_cache();
        let list: Vec<(usize, String)> = self
            .visible_entries_cache
            .iter()
            .map(|t| (t.seq, t.meta.album.clone()))
            .collect();
        if list.is_empty() {
            return None;
        }
        if self.order == PlayOrder::Shuffle {
            let visible: Vec<usize> = list.iter().map(|(s, _)| *s).collect();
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

        self.step_linear_order(&list, self.current_seq, delta, auto)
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
        let Some(track) = self.tracks.iter().find(|t| t.seq == seq).cloned() else {
            return;
        };
        self.current_seq = Some(seq);
        self.select_single(seq);
        self.preloaded_for_seq = None;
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
            initial_pos_secs,
        );
        self.snap.is_loaded = true;
        self.snap.is_playing = auto_play;
        self.snap.duration_secs = track.meta.duration_secs;
        self.snap.position_secs = initial_pos_secs as f32;
        self.spectrum.has_content = true;
        self.spectrum.settled = false;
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
        let mut added: Vec<usize> = visible
            .iter()
            .copied()
            .filter(|s| !deck_set.contains(s))
            .collect();
        if !added.is_empty() {
            self.shuffle_rng.shuffle(&mut added);
            for s in added {
                let tail_start = (self.shuffle_pos + 1).min(self.shuffle_deck.len());
                let span = self.shuffle_deck.len() - tail_start;
                let ins = tail_start + self.shuffle_rng.gen_range(span + 1);
                self.shuffle_deck.insert(ins, s);
            }
        }
        if let Some(cur) = self.current_seq {
            if let Some(pos) = self.shuffle_deck.iter().position(|&s| s == cur) {
                self.shuffle_pos = pos;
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
            self.play_seq(start_seq, true, window, cx);
            return;
        }
        if self.snap.is_playing {
            self.engine.pause();
            self.snap.is_playing = false;
            self.persist_settings();
        } else {
            self.engine.play();
            self.snap.is_playing = true;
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
        self.preloaded_for_seq = None;
        self.spectrum.settled = false;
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

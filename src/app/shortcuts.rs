use gpui_kit::*;

use crate::library::PlaylistExportScope;

use super::{LinvernoApp, Page};

impl LinvernoApp {
    pub(super) fn on_capture_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.playlist_rename_input.focus_handle(cx).is_focused(window) {
            match ev.keystroke.key.as_str() {
                "escape" => {
                    self.cancel_rename_playlist(window, cx);
                    cx.stop_propagation();
                }
                "enter" => {
                    self.commit_rename_playlist(window, cx);
                    cx.stop_propagation();
                }
                _ => {}
            }
            return;
        }
        if !self.search_input.focus_handle(cx).is_focused(window) {
            return;
        }
        match ev.keystroke.key.as_str() {
            "escape" => {
                window.focus(&self.focus_handle, cx);
                cx.stop_propagation();
                cx.notify();
            }
            "down" | "enter" if self.page == Page::Library => {
                window.focus(&self.focus_handle, cx);
                if self.selected_seq.is_none() {
                    self.move_library_selection(1, false, Some(false), cx);
                } else {
                    cx.notify();
                }
                cx.stop_propagation();
            }
            _ => {}
        }
    }

    pub(super) fn on_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.search_input.focus_handle(cx).is_focused(window)
            || self.playlist_rename_input.focus_handle(cx).is_focused(window)
        {
            return;
        }
        let key = ev.keystroke.key.as_str();
        let mods = ev.keystroke.modifiers;
        let ctrl = mods.control || mods.platform;
        let shift = mods.shift;
        let alt = mods.alt;

        // Modal overlays (Cover Lightbox / Track Info) capture keyboard input so background
        // shortcuts (like Delete / Enter / Ctrl+F / Space) never fire behind the modal backdrop.
        if self.cover_lightbox.is_some() || self.track_info_seq.is_some() {
            if !ctrl && !alt {
                if key == "escape" {
                    if self.cover_lightbox.is_some() {
                        self.close_cover_lightbox(cx);
                    } else {
                        self.track_info_seq = None;
                        cx.notify();
                    }
                } else if key == "i" && self.track_info_seq.is_some() {
                    self.track_info_seq = None;
                    cx.notify();
                }
            }
            return;
        }

        // Global Ctrl shortcuts (work on both Analyzer and Library pages)
        if ctrl && !alt {
            match key {
                "f" => {
                    if self.page != Page::Library {
                        self.switch_page(Page::Library, window, cx);
                    }
                    let fh = self.search_input.focus_handle(cx);
                    window.focus(&fh, cx);
                    cx.notify();
                    return;
                }
                "l" => {
                    self.locate_current_track(window, cx);
                    return;
                }
                "o" if shift => {
                    self.open_load_playlist_as_library_dialog(window, cx);
                    return;
                }
                "s" if !shift => {
                    self.open_export_playlist_dialog(
                        PlaylistExportScope::FullLibrary,
                        None,
                        window,
                        cx,
                    );
                    return;
                }
                "left" => {
                    self.step_track(-1, window, cx);
                    return;
                }
                "right" => {
                    self.step_track(1, window, cx);
                    return;
                }
                "up" => {
                    if !self.snap.is_bit_perfect {
                        self.set_volume_with_slider(self.volume_pct + 5.0, window, cx);
                    }
                    return;
                }
                "down" => {
                    if !self.snap.is_bit_perfect {
                        self.set_volume_with_slider(self.volume_pct - 5.0, window, cx);
                    }
                    return;
                }
                _ => {}
            }
        }

        if self.page == Page::Library {
            if ctrl && !alt && key == "a" {
                self.ensure_visible_cache();
                let visible: Vec<usize> = self.visible_entries_cache.iter().map(|t| t.seq).collect();
                self.selected_seqs.clear();
                for &s in &visible {
                    self.selected_seqs.insert(s);
                }
                if self
                    .selected_seq
                    .is_none_or(|s| !self.selected_seqs.contains(&s))
                {
                    self.selected_seq = visible.first().copied();
                }
                self.selection_anchor = visible.first().copied();
                cx.notify();
                return;
            }

            if !ctrl && !alt {
                match key {
                    "up" => {
                        self.move_library_selection(-1, shift, None, cx);
                        return;
                    }
                    "down" => {
                        self.move_library_selection(1, shift, None, cx);
                        return;
                    }
                    "pageup" => {
                        self.move_library_selection(-10, shift, None, cx);
                        return;
                    }
                    "pagedown" => {
                        self.move_library_selection(10, shift, None, cx);
                        return;
                    }
                    "home" => {
                        self.move_library_selection(0, shift, Some(false), cx);
                        return;
                    }
                    "end" => {
                        self.move_library_selection(0, shift, Some(true), cx);
                        return;
                    }
                    "enter" => {
                        if let Some(seq) = self.selected_seq {
                            self.play_seq_from_view(seq, true, window, cx);
                        }
                        return;
                    }
                    "delete" | "backspace" => {
                        self.remove_selected_track(window, cx);
                        return;
                    }
                    "escape" => {
                        if !self.search_query.is_empty() {
                            self.search_query.clear();
                            self.mark_library_dirty();
                            self.search_input
                                .update(cx, |s, cx| s.set_value("", window, cx));
                        } else if self.selected_seqs.len() > 1 {
                            if let Some(seq) = self.selected_seq {
                                self.select_single(seq);
                            }
                        } else {
                            self.selected_seqs.clear();
                            self.selected_seq = None;
                            self.selection_anchor = None;
                        }
                        cx.notify();
                        return;
                    }
                    _ => {}
                }
            }
        }

        if ctrl || alt {
            return;
        }

        match key {
            "space" => self.toggle_play(window, cx),
            "m" => self.toggle_mute(window, cx),
            "up" if self.page == Page::Analyzer => {
                if !self.snap.is_bit_perfect {
                    self.set_volume_with_slider(self.volume_pct + 5.0, window, cx);
                }
            }
            "down" if self.page == Page::Analyzer => {
                if !self.snap.is_bit_perfect {
                    self.set_volume_with_slider(self.volume_pct - 5.0, window, cx);
                }
            }
            "left" => {
                if self.snap.is_loaded {
                    self.seek_to((self.snap.position_secs - 5.0) as f64, cx);
                }
            }
            "right" => {
                if self.snap.is_loaded {
                    self.seek_to((self.snap.position_secs + 5.0) as f64, cx);
                }
            }
            "1" => {
                window.focus(&self.focus_handle, cx);
                self.switch_page(Page::Analyzer, window, cx);
            }
            "2" => {
                window.focus(&self.focus_handle, cx);
                self.switch_page(Page::Library, window, cx);
            }
            "t" => self.toggle_theme(None, window, cx),
            "r" => {
                let next = if (self.spectrum.db_floor - (-60.0)).abs() < 1.0 {
                    -72.0
                } else if (self.spectrum.db_floor - (-72.0)).abs() < 1.0 {
                    -96.0
                } else {
                    -60.0
                };
                self.spectrum.set_db_floor(next);
                self.stereo.set_db_floor(next);
                self.persist_settings();
                self.ensure_raf(window, cx);
                cx.notify();
            }
            "v" => {
                let next = self.analyzer_view.next();
                self.set_analyzer_view(next, window, cx);
            }
            "f" => {
                if self.analyzer_view != crate::stereo::AnalyzerViewMode::Split {
                    self.set_analyzer_view(crate::stereo::AnalyzerViewMode::Split, window, cx);
                }
                let next = self.split_style.toggle();
                self.set_split_style(next, window, cx);
            }
            "n" => {
                self.norm_on = !self.norm_on;
                let (g, p) = self.current_track_rg();
                self.engine.set_norm_gain(g, p, self.norm_on);
                self.persist_settings();
                self.ensure_raf(window, cx);
                cx.notify();
            }
            "i" => {
                self.open_track_info_for_active(cx);
            }
            _ => {}
        }
    }
}

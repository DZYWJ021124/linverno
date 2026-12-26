use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use gpui_kit::component::popover::Popover;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::audio::NormSource;
use crate::capture;
use crate::fonts::FONT_UI;
use crate::spectrum::render_window_bg_bars;
use crate::theme::{Palette, apply_gpui_palette, apply_gpui_theme};
use crate::transition::{ThemeTransition, render_theme_transition_overlay};

use super::{LinvernoApp, Page};

#[derive(Clone, Copy, Default)]
pub(super) struct PlaybackSyncOutcome {
    pub(super) ended_advanced: bool,
    pub(super) state_changed: bool,
}

#[inline]
pub(super) fn ease_out_quart(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u * u
}

impl LinvernoApp {
    fn needs_animation(&self) -> bool {
        let marquee_active = self.page == Page::Analyzer
            && self.title_overflow.get()
            && (self.snap.is_playing || self.title_hovered);
        self.theme_anim.is_some()
            || self.tab_anim_active
            || self.view_anim_active
            || self.snap.applied_gen < self.engine.pending_gen()
            || self.snap.is_playing
            || self.snap.rms > 1e-6
            || self.snap.wave_scanning
            || self.snap.norm_source == NormSource::Scanning
            || marquee_active
            || (!self.was_hidden
                && (!self.spectrum.settled
                    || (self.analyzer_view.shows_stereo() && !self.stereo.settled)))
    }

    pub(crate) fn switch_page(&mut self, target: Page, window: &mut Window, cx: &mut Context<Self>) {
        let target_pos = match target {
            Page::Analyzer => 0.0_f32,
            Page::Library => 1.0_f32,
        };
        self.page = target;
        if (self.tab_slide_pos - target_pos).abs() > 1e-4 {
            self.tab_anim_from = self.tab_slide_pos;
            self.tab_anim_to = target_pos;
            self.tab_anim_elapsed = 0.0;
            self.tab_anim_active = true;
        } else {
            self.tab_slide_pos = target_pos;
            self.tab_anim_active = false;
        }
        if target == Page::Analyzer {
            self.spectrum.settled = false;
            if self.analyzer_view.shows_stereo() {
                self.stereo.settled = false;
            }
        }
        self.sync_stereo_active();
        self.ensure_raf(window, cx);
        cx.notify();
    }

    pub(crate) fn ensure_raf(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.raf_running || !self.needs_animation() {
            return;
        }
        self.raf_running = true;
        self.last_frame = Instant::now();
        self.schedule_next_frame(window, cx);
    }

    fn schedule_next_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        window.on_next_frame(move |window, app| {
            let _ = weak.update(app, |this, cx| {
                this.on_animation_frame(window, cx);
            });
        });
    }

    /// Synchronizes engine state with UI/OS state (gapless handoff, natural EOF auto-advance,
    /// 3.5 s gapless preload, periodic position save, Windows SMTC timeline & Taskbar progress).
    /// Invoked both by foreground `on_animation_frame` and by the background OS event pump when
    /// Windows pauses `on_next_frame` (minimized / occluded / virtual desktop / locked screen).
    pub(super) fn sync_playback_state(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PlaybackSyncOutcome {
        let prev_playing = self.snap.is_playing;
        let prev_lost = self.snap.device_lost;
        self.snap = self.engine.snapshot();
        if let Some(ref f) = self.device_lost_poll {
            f.store(self.snap.device_lost, Ordering::Relaxed);
        }

        let mut outcome = PlaybackSyncOutcome::default();
        if prev_lost != self.snap.device_lost {
            self.devices = self.engine.devices();
            outcome.state_changed = true;
        }

        // Seamless gapless track advance (zero WASAPI reopen!)
        if self.snap.gapless_advanced_gen != self.last_gapless_gen {
            self.last_gapless_gen = self.snap.gapless_advanced_gen;
            if let Some(next_seq) = self.snap.gapless_seq {
                self.on_gapless_advanced(next_seq, cx);
                outcome.state_changed = true;
            }
        }

        // Auto-advance on natural EOF (when track wasn't gaplessly chained, e.g. rate change in
        // Exclusive or DSD). Checked BEFORE `is_playing != prev_playing` SMTC sync so OS media
        // controls never flicker Paused -> Playing between consecutive tracks.
        if self.snap.track_ended_gen != self.last_ended_gen {
            self.last_ended_gen = self.snap.track_ended_gen;
            self.on_track_ended(window, cx);
            outcome.ended_advanced = true;
            outcome.state_changed = true;
            return outcome;
        }

        if self.snap.is_playing != prev_playing {
            self.sync_smtc();
            outcome.state_changed = true;
        }

        // Preload upcoming track up to 10 seconds before EOF (or halfway for short tracks) so both
        // gapless audio handoff and background EBU R128 loudness pre-scanning complete BEFORE Track B starts.
        if self.snap.is_playing
            && !self.snap.is_bit_perfect
            && self.snap.duration_secs > 2.0
            && self.preloaded_for_seq != self.current_seq
        {
            let rem = self.snap.duration_secs - self.snap.position_secs;
            let lead = (self.snap.duration_secs * 0.5).clamp(1.5, 10.0);
            if rem <= lead && rem > 0.25 {
                self.preloaded_for_seq = self.current_seq;
                if let Some(next_seq) = self.peek_next_seq_for_gapless() {
                    if let Some(next_tr) = self.tracks.iter().find(|t| t.seq == next_seq) {
                        if !next_tr.meta.is_dsd {
                            let (rg_g, rg_p) = self.effective_rg_for(&next_tr.meta);
                            self.engine.preload_next(
                                next_seq,
                                next_tr.meta.path.clone(),
                                rg_g,
                                rg_p,
                                next_tr.meta.cue_start_secs.unwrap_or(0.0),
                                next_tr.meta.cue_end_secs,
                            );
                        }
                    }
                }
            }
        }

        // Periodically checkpoint playback position every 8 seconds during active playback
        if self.snap.is_playing && self.last_pos_save.elapsed() >= Duration::from_secs(8) {
            self.last_pos_save = Instant::now();
            self.persist_settings();
        }

        // Throttled Windows SMTC timeline (4 s) & Taskbar progress (250 ms) sync
        self.sync_smtc_timeline(false);
        self.sync_taskbar_progress(false);

        outcome
    }

    fn on_animation_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.raf_running = false;
        let now = Instant::now();
        self.last_raf_ms.store(
            self.bg_epoch.elapsed().as_millis() as u64,
            Ordering::Relaxed,
        );
        let dt = now
            .duration_since(self.last_frame)
            .as_secs_f32()
            .clamp(0.001, 0.1);
        self.last_frame = now;

        self.drain_os_events(window, cx);

        let prev_wave_ver = self.snap.waveform_version;
        let outcome = self.sync_playback_state(window, cx);
        if outcome.ended_advanced {
            return;
        }

        // Advance long-title marquee smoothly while playing or hovering
        if self.page == Page::Analyzer
            && self.title_overflow.get()
            && (self.snap.is_playing || self.title_hovered)
        {
            self.title_marquee_secs += dt;
        } else if !self.title_hovered && !self.snap.is_playing {
            self.title_marquee_secs = 0.0;
        }

        let has_content = self.snap.is_loaded || self.current_seq.is_some();
        if !self.was_hidden {
            self.spectrum.step(
                dt,
                self.snap.is_playing,
                has_content,
                &self.snap.bands_db,
                self.snap.rms,
                self.snap.rms_l,
                self.snap.rms_r,
                self.snap.clipped,
            );
            if self.analyzer_view.shows_stereo() || self.view_anim_active {
                self.stereo.step(
                    dt,
                    self.snap.is_playing,
                    has_content,
                    &self.snap.stereo,
                    self.snap.rms,
                );
            }
        }

        let wave_updated = self.snap.waveform_version != prev_wave_ver;

        let mut finished_dark: Option<bool> = None;
        let mut mid_pal: Option<(Palette, bool)> = None;
        let anim_active = if let Some(anim) = self.theme_anim.as_mut() {
            if let Some(final_dark) = anim.step(dt) {
                finished_dark = Some(final_dark);
                self.theme_anim = None;
                false
            } else {
                mid_pal = Some((anim.current_palette(), anim.progress >= 0.5));
                true
            }
        } else {
            false
        };
        if let Some((cur_pal, past_half)) = mid_pal {
            apply_gpui_palette(cur_pal, cx);
            if past_half {
                capture::sync_dwm_dark_mode(self.dark);
            }
        }
        if let Some(final_dark) = finished_dark {
            self.dark = final_dark;
            apply_gpui_theme(self.dark, Some(window), cx);
            capture::sync_dwm_dark_mode(self.dark);
        }

        let mut tab_anim_stepped = false;
        if self.tab_anim_active {
            const TAB_SLIDE_SECS: f32 = 0.24;
            tab_anim_stepped = true;
            self.tab_anim_elapsed += dt;
            let raw = (self.tab_anim_elapsed / TAB_SLIDE_SECS).clamp(0.0, 1.0);
            let eased = ease_out_quart(raw);
            self.tab_slide_pos =
                self.tab_anim_from + (self.tab_anim_to - self.tab_anim_from) * eased;
            if raw >= 1.0 {
                self.tab_slide_pos = self.tab_anim_to;
                self.tab_anim_active = false;
            }
        }
        if self.view_anim_active {
            const VIEW_SLIDE_SECS: f32 = 0.26;
            tab_anim_stepped = true;
            self.view_anim_elapsed += dt;
            let raw = (self.view_anim_elapsed / VIEW_SLIDE_SECS).clamp(0.0, 1.0);
            let eased = ease_out_quart(raw);
            self.view_slide_pos =
                self.view_anim_from + (self.view_anim_to - self.view_anim_from) * eased;
            if raw >= 1.0 {
                self.view_slide_pos = self.view_anim_to;
                self.view_anim_active = false;
                self.sync_stereo_active();
            }
        }

        let should_paint = if self.fps_cap == 0 || wave_updated || anim_active || tab_anim_stepped {
            true
        } else {
            let target_ms = 1000.0 / self.fps_cap as f32;
            let elapsed_ms = now.duration_since(self.last_paint).as_secs_f32() * 1000.0;
            self.fps_budget_ms =
                (self.fps_budget_ms + elapsed_ms.min(target_ms * 2.0)).min(target_ms * 2.0);
            self.last_paint = now;
            if self.fps_budget_ms >= target_ms {
                self.fps_budget_ms -= target_ms;
                true
            } else {
                false
            }
        };

        if should_paint {
            cx.notify();
        }

        if self.needs_animation() {
            self.raf_running = true;
            self.schedule_next_frame(window, cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn toggle_theme(
        &mut self,
        origin: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let vp = window.viewport_size();
        let vp_w: f32 = vp.width.into();
        let center = origin.unwrap_or_else(|| point(px((vp_w - 156.0).max(80.0)), px(17.0)));
        let from_pal = self
            .theme_anim
            .as_ref()
            .map(|a| a.current_palette())
            .unwrap_or_else(|| Palette::for_mode(self.dark));

        let new_dark = !self.dark;
        self.dark = new_dark;
        // Do NOT snap gpui-component global theme to `new_dark` immediately: keep it synced to
        // `from_pal` at t=0 and interpolate every frame in `on_animation_frame` so transport
        // buttons & inputs smoothly crossfade in lockstep with the linear gradient sweep!
        apply_gpui_palette(from_pal, cx);
        self.theme_anim = Some(ThemeTransition::start(from_pal, new_dark, center));
        self.persist_settings();
        self.ensure_raf(window, cx);
        cx.notify();
    }
}

impl Render for LinvernoApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.needs_animation() && !self.raf_running {
            self.ensure_raf(window, cx);
        }
        if self.page == Page::Library {
            self.ensure_visible_cache();
        }

        let (pal, theme_overlay) = if let Some(anim) = self.theme_anim {
            (
                anim.current_palette(),
                Some(render_theme_transition_overlay(anim)),
            )
        } else {
            (Palette::for_mode(self.dark), None)
        };

        let bg_spec = Arc::new(self.spectrum.clone());

        div()
            .relative()
            .size_full()
            .bg(pal.bg)
            .font_family(FONT_UI)
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .child(render_window_bg_bars(bg_spec, pal)),
            )
            .child(
                v_flex()
                    .relative()
                    .size_full()
                    .text_color(pal.text)
                    .track_focus(&self.focus_handle)
                    .capture_key_down(cx.listener(Self::on_capture_key_down))
                    .on_key_down(cx.listener(Self::on_key_down))
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                        if this.wave_scrubbing {
                            if !ev.dragging() {
                                this.commit_waveform_scrub(ev.position.x, cx);
                            } else {
                                this.update_waveform_scrub_hover(ev.position.x, cx);
                            }
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                            if this.wave_scrubbing {
                                this.commit_waveform_scrub(ev.position.x, cx);
                            }
                        }),
                    )
                    .on_drop(cx.listener(|this, paths: &ExternalPaths, win, cx| {
                        let list = paths.paths().to_vec();
                        this.import_paths_async(list, true, false, win, cx);
                    }))
                    .child(self.render_title_bar(pal, window, cx))
                    .child(self.render_header(pal, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.0))
                            .w_full()
                            .flex()
                            .flex_col()
                            .opacity(if self.tab_anim_active {
                                let t = (self.tab_anim_elapsed / 0.18).clamp(0.0, 1.0);
                                0.22 + 0.78 * ease_out_quart(t)
                            } else {
                                1.0
                            })
                            .child(match self.page {
                                Page::Analyzer => {
                                    self.render_analyzer_page(pal, window, cx).into_any_element()
                                }
                                Page::Library => {
                                    self.render_library_page(pal, window, cx).into_any_element()
                                }
                            }),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .px(px(20.0))
                            .py(px(6.5))
                            .bg(pal.bg.alpha(0.50))
                            .border_t_1()
                            .border_color(pal.line.alpha(0.5))
                            .justify_between()
                            .items_center()
                            .text_xs()
                            .text_color(pal.muted)
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(match self.page {
                                        Page::Analyzer => {
                                            "SPACE PLAY  ·  ←/→ SEEK  ·  CTRL+←/→ TRACK  ·  M MUTE"
                                        }
                                        Page::Library => {
                                            "↑/↓ SELECT  ·  ENTER PLAY  ·  DEL REMOVE  ·  CTRL+F SEARCH"
                                        }
                                    })
                                    .child(
                                        Popover::new("shortcuts-pop")
                                            .anchor(Anchor::BottomLeft)
                                            .offset(px(8.0))
                                            .appearance(false)
                                            .trigger(crate::ui::StudioPopoverTrigger::new(
                                                move |is_open| {
                                                    div()
                                                        .id("btn-shortcuts-help")
                                                        .cursor_pointer()
                                                        .px(px(6.0))
                                                        .py(px(1.0))
                                                        .rounded(px(4.0))
                                                        .bg(if is_open {
                                                            pal.accent_soft
                                                        } else {
                                                            pal.panel_alt.alpha(0.72)
                                                        })
                                                        .font_family(crate::fonts::FONT_MONO)
                                                        .text_size(px(10.0))
                                                        .font_weight(FontWeight::BOLD)
                                                        .text_color(if is_open {
                                                            pal.accent
                                                        } else {
                                                            pal.muted
                                                        })
                                                        .hover(move |s| {
                                                            s.bg(pal.accent_soft)
                                                                .text_color(pal.accent)
                                                        })
                                                        .child("?")
                                                },
                                            ))
                                            .content(move |_, _, _| {
                                                let row = |k: &'static str, desc: &'static str| {
                                                    h_flex()
                                                        .w_full()
                                                        .justify_between()
                                                        .items_center()
                                                        .gap(px(16.0))
                                                        .child(
                                                            div()
                                                                .font_family(crate::fonts::FONT_MONO)
                                                                .text_size(px(10.5))
                                                                .font_weight(FontWeight::BOLD)
                                                                .text_color(pal.accent)
                                                                .child(k),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(11.0))
                                                                .text_color(pal.text)
                                                                .child(desc),
                                                        )
                                                };
                                                v_flex()
                                                    .w(px(270.0))
                                                    .p(px(12.0))
                                                    .gap(px(5.0))
                                                    .bg(pal.panel)
                                                    .rounded(px(9.0))
                                                    .shadow(crate::ui::glacial_popover_shadows(pal))
                                                    .child(
                                                        div()
                                                            .pb(px(4.0))
                                                            .border_b_1()
                                                            .border_color(pal.line.alpha(0.55))
                                                            .font_family(crate::fonts::FONT_MONO)
                                                            .text_size(px(10.0))
                                                            .font_weight(FontWeight::BOLD)
                                                            .text_color(pal.muted)
                                                            .child("KEYBOARD SHORTCUTS"),
                                                    )
                                                    .child(row("SPACE", "Play / Pause"))
                                                    .child(row("← / →", "Seek ±5 s"))
                                                    .child(row("CTRL + ←/→", "Previous / Next track"))
                                                    .child(row("↑ / ↓  (CTRL)", "Volume ±5%"))
                                                    .child(row("M", "Mute / Unmute"))
                                                    .child(row("1 / 2", "Analyzer / Library"))
                                                    .child(row("CTRL + F", "Search Library"))
                                                    .child(row("CTRL + L", "Locate Playing Track"))
                                                    .child(row("I", "Track Information"))
                                                    .child(row("T", "Toggle Dark / Light"))
                                                    .child(row("R", "Cycle Spectrum Range"))
                                                    .child(row("V", "Toggle Stereo Field Split"))
                                                    .child(row("N", "Toggle Loudness Norm"))
                                            }),
                                    ),
                            )
                            .child(if self.snap.is_playing {
                                if self.fps_cap == 0 {
                                    "ACTIVE · MAX FPS".to_string()
                                } else {
                                    format!("ACTIVE · {} FPS", self.fps_cap)
                                }
                            } else if self.spectrum.settled
                                && (!self.analyzer_view.shows_stereo() || self.stereo.settled)
                                && !self.view_anim_active
                            {
                                "IDLE · 0 FPS".to_string()
                            } else {
                                "DECAYING".to_string()
                            }),
                    ),
            )
            .when_some(
                self.track_info_seq
                    .and_then(|s| self.tracks.iter().find(|t| t.seq == s).cloned()),
                |this, entry| this.child(self.render_track_info_modal(&entry, pal, cx)),
            )
            .when_some(self.cover_lightbox.clone(), |this, lb| {
                this.child(self.render_cover_lightbox_modal(&lb, pal, cx))
            })
            .when_some(theme_overlay, |this, overlay| this.child(overlay))
    }
}

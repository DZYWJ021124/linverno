use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::audio::NormSource;
use crate::fonts::{FONT_MONO, ui_font};
use crate::i18n::Lang;
use crate::spectrum::render_window_bg_bars;
use crate::theme::{Palette, apply_gpui_palette, apply_gpui_theme};
use crate::transition::{ThemeTransition, render_theme_transition_overlay};
use crate::ui::{
    cool_shadow_base, glacial_card_bg, ice_highlight_base, lerp_f32, mix_col, pal_darkness,
};
use crate::win_integration::sync_dwm_dark_mode;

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
        let drop_fading = self
            .drop_overlay_shown_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(180));
        self.theme_anim.is_some()
            || self.tab_anim.is_active()
            || self.view_anim.is_active()
            || self.split_style_anim.is_active()
            || self.playlist_anim.is_active()
            || drop_fading
            || self.snap.applied_gen < self.engine.pending_gen()
            || self.snap.is_playing
            || self.snap.rms > 1e-6
            || self.snap.wave_scanning
            || self.snap.norm_source == NormSource::Scanning
            || marquee_active
            || (!self.was_hidden
                && (!self.spectrum.settled
                    || (self.page == Page::Analyzer
                        && self.analyzer_view.shows_stereo()
                        && !self.stereo.settled)))
    }

    pub(crate) fn switch_page(&mut self, target: Page, window: &mut Window, cx: &mut Context<Self>) {
        let target_pos = match target {
            Page::Analyzer => 0.0_f32,
            Page::Library => 1.0_f32,
        };
        if self.page == Page::Analyzer && target != Page::Analyzer {
            self.wave_scrubbing = false;
            self.wave_hover_ratio = None;
            self.spec_hover_pos = None;
            self.stereo_hover_pos = None;
            self.lufs_hover_pos = None;
            self.spectrogram_tex.borrow_mut().evict(window);
        }
        self.page = target;
        self.tab_anim.animate_to(target_pos);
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
        let fresh = self.engine.snapshot();
        let pending = fresh.applied_gen < self.engine.pending_gen();
        if pending {
            // A UI transport command (Load/Play/Pause/Stop/Seek/Unload) is still in flight on the
            // audio thread: silently advance stale EOF/gapless counters without firing handlers or
            // overwriting optimistic UI state / pushing stale state back to Windows SMTC.
            self.last_ended_gen = fresh.track_ended_gen;
            self.last_gapless_gen = fresh.gapless_advanced_gen;
            return PlaybackSyncOutcome::default();
        }
        self.snap = fresh;

        let mut outcome = PlaybackSyncOutcome::default();
        if prev_lost != self.snap.device_lost {
            outcome.state_changed = true;
        }
        if self.snap.is_playing {
            self.is_stopped = false;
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
        // gapless audio handoff (PCM, DSD→PCM, and same-spec Bit-Perfect DoP/Native DSD) and
        // background EBU R128 loudness pre-scanning complete BEFORE Track B starts.
        if self.snap.is_playing
            && self.snap.duration_secs > 2.0
            && self.preloaded_for_seq != self.current_seq
        {
            let rem = self.snap.duration_secs - self.snap.position_secs;
            let lead = (self.snap.duration_secs * 0.5).clamp(1.5, 10.0);
            if rem <= lead && rem > 0.25 {
                self.preloaded_for_seq = self.current_seq;
                if let Some(next_seq) = self.peek_next_seq_for_gapless() {
                    if let Some(next_tr) = self.track_by_seq(next_seq).cloned() {
                        let bit_perfect_compatible = !self.snap.is_bit_perfect
                            || self.current_track().is_some_and(|cur| {
                                next_tr.meta.is_dsd
                                    && cur.meta.is_dsd
                                    && next_tr.meta.sample_rate == cur.meta.sample_rate
                                    && next_tr.meta.channels == cur.meta.channels
                            });
                        if bit_perfect_compatible {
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
            self.spectrum.step_with_hires(
                dt,
                self.snap.is_playing,
                has_content,
                &self.snap.bands_db,
                &self.snap.hires_db,
                self.snap.fft_sample_rate,
                self.snap.rms,
                self.snap.rms_l,
                self.snap.rms_r,
                self.snap.clipped,
            );
            self.spec_snapshot_dirty = true;
            self.spectrogram
                .borrow_mut()
                .step(dt, self.snap.is_playing, &self.spectrum);
            self.loudness
                .step(dt, self.snap.is_playing, &self.snap.loudness);
            if self.page == Page::Analyzer && self.analyzer_view.shows_stereo() {
                self.stereo.step(
                    dt,
                    self.snap.is_playing,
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
                true
            } else {
                mid_pal = Some((anim.current_palette(), anim.take_midpoint_dwm_sync()));
                true
            }
        } else {
            false
        };
        if let Some((cur_pal, sync_dwm_now)) = mid_pal {
            apply_gpui_palette(cur_pal, cx);
            if sync_dwm_now {
                sync_dwm_dark_mode(self.dark);
            }
        }
        if let Some(final_dark) = finished_dark {
            self.dark = final_dark;
            apply_gpui_theme(self.dark, Some(window), cx);
            sync_dwm_dark_mode(self.dark);
        }

        let (tab_stepped, _) = self.tab_anim.step(dt);
        let (view_stepped, view_finished) = self.view_anim.step(dt);
        let (style_stepped, _) = self.split_style_anim.step(dt);
        let (pl_stepped, _) = self.playlist_anim.step(dt);
        if view_finished {
            self.sync_stereo_active();
        }
        let tab_anim_stepped = tab_stepped || view_stepped || style_stepped || pl_stepped;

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

    fn clear_drop_overlay(&mut self, window: &mut Window) {
        self.external_drag_count = None;
        self.external_drag_has_playlist = false;
        self.drop_blur_ready = false;
        self.drop_overlay_shown_at = None;
        self.drop_blur_gen = self.drop_blur_gen.wrapping_add(1);
        if let Some(old) = self.drop_blur_image.take() {
            let _ = window.drop_image(old);
        }
    }

    fn begin_drop_overlay_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.drop_blur_gen = self.drop_blur_gen.wrapping_add(1);
        let blur_gen = self.drop_blur_gen;
        self.drop_blur_ready = false;
        self.drop_overlay_shown_at = None;
        if let Some(old) = self.drop_blur_image.take() {
            let _ = window.drop_image(old);
        }
        cx.spawn_in(window, async move |weak, cx| {
            let captured = cx
                .background_executor()
                .spawn(async move {
                    crate::win_integration::capture_blurred_window_bgra().and_then(
                        |(w, h, bgra)| {
                            let rgba = image::RgbaImage::from_raw(w, h, bgra)?;
                            Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
                        },
                    )
                })
                .await;
            let _ = weak.update_in(cx, |this, win, cx| {
                if this.drop_blur_gen != blur_gen || this.external_drag_count.is_none() {
                    if let Some(stale) = captured {
                        let _ = win.drop_image(stale);
                    }
                    return;
                }
                this.drop_blur_image = captured;
                this.drop_blur_ready = true;
                this.drop_overlay_shown_at = Some(Instant::now());
                this.ensure_raf(win, cx);
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for LinvernoApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !cx.has_active_drag()
            && (self.external_drag_count.is_some() || self.drop_blur_image.is_some())
        {
            self.clear_drop_overlay(window);
        }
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

        if self.spec_snapshot_dirty {
            self.spec_snapshot_cache = Arc::new(self.spectrum.clone());
            self.spec_snapshot_dirty = false;
        }
        let spec_arc = Arc::clone(&self.spec_snapshot_cache);
        let lang = self.lang;
        let is_settled = self.spectrum.settled
            && (self.page != Page::Analyzer
                || !self.analyzer_view.shows_stereo()
                || self.stereo.settled)
            && !self.view_anim.is_active()
            && !self.split_style_anim.is_active()
            && !self.playlist_anim.is_active();

        let drop_overlay_count = if cx.has_active_drag() && self.drop_blur_ready {
            self.external_drag_count
        } else {
            None
        };
        let drop_overlay_has_pl = self.external_drag_has_playlist;

        div()
            .id("linverno-app-root")
            .relative()
            .size_full()
            .bg(pal.bg)
            .font(ui_font())
            .on_drag_move::<ExternalPaths>(cx.listener(
                |this, ev: &DragMoveEvent<ExternalPaths>, win, cx| {
                    let paths = ev.drag(cx).paths();
                    let count = paths.len().max(1);
                    let has_pl = paths.iter().any(|p| crate::tags::is_playlist_file(p));
                    if this.external_drag_count.is_none() {
                        this.external_drag_count = Some(count);
                        this.external_drag_has_playlist = has_pl;
                        this.begin_drop_overlay_capture(win, cx);
                    } else if this.external_drag_count != Some(count)
                        || this.external_drag_has_playlist != has_pl
                    {
                        this.external_drag_count = Some(count);
                        this.external_drag_has_playlist = has_pl;
                        cx.notify();
                    }
                },
            ))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, win, cx| {
                this.clear_drop_overlay(win);
                let list = paths.paths().to_vec();
                this.import_paths_async(list, true, false, win, cx);
            }))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .child(render_window_bg_bars(Arc::clone(&spec_arc), pal)),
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
                                this.cancel_waveform_scrub(cx);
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
                    .child(self.render_title_bar(pal, window, cx))
                    .child(self.render_header(pal, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.0))
                            .w_full()
                            .flex()
                            .flex_col()
                            .opacity(if self.tab_anim.is_active() {
                                let t = (self.tab_anim.elapsed() / 0.18).clamp(0.0, 1.0);
                                0.22 + 0.78 * ease_out_quart(t)
                            } else {
                                1.0
                            })
                            .child(match self.page {
                                Page::Analyzer => self
                                    .render_analyzer_page(spec_arc, pal, window, cx)
                                    .into_any_element(),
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
                                        Page::Analyzer => lang.pick(
                                            "SPACE PLAY  ·  ←/→ SEEK  ·  CTRL+←/→ TRACK  ·  M MUTE",
                                            "SPACE 播放  ·  ←/→ 快进退  ·  CTRL+←/→ 切歌  ·  M 静音",
                                        ),
                                        Page::Library => lang.pick(
                                            "↑/↓ SELECT  ·  ENTER PLAY  ·  DEL REMOVE  ·  CTRL+F SEARCH",
                                            "↑/↓ 选择  ·  ENTER 播放  ·  DEL 移除  ·  CTRL+F 搜索",
                                        ),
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
                                                    .w(px(306.0))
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
                                                            .when(lang == Lang::En, |d| {
                                                                d.font_family(
                                                                    crate::fonts::FONT_MONO,
                                                                )
                                                            })
                                                            .text_size(px(if lang == Lang::En {
                                                                10.0
                                                            } else {
                                                                11.0
                                                            }))
                                                            .font_weight(FontWeight::BOLD)
                                                            .text_color(pal.muted)
                                                            .child(lang.pick(
                                                                "KEYBOARD SHORTCUTS",
                                                                "键盘快捷键",
                                                            )),
                                                    )
                                                    .child(row(
                                                        "SPACE",
                                                        lang.pick("Play / Pause", "播放 / 暂停"),
                                                    ))
                                                    .child(row(
                                                        "← / →",
                                                        lang.pick("Seek ±5 s", "快退 / 快进 5 秒"),
                                                    ))
                                                    .child(row(
                                                        "CTRL + ←/→",
                                                        lang.pick(
                                                            "Previous / Next track",
                                                            "上一曲 / 下一曲",
                                                        ),
                                                    ))
                                                    .child(row(
                                                        "↑ / ↓  (CTRL)",
                                                        lang.pick("Volume ±5%", "音量 ±5%"),
                                                    ))
                                                    .child(row(
                                                        "M",
                                                        lang.pick(
                                                            "Mute / Unmute",
                                                            "静音 / 取消静音",
                                                        ),
                                                    ))
                                                    .child(row(
                                                        "1 / 2",
                                                        lang.pick(
                                                            "Analyzer / Library",
                                                            "切换分析仪 / 曲库",
                                                        ),
                                                    ))
                                                    .child(row(
                                                        "CTRL + F",
                                                        lang.pick("Search Library", "搜索曲库"),
                                                    ))
                                                    .child(row(
                                                        "CTRL + L",
                                                        lang.pick(
                                                            "Locate Playing Track",
                                                            "定位当前播放曲目",
                                                        ),
                                                    ))
                                                    .child(row(
                                                        "CTRL + SHIFT + O",
                                                        lang.pick(
                                                            "New Library from Playlist",
                                                            "从播放列表新建曲库",
                                                        ),
                                                    ))
                                                    .child(row(
                                                        "CTRL + S",
                                                        lang.pick(
                                                            "Export Library as Playlist",
                                                            "导出曲库为播放列表",
                                                        ),
                                                    ))
                                                    .child(row(
                                                        "I",
                                                        lang.pick("Track Information", "曲目信息"),
                                                    ))
                                                    .child(row(
                                                        "T",
                                                        lang.pick(
                                                            "Toggle Dark / Light",
                                                            "切换深色 / 浅色主题",
                                                        ),
                                                    ))
                                                    .child(row(
                                                        "R",
                                                        lang.pick(
                                                            "Cycle Spectrum Range",
                                                            "切换频谱量程",
                                                        ),
                                                    ))
                                                    .child(row(
                                                        "V",
                                                        lang.pick(
                                                            "Cycle SPLIT / SPEC / LUFS",
                                                            "切换 SPLIT / SPEC / LUFS",
                                                        ),
                                                    ))
                                                    .child(row(
                                                        "F",
                                                        lang.pick(
                                                            "Toggle SPLIT Bars / FFT",
                                                            "切换 SPLIT Bars / FFT",
                                                        ),
                                                    ))
                                                    .child(row(
                                                        "N",
                                                        lang.pick(
                                                            "Toggle Loudness Norm",
                                                            "开关响度归一化",
                                                        ),
                                                    ))
                                            }),
                                    ),
                            )
                            .child(lang.format_footer_status(
                                self.snap.is_playing,
                                self.fps_cap,
                                is_settled,
                            )),
                    ),
            )
            .when_some(
                self.track_info_seq
                    .and_then(|s| self.track_by_seq(s).cloned()),
                |this, entry| this.child(self.render_track_info_modal(&entry, pal, cx)),
            )
            .when_some(self.cover_lightbox.clone(), |this, lb| {
                this.child(self.render_cover_lightbox_modal(&lb, pal, cx))
            })
            .when_some(drop_overlay_count, |this, count| {
                let d = pal_darkness(pal);
                let pl_name = self.active_playlist_display_name();
                let title = if drop_overlay_has_pl {
                    lang.pick("Drop Audio or Playlists to Import", "松开以导入音频或播放列表")
                } else {
                    lang.pick("Drop Audio Files or Folders", "松开以添加音频文件或文件夹")
                };
                let subtitle = match lang {
                    Lang::En if count == 1 => format!("1 item ready · {pl_name}"),
                    Lang::En => format!("{count} items ready · {pl_name}"),
                    Lang::Zh => format!("{count} 个项目已就绪 · 添加至「{pl_name}」"),
                };
                let fade_t = self
                    .drop_overlay_shown_at
                    .map(|t| (t.elapsed().as_secs_f32() / 0.14).clamp(0.0, 1.0))
                    .unwrap_or(1.0);
                let u = 1.0 - fade_t;
                let fade = 1.0 - u * u * u;
                let blur_img = self.drop_blur_image.clone();
                let veil_alpha = if blur_img.is_some() {
                    lerp_f32(0.24, 0.30, d)
                } else {
                    lerp_f32(0.62, 0.68, d)
                };
                let sh = cool_shadow_base(d);
                let hi = ice_highlight_base(d);
                let rim_tint = mix_col(hi, pal.accent, lerp_f32(0.18, 0.38, d));
                // Borderless floating frosted-glass sheet shadows: deep elevated cast + soft
                // grounding contact + delicate inset icy bevel (zero hard 1px border seam).
                let card_shadows = vec![
                    BoxShadow::new(px(0.0), px(22.0), sh.alpha(lerp_f32(0.22, 0.66, d)))
                        .blur_radius(px(46.0))
                        .spread_radius(px(-8.0)),
                    BoxShadow::new(px(0.0), px(6.0), sh.alpha(lerp_f32(0.12, 0.44, d)))
                        .blur_radius(px(16.0))
                        .spread_radius(px(-2.0)),
                    BoxShadow::new(px(0.0), px(0.0), pal.accent.alpha(lerp_f32(0.09, 0.16, d)))
                        .blur_radius(px(26.0))
                        .spread_radius(px(-6.0)),
                    BoxShadow::new(px(0.0), px(1.0), hi.alpha(lerp_f32(0.92, 0.24, d)))
                        .blur_radius(px(1.5))
                        .inset(),
                    BoxShadow::new(px(0.0), px(-1.0), sh.alpha(lerp_f32(0.08, 0.36, d)))
                        .blur_radius(px(1.5))
                        .inset(),
                    BoxShadow::new(px(0.0), px(0.0), rim_tint.alpha(lerp_f32(0.38, 0.22, d)))
                        .blur_radius(px(1.5))
                        .inset(),
                ];
                let badge_shadows = vec![
                    BoxShadow::new(px(0.0), px(1.0), hi.alpha(lerp_f32(0.75, 0.20, d)))
                        .blur_radius(px(1.5))
                        .inset(),
                    BoxShadow::new(px(0.0), px(0.0), pal.accent.alpha(lerp_f32(0.24, 0.34, d)))
                        .blur_radius(px(2.0))
                        .inset(),
                ];

                this.child(
                    div()
                        .absolute()
                        .inset_0()
                        .overflow_hidden()
                        .opacity(fade)
                        .bg(pal.bg)
                        .flex()
                        .items_center()
                        .justify_center()
                        .when_some(blur_img, |layer, img_arc| {
                            layer.child(
                                img(ImageSource::Render(img_arc))
                                    .absolute()
                                    .inset(px(-2.0))
                                    .object_fit(ObjectFit::Fill),
                            )
                        })
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .bg(pal.bg.alpha(veil_alpha)),
                        )
                        .child(
                            v_flex()
                                .relative()
                                .w(px(384.0))
                                .px(px(30.0))
                                .py(px(26.0))
                                .gap(px(10.0))
                                .items_center()
                                .rounded(px(14.0))
                                .bg(glacial_card_bg(pal, lerp_f32(0.92, 0.90, d)))
                                .shadow(card_shadows)
                                .child(
                                    div()
                                        .size(px(48.0))
                                        .rounded(px(24.0))
                                        .bg(pal.accent_soft)
                                        .shadow(badge_shadows)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            Icon::new(if drop_overlay_has_pl {
                                                IconName::ListMusic
                                            } else {
                                                IconName::FolderPlus
                                            })
                                            .size(px(22.0))
                                            .text_color(pal.accent),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(15.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(pal.text)
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(pal.muted)
                                        .child(subtitle),
                                )
                                .child(
                                    div()
                                        .pt(px(2.0))
                                        .font_family(FONT_MONO)
                                        .text_size(px(10.0))
                                        .text_color(pal.accent_dim)
                                        .child(
                                            "FLAC · WAV · DSD · OPUS · M4A · MP3 · OGG · M3U8 · CUE",
                                        ),
                                ),
                        ),
                )
            })
            .when_some(theme_overlay, |this, overlay| this.child(overlay))
    }
}

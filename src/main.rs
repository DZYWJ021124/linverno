#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod capture;
mod fonts;
mod library;
mod shuffle;
mod spectrum;
mod storage;
mod tags;
mod theme;
mod transition;
mod ui;
mod waveform;
mod win_integration;

use std::cell::Cell;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::slider::{SliderEvent, SliderState};
use gpui_kit::component::{TitleBar, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::audio::engine::slider_to_db;
use crate::audio::{AudioDeviceInfo, AudioEngine, AudioSnapshot, DsdMode, NormSource};
use crate::fonts::{FONT_UI, register_bundled_fonts};
use crate::library::{SortMode, TrackEntry, collect_track_metas, track_key};
use crate::shuffle::ShuffleRng;
use crate::spectrum::{SpectrumState, render_window_bg_bars};
use crate::storage::{
    AppSettings, load_library, load_settings, save_library, save_settings, save_settings_async,
};
use crate::tags::{TrackMeta, read_cover_art, read_cover_art_hires};
use crate::theme::{Palette, apply_gpui_palette, apply_gpui_theme};
use crate::transition::{ThemeTransition, render_theme_transition_overlay};
use crate::win_integration::{
    IpcEvent, MediaKeyCommand, SingleInstanceGuard, SmtcBridge, is_window_rect_visible,
    restore_and_focus_window, try_acquire_single_instance,
};

#[derive(Clone)]
pub(crate) struct CoverLightbox {
    pub(crate) image: Option<Arc<RenderImage>>,
    pub(crate) orig_dims: Option<(u32, u32)>,
    pub(crate) title: String,
    pub(crate) subtitle: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Page {
    Analyzer,
    Library,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlayOrder {
    Order,
    RepeatAll,
    Shuffle,
    AlbumOrder,
    RepeatOne,
}

impl PlayOrder {
    pub(crate) const ALL: [Self; 5] = [
        Self::Order,
        Self::RepeatAll,
        Self::Shuffle,
        Self::AlbumOrder,
        Self::RepeatOne,
    ];

    fn from_idx(i: u8) -> Self {
        match i {
            1 => Self::Shuffle,
            2 => Self::AlbumOrder,
            3 => Self::RepeatOne,
            4 => Self::RepeatAll,
            _ => Self::Order,
        }
    }

    fn to_idx(self) -> u8 {
        match self {
            Self::Order => 0,
            Self::Shuffle => 1,
            Self::AlbumOrder => 2,
            Self::RepeatOne => 3,
            Self::RepeatAll => 4,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Order => "Order",
            Self::RepeatAll => "Repeat All",
            Self::Shuffle => "Shuffle",
            Self::AlbumOrder => "Alb Order",
            Self::RepeatOne => "Repeat 1",
        }
    }

    pub(crate) fn menu_title(self) -> &'static str {
        match self {
            Self::Order => "Order",
            Self::RepeatAll => "Repeat All",
            Self::Shuffle => "Shuffle",
            Self::AlbumOrder => "Album Order",
            Self::RepeatOne => "Repeat One",
        }
    }

    pub(crate) fn menu_desc(self) -> &'static str {
        match self {
            Self::Order => "Sequential · Stop at end",
            Self::RepeatAll => "Loop entire playlist",
            Self::Shuffle => "True random Fisher-Yates",
            Self::AlbumOrder => "Play current album tracks",
            Self::RepeatOne => "Loop current track",
        }
    }
}

pub(crate) struct LinvernoApp {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) engine: AudioEngine,
    pub(crate) snap: AudioSnapshot,
    pub(crate) devices: Vec<AudioDeviceInfo>,
    pub(crate) selected_device_id: Option<String>,
    last_ended_gen: u64,
    last_gapless_gen: u64,
    pub(crate) preloaded_for_seq: Option<usize>,

    // Preferences
    pub(crate) dark: bool,
    pub(crate) page: Page,
    pub(crate) order: PlayOrder,
    pub(crate) exclusive: bool,
    pub(crate) dsd_mode: DsdMode,
    pub(crate) norm_on: bool,
    pub(crate) norm_album_mode: bool,
    pub(crate) norm_target_lufs: f64,
    pub(crate) av_sync_offset_ms: i32,
    pub(crate) fps_cap: u32,
    pub(crate) volume_pct: f32,
    pub(crate) muted_prev_vol: Option<f32>,
    pub(crate) last_dir: Option<PathBuf>,
    pub(crate) no_save: bool,

    // Persisted window geometry snapshot (updated on bounds changes & close)
    win_x: Option<f32>,
    win_y: Option<f32>,
    win_w: Option<f32>,
    win_h: Option<f32>,
    win_maximized: bool,

    // Widgets
    pub(crate) vol_slider: Entity<SliderState>,
    pub(crate) search_input: Entity<InputState>,
    pub(crate) search_query: String,
    pub(crate) lib_scroll: UniformListScrollHandle,

    // Library & playback state
    pub(crate) tracks: Vec<TrackEntry>,
    pub(crate) visible_entries_cache: Rc<Vec<TrackEntry>>,
    visible_cache_dirty: bool,
    pub(crate) next_seq: usize,
    pub(crate) sort_mode: SortMode,
    pub(crate) current_seq: Option<usize>,
    pub(crate) selected_seq: Option<usize>,
    pub(crate) selected_seqs: HashSet<usize>,
    pub(crate) selection_anchor: Option<usize>,
    pub(crate) cover_image: Option<Arc<RenderImage>>,
    cover_png: Option<Vec<u8>>,
    cover_gen: u64,
    pub(crate) cover_lightbox: Option<CoverLightbox>,
    cover_lightbox_gen: u64,
    pub(crate) status_hint: Option<String>,
    pub(crate) up_next: VecDeque<usize>,
    pub(crate) clear_confirm_until: Option<Instant>,
    pub(crate) track_info_seq: Option<usize>,

    // Interactive waveform hover/scrub + overflowing long-title marquee
    pub(crate) wave_hover_ratio: Option<f32>,
    pub(crate) wave_scrubbing: bool,
    pub(crate) title_marquee_secs: f32,
    pub(crate) title_hovered: bool,
    pub(crate) title_overflow: Rc<Cell<bool>>,

    // Spectrum & on-demand RAF loop
    pub(crate) spectrum: SpectrumState,
    pub(crate) wave_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    theme_anim: Option<ThemeTransition>,
    pub(crate) tab_slide_pos: f32, // 0.0 = Analyzer, 1.0 = Library
    tab_anim_from: f32,
    tab_anim_to: f32,
    tab_anim_elapsed: f32,
    tab_anim_active: bool,
    raf_running: bool,
    last_frame: Instant,
    pub(crate) fps_budget_ms: f32,
    last_paint: Instant,
    last_pos_save: Instant,
    shuffle_rng: ShuffleRng,
    shuffle_deck: Vec<usize>,
    shuffle_pos: usize,
    synthetic_size_pending: u8,
    was_hidden: bool,

    // Windows OS integration (SMTC media keys + Single-Instance Named Pipe IPC)
    smtc: SmtcBridge,
    ipc_guard: Option<SingleInstanceGuard>,
    device_lost_poll: Option<Arc<std::sync::atomic::AtomicBool>>,
    _subscriptions: Vec<Subscription>,
}

impl LinvernoApp {
    #[allow(clippy::too_many_arguments)]
    fn new(
        cli_add: Vec<PathBuf>,
        cli_play: bool,
        cli_light: bool,
        cli_norm: bool,
        cli_fps: Option<u32>,
        cli_vol: Option<f32>,
        no_save: bool,
        ipc_guard: Option<SingleInstanceGuard>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut settings = if no_save {
            AppSettings::default()
        } else {
            load_settings()
        };
        if cli_light {
            settings.dark = false;
        }
        if cli_norm {
            settings.norm_on = true;
        }
        if let Some(f) = cli_fps {
            settings.fps_cap = f;
        }
        if let Some(v) = cli_vol {
            settings.volume_pct = v.clamp(0.0, 100.0);
        }

        let dsd_mode = DsdMode::from_str(&settings.dsd_mode);
        let engine = AudioEngine::new(
            settings.volume_pct,
            settings.exclusive,
            dsd_mode,
            settings.device_id.clone(),
            settings.norm_on,
            settings.norm_target_lufs,
            settings.av_sync_offset_ms,
            no_save,
        );
        let devices = engine.devices();

        let vol_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(100.0)
                .step(1.0)
                .default_value(settings.volume_pct)
        });

        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Search tracks..."));

        let sub_vol = cx.subscribe(&vol_slider, |this, _, event: &SliderEvent, cx| {
            if let SliderEvent::Change(val) = event {
                this.volume_pct = val.end().clamp(0.0, 100.0);
                this.engine.set_volume_pct(this.volume_pct);
                this.persist_settings();
                cx.notify();
            }
        });

        let sub_search = cx.subscribe(&search_input, |this, state, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.search_query = state.read(cx).value().to_string();
                this.mark_library_dirty();
                cx.notify();
            }
        });

        let sub_bounds = cx.observe_window_bounds(window, |this, win, _cx| {
            this.record_window_bounds(win);
            if this.synthetic_size_pending > 0 {
                this.synthetic_size_pending -= 1;
                return;
            }
            let posted = capture::post_swapchain_sync(this.dark, false);
            this.synthetic_size_pending = this.synthetic_size_pending.saturating_add(posted);
        });

        let sub_visibility = cx.observe_window_visibility(window, |this, vis, win, cx| match vis {
            WindowVisibility::Hidden => {
                this.was_hidden = true;
                this.engine.set_fft_active(false);
            }
            WindowVisibility::Visible => {
                this.engine.set_fft_active(true);
                if this.was_hidden {
                    this.was_hidden = false;
                    this.schedule_swapchain_resync(40, true, win, cx);
                }
                this.ensure_raf(win, cx);
            }
        });

        let sub_appearance = cx.observe_window_appearance(window, |this, win, cx| {
            this.schedule_swapchain_resync(60, true, win, cx);
        });

        let sub_display = cx.observe_window_display(window, |this, win, cx| {
            this.schedule_swapchain_resync(50, true, win, cx);
        });

        let sub_activation = cx.observe_window_activation(window, |this, win, _cx| {
            if win.is_window_active() {
                let posted = capture::post_swapchain_sync(this.dark, false);
                this.synthetic_size_pending = this.synthetic_size_pending.saturating_add(posted);
            }
        });

        let mut tracks = Vec::new();
        let mut seen = HashSet::new();
        let mut next_seq = 0_usize;

        if !no_save {
            for meta in load_library() {
                let key = track_key(&meta);
                if seen.insert(key) {
                    tracks.push(TrackEntry::new(next_seq, meta));
                    next_seq += 1;
                }
            }
        }

        // Import any CLI --add / positional paths (supports audio files, folders, .m3u8, .cue)
        let mut first_cli_seq = None;
        if !cli_add.is_empty() {
            let (added, _) = collect_track_metas(&cli_add, &mut seen);
            for meta in added {
                let seq = next_seq;
                if first_cli_seq.is_none() {
                    first_cli_seq = Some(seq);
                }
                tracks.push(TrackEntry::new(seq, meta));
                next_seq += 1;
            }
        }

        let restore_key = settings.last_track_key.clone();
        let restore_pos = settings.last_pos_secs.max(0.0);

        let now = Instant::now();
        let mut app = Self {
            focus_handle: cx.focus_handle(),
            engine,
            snap: AudioSnapshot::default(),
            devices,
            selected_device_id: settings.device_id,
            last_ended_gen: 0,
            last_gapless_gen: 0,
            preloaded_for_seq: None,
            dark: settings.dark,
            page: Page::Analyzer,
            order: PlayOrder::from_idx(settings.order_idx),
            exclusive: settings.exclusive,
            dsd_mode,
            norm_on: settings.norm_on,
            norm_album_mode: settings.norm_album_mode,
            norm_target_lufs: settings.norm_target_lufs,
            av_sync_offset_ms: settings.av_sync_offset_ms,
            fps_cap: settings.fps_cap,
            volume_pct: settings.volume_pct,
            muted_prev_vol: None,
            last_dir: settings.last_dir,
            no_save,
            win_x: settings.win_x,
            win_y: settings.win_y,
            win_w: settings.win_w,
            win_h: settings.win_h,
            win_maximized: settings.win_maximized,
            vol_slider,
            search_input,
            search_query: String::new(),
            lib_scroll: UniformListScrollHandle::new(),
            tracks,
            visible_entries_cache: Rc::new(Vec::new()),
            visible_cache_dirty: true,
            next_seq,
            sort_mode: SortMode::from_idx(settings.sort_idx),
            current_seq: None,
            selected_seq: None,
            selected_seqs: HashSet::new(),
            selection_anchor: None,
            cover_image: None,
            cover_png: None,
            cover_gen: 0,
            cover_lightbox: None,
            cover_lightbox_gen: 0,
            status_hint: None,
            up_next: VecDeque::new(),
            clear_confirm_until: None,
            track_info_seq: None,
            wave_hover_ratio: None,
            wave_scrubbing: false,
            title_marquee_secs: 0.0,
            title_hovered: false,
            title_overflow: Rc::new(Cell::new(false)),
            spectrum: SpectrumState::new(settings.db_floor),
            wave_bounds: Rc::new(Cell::new(None)),
            theme_anim: None,
            tab_slide_pos: 0.0,
            tab_anim_from: 0.0,
            tab_anim_to: 0.0,
            tab_anim_elapsed: 0.0,
            tab_anim_active: false,
            raf_running: false,
            last_frame: now,
            fps_budget_ms: 0.0,
            last_paint: now,
            last_pos_save: now,
            shuffle_rng: ShuffleRng::from_os_entropy(),
            shuffle_deck: Vec::new(),
            shuffle_pos: 0,
            synthetic_size_pending: 0,
            was_hidden: false,
            smtc: SmtcBridge::new(),
            ipc_guard,
            device_lost_poll: None,
            _subscriptions: vec![
                sub_vol,
                sub_search,
                sub_bounds,
                sub_visibility,
                sub_appearance,
                sub_display,
                sub_activation,
            ],
        };

        capture::sync_dwm_dark_mode(app.dark);

        // Persist exact final window bounds + playback position synchronously right when window closes
        let weak_close = cx.entity().downgrade();
        window.on_window_should_close(cx, move |win, app_cx| {
            let _ = weak_close.update(app_cx, |this, _cx| {
                this.record_window_bounds(win);
                this.snap = this.engine.snapshot();
                this.persist_settings_sync();
            });
            true
        });

        // Start playback from CLI or restore last active track & position (paused)
        if cli_play && !app.tracks.is_empty() {
            let start_seq = first_cli_seq.unwrap_or(app.tracks[0].seq);
            app.play_seq_at(start_seq, true, 0.0, window, cx);
        } else if !no_save {
            if let Some(ref key) = restore_key {
                if let Some(seq) = app
                    .tracks
                    .iter()
                    .find(|t| &t.path_key == key)
                    .map(|t| t.seq)
                {
                    app.play_seq_at(seq, false, restore_pos as f64, window, cx);
                }
            }
        }

        // Start lightweight background pump for Windows SMTC media keys & Single-Instance IPC
        // (stays 0.0% CPU and zero repaints while idle; wakes UI immediately on real OS events!)
        app.start_os_event_pump(window, cx);

        // Verify persisted library file availability asynchronously (never blocks cold startup
        // and never silently deletes tracks from temporarily disconnected external drives).
        app.start_async_availability_check(cx);

        window.focus(&app.focus_handle, cx);
        app
    }

    fn start_async_availability_check(&self, cx: &mut Context<Self>) {
        if self.tracks.is_empty() {
            return;
        }
        let paths: Vec<(usize, PathBuf)> = self
            .tracks
            .iter()
            .map(|t| (t.seq, t.meta.path.clone()))
            .collect();
        cx.spawn(async move |weak, cx| {
            let missing: HashSet<usize> = cx
                .background_executor()
                .spawn(async move {
                    paths
                        .into_iter()
                        .filter_map(|(seq, p)| if p.exists() { None } else { Some(seq) })
                        .collect()
                })
                .await;
            if missing.is_empty() {
                return;
            }
            let _ = weak.update(cx, |this, cx| {
                for t in &mut this.tracks {
                    if missing.contains(&t.seq) {
                        t.offline = true;
                    }
                }
                this.mark_library_dirty();
                cx.notify();
            });
        })
        .detach();
    }

    fn record_window_bounds(&mut self, window: &Window) {
        match window.window_bounds() {
            WindowBounds::Windowed(b) => {
                self.win_maximized = false;
                self.win_x = Some(f32::from(b.origin.x));
                self.win_y = Some(f32::from(b.origin.y));
                self.win_w = Some(f32::from(b.size.width));
                self.win_h = Some(f32::from(b.size.height));
            }
            WindowBounds::Maximized(b) | WindowBounds::Fullscreen(b) => {
                self.win_maximized = true;
                let w = f32::from(b.size.width);
                let h = f32::from(b.size.height);
                if w >= 600.0 && h >= 420.0 {
                    self.win_x = Some(f32::from(b.origin.x));
                    self.win_y = Some(f32::from(b.origin.y));
                    self.win_w = Some(w);
                    self.win_h = Some(h);
                }
            }
        }
    }

    fn start_os_event_pump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let smtc_wake = self.smtc.wake_flag.clone();
        let ipc_wake = self.ipc_guard.as_ref().map(|g| g.wake_flag.clone());
        let device_lost_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let lost_bg = device_lost_flag.clone();
        self.device_lost_poll = Some(device_lost_flag);

        cx.spawn_in(window, async move |weak, cx| {
            // Brief startup delay so GPUI's native Win32 HWND is visible before SMTC attaches
            cx.background_executor()
                .timer(Duration::from_millis(160))
                .await;
            let _ = weak.update_in(cx, |this, _win, _cx| {
                this.smtc.try_attach();
                this.sync_smtc();
            });

            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(140))
                    .await;
                let has_smtc = smtc_wake.swap(false, std::sync::atomic::Ordering::AcqRel);
                let has_ipc = ipc_wake
                    .as_ref()
                    .map(|f| f.swap(false, std::sync::atomic::Ordering::AcqRel))
                    .unwrap_or(false);
                let watch_lost = lost_bg.load(std::sync::atomic::Ordering::Relaxed);
                // Strictly ZERO UI-thread wakeups while idle (0.00% CPU!)
                if !has_smtc && !has_ipc && !watch_lost {
                    continue;
                }
                let alive = weak.update_in(cx, |this, win, cx| {
                    this.drain_os_events(win, cx);
                    if this.snap.device_lost {
                        let fresh = this.engine.snapshot();
                        if !fresh.device_lost || fresh.is_playing {
                            this.snap = fresh;
                            this.devices = this.engine.devices();
                            if let Some(ref f) = this.device_lost_poll {
                                f.store(this.snap.device_lost, std::sync::atomic::Ordering::Relaxed);
                            }
                            this.ensure_raf(win, cx);
                            cx.notify();
                        }
                    } else if let Some(ref f) = this.device_lost_poll {
                        f.store(false, std::sync::atomic::Ordering::Relaxed);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn drain_os_events(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut media_cmds = Vec::new();
        while let Ok(cmd) = self.smtc.rx.try_recv() {
            media_cmds.push(cmd);
        }
        for cmd in media_cmds {
            match cmd {
                MediaKeyCommand::Play => {
                    if !self.snap.is_playing {
                        self.toggle_play(window, cx);
                    }
                }
                MediaKeyCommand::Pause => {
                    if self.snap.is_playing {
                        self.toggle_play(window, cx);
                    }
                }
                MediaKeyCommand::Stop => self.stop(window, cx),
                MediaKeyCommand::Next => self.step_track(1, window, cx),
                MediaKeyCommand::Previous => self.step_track(-1, window, cx),
            }
        }

        let mut ipc_events = Vec::new();
        if let Some(ref guard) = self.ipc_guard {
            while let Ok(ev) = guard.rx.try_recv() {
                ipc_events.push(ev);
            }
        }
        for ev in ipc_events {
            restore_and_focus_window();
            match ev {
                IpcEvent::Activate => {
                    cx.notify();
                }
                IpcEvent::OpenPaths(paths) => {
                    self.import_paths_async(paths, true, true, window, cx);
                }
            }
        }
    }

    fn sync_smtc(&mut self) {
        self.smtc
            .update_status(self.snap.is_loaded, self.snap.is_playing);
        if let Some(cur) = self.current_track() {
            let title = cur.meta.title.clone();
            let artist = cur.meta.artist.clone();
            let album = cur.meta.album.clone();
            let png = self.cover_png.clone();
            self.smtc
                .update_metadata(&title, &artist, &album, png.as_deref());
        } else {
            self.smtc.update_metadata("", "", "", None);
        }
    }

    fn schedule_swapchain_resync(
        &mut self,
        delay_ms: u64,
        force_recreate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(delay_ms))
                .await;
            let _ = weak.update_in(cx, |this, win, cx| {
                apply_gpui_theme(this.dark, Some(win), cx);
                let posted = capture::post_swapchain_sync(this.dark, force_recreate);
                this.synthetic_size_pending = this.synthetic_size_pending.saturating_add(posted);
                win.refresh();
                cx.notify();
            });
        })
        .detach();
    }

    fn build_settings_snapshot(&self) -> AppSettings {
        let last_track_key = self.current_track().map(|t| t.path_key.clone());
        AppSettings {
            dark: self.dark,
            volume_pct: self.volume_pct,
            db_floor: self.spectrum.db_floor,
            fps_cap: self.fps_cap,
            exclusive: self.exclusive,
            dsd_mode: self.dsd_mode.as_str().to_string(),
            norm_on: self.norm_on,
            norm_album_mode: self.norm_album_mode,
            norm_target_lufs: self.norm_target_lufs,
            av_sync_offset_ms: self.av_sync_offset_ms,
            order_idx: self.order.to_idx(),
            sort_idx: self.sort_mode.to_idx(),
            device_id: self.selected_device_id.clone(),
            last_dir: self.last_dir.clone(),
            win_x: self.win_x,
            win_y: self.win_y,
            win_w: self.win_w,
            win_h: self.win_h,
            win_maximized: self.win_maximized,
            last_track_key,
            last_pos_secs: self.snap.position_secs,
        }
    }

    pub(crate) fn persist_settings(&self) {
        if self.no_save {
            return;
        }
        save_settings_async(self.build_settings_snapshot());
    }

    pub(crate) fn persist_settings_sync(&self) {
        if self.no_save {
            return;
        }
        save_settings(&self.build_settings_snapshot());
    }

    pub(crate) fn persist_library(&self) {
        if self.no_save {
            return;
        }
        let metas: Vec<TrackMeta> = self.tracks.iter().map(|t| t.meta.clone()).collect();
        save_library(&metas);
    }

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

    pub(crate) fn queue_play_next(&mut self, seq: usize, cx: &mut Context<Self>) {
        if !self.tracks.iter().any(|t| t.seq == seq) {
            return;
        }
        self.up_next.retain(|&s| s != seq);
        self.up_next.push_front(seq);
        self.preloaded_for_seq = None;
        self.engine.clear_preload();
        if let Some(t) = self.tracks.iter().find(|t| t.seq == seq) {
            self.status_hint = Some(format!("Play next: {}", t.meta.title));
        }
        cx.notify();
    }

    pub(crate) fn queue_add_back(&mut self, seq: usize, cx: &mut Context<Self>) {
        if !self.tracks.iter().any(|t| t.seq == seq) {
            return;
        }
        self.up_next.push_back(seq);
        if self.up_next.len() == 1 {
            self.preloaded_for_seq = None;
            self.engine.clear_preload();
        }
        self.status_hint = Some(format!("Up Next: {} queued", self.up_next.len()));
        cx.notify();
    }

    pub(crate) fn clear_up_next(&mut self, cx: &mut Context<Self>) {
        self.up_next.clear();
        self.preloaded_for_seq = None;
        self.engine.clear_preload();
        self.status_hint = Some("Up Next queue cleared".into());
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

    pub(crate) fn reveal_in_explorer(&self, path: &std::path::Path) {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let arg = format!("/select,\"{}\"", path.display());
            let _ = std::process::Command::new("explorer.exe")
                .raw_arg(arg)
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
        }
    }

    pub(crate) fn current_track(&self) -> Option<&TrackEntry> {
        let seq = self.current_seq?;
        self.tracks.iter().find(|t| t.seq == seq)
    }

    pub(crate) fn mark_library_dirty(&mut self) {
        self.visible_cache_dirty = true;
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
        self.visible_entries_cache = Rc::new(rows);
        self.visible_cache_dirty = false;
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
        list
    }

    pub(crate) fn volume_db_text(&self) -> String {
        let db = slider_to_db(self.volume_pct);
        if !db.is_finite() {
            "-∞ dB".to_string()
        } else if db.abs() < 0.05 {
            "0.0 dB".to_string()
        } else {
            format!("{db:.1} dB")
        }
    }

    fn needs_animation(&self) -> bool {
        let marquee_active = self.page == Page::Analyzer
            && self.title_overflow.get()
            && (self.snap.is_playing || self.title_hovered);
        self.theme_anim.is_some()
            || self.tab_anim_active
            || self.snap.applied_gen < self.engine.pending_gen()
            || self.snap.is_playing
            || self.snap.rms > 1e-6
            || self.snap.wave_scanning
            || self.snap.norm_source == NormSource::Scanning
            || marquee_active
            || (!self.was_hidden && !self.spectrum.settled)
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
        }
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

    fn on_animation_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.raf_running = false;
        let now = Instant::now();
        let dt = now
            .duration_since(self.last_frame)
            .as_secs_f32()
            .clamp(0.001, 0.1);
        self.last_frame = now;

        self.drain_os_events(window, cx);

        let prev_wave_ver = self.snap.waveform_version;
        let prev_playing = self.snap.is_playing;
        self.snap = self.engine.snapshot();
        if let Some(ref f) = self.device_lost_poll {
            f.store(self.snap.device_lost, std::sync::atomic::Ordering::Relaxed);
        }

        if self.snap.is_playing != prev_playing {
            self.sync_smtc();
        }

        // Seamless gapless track advance (zero WASAPI reopen!)
        if self.snap.gapless_advanced_gen != self.last_gapless_gen {
            self.last_gapless_gen = self.snap.gapless_advanced_gen;
            if let Some(next_seq) = self.snap.gapless_seq {
                self.on_gapless_advanced(next_seq, cx);
            }
        }

        // Auto-advance on natural EOF (when track wasn't gaplessly chained, e.g. rate change in Exclusive or DSD)
        if self.snap.track_ended_gen != self.last_ended_gen {
            self.last_ended_gen = self.snap.track_ended_gen;
            self.on_track_ended(window, cx);
            return;
        }

        // Preload upcoming track ~3.5 seconds before EOF for sample-accurate gapless handoff
        if self.snap.is_playing
            && !self.snap.is_bit_perfect
            && self.snap.duration_secs > 4.0
            && self.preloaded_for_seq != self.current_seq
        {
            let rem = self.snap.duration_secs - self.snap.position_secs;
            if rem <= 3.5 && rem > 0.25 {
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

        // Advance long-title marquee smoothly while playing or hovering
        if self.page == Page::Analyzer
            && self.title_overflow.get()
            && (self.snap.is_playing || self.title_hovered)
        {
            self.title_marquee_secs += dt;
        } else if !self.title_hovered && !self.snap.is_playing {
            self.title_marquee_secs = 0.0;
        }

        // Periodically checkpoint playback position every 8 seconds during active playback
        if self.snap.is_playing && self.last_pos_save.elapsed() >= Duration::from_secs(8) {
            self.last_pos_save = now;
            self.persist_settings();
        }

        let has_content = self.snap.is_loaded || self.current_seq.is_some();
        if !self.was_hidden {
            self.spectrum.step(
                dt,
                self.snap.is_playing,
                has_content,
                &self.snap.bands_db,
                self.snap.rms,
                self.snap.clipped,
            );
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
            self.tab_slide_pos = self.tab_anim_from + (self.tab_anim_to - self.tab_anim_from) * eased;
            if raw >= 1.0 {
                self.tab_slide_pos = self.tab_anim_to;
                self.tab_anim_active = false;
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
    fn peek_next_seq_for_gapless(&mut self) -> Option<usize> {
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
        let list: Vec<(usize, String)> = self
            .filtered_sorted_tracks()
            .into_iter()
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
            let visible: Vec<usize> = self
                .filtered_sorted_tracks()
                .into_iter()
                .map(|t| t.seq)
                .collect();
            self.rebuild_shuffle_deck(&visible, self.current_seq, None);
        }
        self.persist_settings();
        cx.notify();
    }

    fn on_gapless_advanced(&mut self, next_seq: usize, cx: &mut Context<Self>) {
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
        self.spawn_cover_load(track.meta.path.clone(), cx);
        self.sync_smtc();
        self.persist_settings();
        cx.notify();
    }

    fn on_track_ended(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        let list: Vec<(usize, String)> = self
            .filtered_sorted_tracks()
            .into_iter()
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

    fn play_seq_at(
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
            let visible: Vec<usize> = self
                .filtered_sorted_tracks()
                .into_iter()
                .map(|t| t.seq)
                .collect();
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
        self.status_hint = Some("Scanning audio files...".into());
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
                        let (added, skipped) = metas;
                        let added_count = added.len();
                        let mut first_new_seq = None;
                        for meta in added {
                            let seq = this.next_seq;
                            if first_new_seq.is_none() {
                                first_new_seq = Some(seq);
                            }
                            this.tracks.push(TrackEntry::new(seq, meta));
                            this.next_seq += 1;
                        }
                        this.mark_library_dirty();
                        this.persist_library();
                        this.status_hint = Some(if skipped > 0 {
                            format!("+{added_count} added · {skipped} skipped")
                        } else {
                            format!("+{added_count} added")
                        });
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
        let win_handle = window.window_handle();
        cx.spawn(async move |weak, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move {
                    let mut dlg = rfd::FileDialog::new()
                        .add_filter(
                            "Audio & Playlists",
                            &[
                                "flac", "wav", "mp3", "m4a", "alac", "aac", "ogg", "aiff", "aif",
                                "dsf", "dff", "m3u", "m3u8", "cue",
                            ],
                        )
                        .add_filter("Playlists & CUE", &["m3u", "m3u8", "cue"]);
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

    fn move_library_selection(
        &mut self,
        delta: isize,
        extend: bool,
        jump_edge: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let visible: Vec<usize> = self
            .filtered_sorted_tracks()
            .into_iter()
            .map(|t| t.seq)
            .collect();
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

        let visible_before: Vec<usize> = self
            .filtered_sorted_tracks()
            .into_iter()
            .map(|t| t.seq)
            .collect();
        let first_idx = visible_before
            .iter()
            .position(|s| to_remove.contains(s))
            .unwrap_or(0);

        if let Some(cur) = self.current_seq {
            if to_remove.contains(&cur) {
                self.stop(window, cx);
                self.current_seq = None;
                self.cover_image = None;
                self.cover_png = None;
                self.sync_smtc();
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

        let visible_after: Vec<usize> = self
            .filtered_sorted_tracks()
            .into_iter()
            .map(|t| t.seq)
            .collect();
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
            self.status_hint = Some(format!("-{removed_count} removed"));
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
                self.stop(window, cx);
                self.current_seq = None;
                self.cover_image = None;
                self.cover_png = None;
                self.cover_lightbox = None;
                self.sync_smtc();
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
        self.status_hint = Some(format!("-{count} offline cleaned"));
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
        self.stop(window, cx);
        self.tracks.clear();
        self.mark_library_dirty();
        self.up_next.clear();
        self.clear_confirm_until = None;
        self.track_info_seq = None;
        self.current_seq = None;
        self.selected_seq = None;
        self.selected_seqs.clear();
        self.selection_anchor = None;
        self.cover_image = None;
        self.cover_png = None;
        self.status_hint = None;
        self.sync_smtc();
        self.persist_library();
        window.focus(&self.focus_handle, cx);
        cx.notify();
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

    fn on_capture_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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

    fn on_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.search_input.focus_handle(cx).is_focused(window) {
            return;
        }
        let key = ev.keystroke.key.as_str();
        let mods = ev.keystroke.modifiers;
        let ctrl = mods.control || mods.platform;
        let shift = mods.shift;
        let alt = mods.alt;

        // Global Esc: close Cover Lightbox or Track Info modal first
        if key == "escape" && !ctrl && !alt {
            if self.cover_lightbox.is_some() {
                self.close_cover_lightbox(cx);
                return;
            }
            if self.track_info_seq.is_some() {
                self.track_info_seq = None;
                cx.notify();
                return;
            }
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
                let visible: Vec<usize> = self
                    .filtered_sorted_tracks()
                    .into_iter()
                    .map(|t| t.seq)
                    .collect();
                self.selected_seqs.clear();
                for &s in &visible {
                    self.selected_seqs.insert(s);
                }
                if self.selected_seq.is_none() {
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
                            self.play_seq(seq, true, window, cx);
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
                    let target = (self.snap.position_secs - 5.0).max(0.0) as f64;
                    self.engine.seek(target);
                    self.snap.position_secs = target as f32;
                    self.preloaded_for_seq = None;
                    cx.notify();
                }
            }
            "right" => {
                if self.snap.is_loaded {
                    let target = (self.snap.position_secs + 5.0)
                        .min(self.snap.duration_secs.max(0.0)) as f64;
                    self.engine.seek(target);
                    self.snap.position_secs = target as f32;
                    self.preloaded_for_seq = None;
                    cx.notify();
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
                self.persist_settings();
                self.ensure_raf(window, cx);
                cx.notify();
            }
            "n" => {
                self.norm_on = !self.norm_on;
                let (g, p) = self.current_track_rg();
                self.engine.set_norm_gain(g, p, self.norm_on);
                self.persist_settings();
                self.ensure_raf(window, cx);
                cx.notify();
            }
            _ => {}
        }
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
                                Page::Analyzer => self.render_analyzer_page(pal, cx).into_any_element(),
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
                                                    .child(row("T", "Toggle Dark / Light"))
                                                    .child(row("R", "Cycle Spectrum Range"))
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
                            } else if self.spectrum.settled {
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

fn main() {
    let mut cli_add: Vec<PathBuf> = Vec::new();
    let mut cli_play = false;
    let mut cli_light = false;
    let mut cli_norm = false;
    let mut cli_fps: Option<u32> = None;
    let mut cli_vol: Option<f32> = None;
    let mut no_save = false;
    let mut allow_multi = false;
    let mut auto_exit_secs: Option<u64> = None;

    for arg in std::env::args().skip(1) {
        if arg == "--play" {
            cli_play = true;
        } else if arg == "--light" {
            cli_light = true;
        } else if arg == "--norm" {
            cli_norm = true;
        } else if arg == "--no-save" {
            no_save = true;
        } else if arg == "--multi" {
            allow_multi = true;
        } else if let Some(p) = arg.strip_prefix("--add=") {
            cli_add.push(PathBuf::from(p));
        } else if let Some(v) = arg.strip_prefix("--fps=") {
            if v.eq_ignore_ascii_case("max") {
                cli_fps = Some(0);
            } else if let Ok(n) = v.parse::<u32>() {
                cli_fps = Some(n);
            }
        } else if let Some(v) = arg.strip_prefix("--vol=") {
            if let Ok(n) = v.parse::<f32>() {
                cli_vol = Some(n);
            }
        } else if let Some(v) = arg.strip_prefix("--exit-after=") {
            if let Ok(s) = v.parse::<u64>() {
                auto_exit_secs = Some(s);
            }
        } else if !arg.starts_with('-') {
            let p = PathBuf::from(&arg);
            if p.exists() {
                cli_add.push(p);
                cli_play = true;
            }
        }
    }

    // Single Instance guard + Named Pipe file forwarding (skipped for automated test flags)
    let bypass_single_instance = no_save || allow_multi || auto_exit_secs.is_some();
    let ipc_guard = if bypass_single_instance {
        None
    } else {
        match try_acquire_single_instance(&cli_add) {
            Ok(Some(guard)) => Some(guard),
            Ok(None) => return, // Successfully forwarded paths & activated existing primary window
            Err(()) => None,
        }
    };

    let init_settings = if no_save {
        AppSettings::default()
    } else {
        load_settings()
    };
    let init_dark = if cli_light {
        false
    } else {
        init_settings.dark
    };

    let saved_bounds = if !no_save {
        match (
            init_settings.win_x,
            init_settings.win_y,
            init_settings.win_w,
            init_settings.win_h,
        ) {
            (Some(x), Some(y), Some(w), Some(h)) if is_window_rect_visible(x, y, w, h) => {
                let rect = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
                if init_settings.win_maximized {
                    Some(WindowBounds::Maximized(rect))
                } else {
                    Some(WindowBounds::Windowed(rect))
                }
            }
            _ => None,
        }
    } else {
        None
    };

    let mut ipc_slot = Some(ipc_guard);

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            register_bundled_fonts(cx);
            gpui_kit::init(cx);
            apply_gpui_theme(init_dark, None, cx);

            let mut options = TitleBar::window_options();
            options.window_bounds = Some(saved_bounds.unwrap_or_else(|| {
                WindowBounds::Windowed(Bounds::centered(None, size(px(1100.0), px(740.0)), cx))
            }));
            options.window_min_size = Some(size(px(900.0), px(620.0)));

            let guard = ipc_slot.take().flatten();
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| {
                    LinvernoApp::new(
                        cli_add, cli_play, cli_light, cli_norm, cli_fps, cli_vol, no_save, guard,
                        window, cx,
                    )
                })
            })
            .detach_and_log_err(cx);

            if let Some(secs) = auto_exit_secs {
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(Duration::from_secs(secs))
                        .await;
                    let _ = cx.update(|cx| cx.quit());
                })
                .detach();
            }
        });
}

#[inline]
fn ease_out_quart(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u * u
}

#[cfg(test)]
mod tests {
    use super::{PlayOrder, ease_out_quart};

    #[test]
    fn play_order_five_modes_roundtrip_and_preserve_legacy_indices() {
        assert_eq!(PlayOrder::ALL.len(), 5);
        assert_eq!(PlayOrder::from_idx(0), PlayOrder::Order);
        assert_eq!(PlayOrder::from_idx(1), PlayOrder::Shuffle);
        assert_eq!(PlayOrder::from_idx(2), PlayOrder::AlbumOrder);
        assert_eq!(PlayOrder::from_idx(3), PlayOrder::RepeatOne);
        assert_eq!(PlayOrder::from_idx(4), PlayOrder::RepeatAll);
        for &mode in &PlayOrder::ALL {
            assert_eq!(PlayOrder::from_idx(mode.to_idx()), mode);
            assert!(!mode.label().is_empty());
            assert!(!mode.menu_title().is_empty());
            assert!(!mode.menu_desc().is_empty());
        }
    }

    #[test]
    fn tab_slide_easing_is_smooth_monotonic_and_clamped() {
        assert_eq!(ease_out_quart(0.0), 0.0);
        assert_eq!(ease_out_quart(1.0), 1.0);
        let mut prev = 0.0_f32;
        for step in 1..=20 {
            let v = ease_out_quart(step as f32 / 20.0);
            assert!(v > prev && v <= 1.0);
            prev = v;
        }
    }
}

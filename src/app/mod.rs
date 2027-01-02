mod library_ops;
mod playback;
mod render;
mod shortcuts;

use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::slider::{SliderEvent, SliderState};
use gpui_kit::*;

use crate::audio::{AudioEngine, AudioSnapshot, DsdMode};
use crate::i18n::Lang;
use crate::library::{SortMode, TrackEntry, canonical_key, collect_track_metas, track_key};
use crate::loudness_view::LoudnessState;
use crate::shuffle::ShuffleRng;
use crate::spectrogram::{SpectrogramState, SpectrogramTexCache};
use crate::spectrum::{SpectrumState, SplitSpectrumStyle};
use crate::stereo::{AnalyzerViewMode, StereoState};
use crate::storage::{
    AppSettings, DEFAULT_PLAYLIST_ID, PlaylistsStore, SavedPlaylist, flush_playlists_saves,
    flush_settings_saves, load_playlists, save_playlists_async, save_settings_async,
};
use crate::theme::apply_gpui_theme;
use crate::transition::ThemeTransition;
use crate::win_integration::{
    DesktopAction, IpcEvent, MediaKeyCommand, SingleInstanceGuard, SmtcBridge, TaskbarProgress,
    post_swapchain_sync, restore_and_focus_window, sync_dwm_dark_mode,
};

/// Critically-damped sliding animation state with zero overshoot (shared by 2-slot
/// `ANALYZER/LIBRARY`, 3-slot `SPLIT/SPEC/LUFS`, and 2-slot `BARS/FFT` toggles).
#[derive(Clone, Copy)]
pub(crate) struct SlideAnim {
    pos: f32,
    vel: f32,
    to: f32,
    elapsed: f32,
    omega: f32,
    max_pos: f32,
    active: bool,
}

impl SlideAnim {
    pub(crate) fn new(initial: f32, duration: f32) -> Self {
        Self::with_max(initial, duration, 1.0)
    }

    pub(crate) fn with_max(initial: f32, duration: f32, max_pos: f32) -> Self {
        let max_p = max_pos.max(1.0);
        let p = initial.clamp(0.0, max_p);
        let dur = duration.max(0.04);
        Self {
            pos: p,
            vel: 0.0,
            to: p,
            elapsed: 0.0,
            omega: 5.5 / dur,
            max_pos: max_p,
            active: false,
        }
    }

    #[inline]
    pub(crate) fn pos(&self) -> f32 {
        self.pos
    }

    #[inline]
    pub(crate) fn elapsed(&self) -> f32 {
        self.elapsed
    }

    #[inline]
    pub(crate) fn is_active(&self) -> bool {
        self.active
    }

    pub(crate) fn animate_to(&mut self, target: f32) {
        let target = target.clamp(0.0, self.max_pos);
        if (self.pos - target).abs() > 1e-4 || self.vel.abs() > 1e-3 {
            self.to = target;
            self.elapsed = 0.0;
            self.active = true;
        } else {
            self.pos = target;
            self.vel = 0.0;
            self.to = target;
            self.active = false;
        }
    }

    /// Updates the upper bound of the sliding range (for dynamic-length switchers like playlists).
    pub(crate) fn set_max_pos(&mut self, max_pos: f32) {
        let max_p = max_pos.max(1.0);
        self.max_pos = max_p;
        self.pos = self.pos.clamp(0.0, max_p);
        self.to = self.to.clamp(0.0, max_p);
    }

    /// Immediately locks the thumb to `target` with zero velocity (used after playlist deletion
    /// or inline rename so reindexing never triggers a spurious glide).
    pub(crate) fn snap_to(&mut self, target: f32) {
        let t = target.clamp(0.0, self.max_pos);
        self.pos = t;
        self.to = t;
        self.vel = 0.0;
        self.elapsed = 0.0;
        self.active = false;
    }

    /// Advances the critically-damped glide by `dt`. Returns `(stepped, just_finished)`.
    pub(crate) fn step(&mut self, dt: f32) -> (bool, bool) {
        if !self.active {
            return (false, false);
        }
        let dt = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.016
        };
        self.elapsed += dt;

        // Sub-step integration keeps the critically-damped ODE unconditionally stable at any FPS.
        const ZETA: f32 = 1.05;
        let steps = ((dt / 0.008).ceil() as usize).clamp(1, 16);
        let h = dt / steps as f32;
        let w = self.omega;
        let w2 = w * w;
        let c = 2.0 * ZETA * w;
        for _ in 0..steps {
            let acc = w2 * (self.to - self.pos) - c * self.vel;
            self.vel += acc * h;
            self.pos += self.vel * h;
        }
        self.pos = self.pos.clamp(0.0, self.max_pos);

        if (self.to - self.pos).abs() < 0.0008 && self.vel.abs() < 0.005 {
            self.pos = self.to;
            self.vel = 0.0;
            self.active = false;
            (true, true)
        } else {
            (true, false)
        }
    }
}

#[derive(Clone)]
pub(crate) struct CoverLightbox {
    pub(crate) image: Option<Arc<RenderImage>>,
    pub(crate) orig_dims: Option<(u32, u32)>,
    pub(crate) title: String,
    pub(crate) subtitle: String,
}

/// A local library playlist tab. While active (`idx == active_playlist_idx`), its live track vector
/// is swapped into `LinvernoApp::tracks` (leaving `self.tracks` empty with zero duplicated memory).
pub(crate) struct LocalPlaylist {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) tracks: Vec<TrackEntry>,
    pub(crate) sort_mode: SortMode,
}

impl LocalPlaylist {
    pub(crate) fn display_name(&self, lang: Lang) -> String {
        let trimmed = self.name.trim();
        if trimmed.is_empty() && self.id == DEFAULT_PLAYLIST_ID {
            lang.pick("Default", "默认曲库").to_string()
        } else if trimmed.is_empty() {
            lang.pick("Untitled", "未命名歌单").to_string()
        } else {
            trimmed.to_string()
        }
    }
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

    pub(crate) fn from_idx(i: u8) -> Self {
        match i {
            1 => Self::Shuffle,
            2 => Self::AlbumOrder,
            3 => Self::RepeatOne,
            4 => Self::RepeatAll,
            _ => Self::Order,
        }
    }

    pub(crate) fn to_idx(self) -> u8 {
        match self {
            Self::Order => 0,
            Self::Shuffle => 1,
            Self::AlbumOrder => 2,
            Self::RepeatOne => 3,
            Self::RepeatAll => 4,
        }
    }

    pub(crate) fn menu_title_for(self, lang: Lang) -> &'static str {
        match (lang, self) {
            (Lang::En, Self::Order) => "Order",
            (Lang::En, Self::RepeatAll) => "Repeat All",
            (Lang::En, Self::Shuffle) => "Shuffle",
            (Lang::En, Self::AlbumOrder) => "Album Order",
            (Lang::En, Self::RepeatOne) => "Repeat One",
            (Lang::Zh, Self::Order) => "顺序播放",
            (Lang::Zh, Self::RepeatAll) => "列表循环",
            (Lang::Zh, Self::Shuffle) => "随机播放",
            (Lang::Zh, Self::AlbumOrder) => "专辑顺序",
            (Lang::Zh, Self::RepeatOne) => "单曲循环",
        }
    }
}

pub(crate) struct LinvernoApp {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) engine: AudioEngine,
    pub(crate) snap: AudioSnapshot,
    pub(crate) selected_device_id: Option<String>,
    last_ended_gen: u64,
    last_gapless_gen: u64,
    pub(crate) preloaded_for_seq: Option<usize>,

    // Preferences
    pub(crate) dark: bool,
    pub(crate) lang: Lang,
    pub(crate) page: Page,
    pub(crate) analyzer_view: AnalyzerViewMode,
    pub(crate) split_style: SplitSpectrumStyle,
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
    pub(crate) minimize_to_tray: bool,
    force_quit: bool,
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
    /// Search filter locked when the user explicitly initiated playback from filtered results;
    /// `None` anchors the active playback pool & ShuffleDeck to the full sorted playlist so typing
    /// in `Ctrl+F` to browse never hijacks ongoing playback or gapless preloading.
    pub(super) playback_filter_query: Option<String>,
    pub(crate) playlist_rename_input: Entity<InputState>,
    pub(crate) renaming_playlist_id: Option<String>,
    pub(crate) lib_scroll: UniformListScrollHandle,

    // Multi-playlist library & playback state
    pub(crate) playlists: Vec<LocalPlaylist>,
    pub(crate) active_playlist_idx: usize,
    pub(crate) playing_playlist_id: Option<String>,
    pub(crate) next_playlist_uid: u64,
    pub(crate) tracks: Vec<TrackEntry>,
    pub(crate) visible_entries_cache: Rc<Vec<TrackEntry>>,
    pub(crate) visible_dur_secs: f64,
    pub(crate) offline_count: usize,
    visible_cache_dirty: bool,
    pub(crate) next_seq: usize,
    pub(crate) sort_mode: SortMode,
    pub(crate) current_seq: Option<usize>,
    pub(crate) selected_seq: Option<usize>,
    pub(crate) selected_seqs: HashSet<usize>,
    pub(crate) selection_anchor: Option<usize>,
    pub(crate) cover_image: Option<Arc<RenderImage>>,
    cover_png: Option<Arc<[u8]>>,
    cover_gen: u64,
    pub(crate) cover_lightbox: Option<CoverLightbox>,
    cover_lightbox_gen: u64,
    pub(crate) status_hint: Option<String>,
    pub(crate) up_next: VecDeque<usize>,
    pub(crate) clear_confirm_until: Option<Instant>,
    pub(crate) track_info_seq: Option<usize>,
    pub(crate) settings_submenu: Option<usize>,
    pub(crate) library_gen: u64,
    pub(crate) is_stopped: bool,
    settings_save_gen: u64,

    pub(crate) external_drag_count: Option<usize>,
    pub(crate) external_drag_has_playlist: bool,
    pub(super) drop_blur_image: Option<Arc<RenderImage>>,
    pub(super) drop_blur_ready: bool,
    pub(super) drop_blur_gen: u64,
    pub(super) drop_overlay_shown_at: Option<Instant>,

    // Interactive waveform hover/scrub + spectrum/stereo/lufs hover probe + overflowing long-title marquee
    pub(crate) wave_hover_ratio: Option<f32>,
    pub(crate) wave_scrubbing: bool,
    pub(crate) spec_hover_pos: Option<Point<Pixels>>,
    pub(crate) stereo_hover_pos: Option<Point<Pixels>>,
    pub(crate) lufs_hover_pos: Option<Point<Pixels>>,
    pub(crate) title_marquee_secs: f32,
    pub(crate) title_hovered: bool,
    pub(crate) title_overflow: Rc<Cell<bool>>,

    // Spectrum, 2D Spectrogram, Polar Stereo Field, Live LUFS & on-demand RAF loop
    pub(crate) spectrum: SpectrumState,
    pub(super) spec_snapshot_cache: Arc<SpectrumState>,
    pub(super) spec_snapshot_dirty: bool,
    pub(crate) spectrogram: Rc<RefCell<SpectrogramState>>,
    pub(crate) spectrogram_tex: Rc<RefCell<SpectrogramTexCache>>,
    pub(crate) stereo: StereoState,
    pub(crate) loudness: LoudnessState,
    pub(crate) wave_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    theme_anim: Option<ThemeTransition>,
    pub(crate) tab_anim: SlideAnim,         // 0.0 = Analyzer, 1.0 = Library
    pub(crate) view_anim: SlideAnim,        // 0.0 = SPLIT, 1.0 = SPEC, 2.0 = LUFS
    pub(crate) split_style_anim: SlideAnim, // 0.0 = BARS, 1.0 = FFT
    pub(crate) playlist_anim: SlideAnim,    // 0.0 ..= (playlists.len() - 1)
    raf_running: bool,
    last_frame: Instant,
    pub(crate) fps_budget_ms: f32,
    last_paint: Instant,
    last_pos_save: Instant,
    shuffle_rng: ShuffleRng,
    shuffle_deck: Vec<usize>,
    shuffle_pos: usize,
    synthetic_size_pending: u8,
    last_win_size: Option<(f32, f32)>,
    was_hidden: bool,

    // Windows OS integration (SMTC media keys/timeline + Taskbar progress + Single-Instance IPC)
    smtc: SmtcBridge,
    taskbar: TaskbarProgress,
    last_smtc_timeline: Instant,
    last_taskbar_push: Instant,
    ipc_guard: Option<SingleInstanceGuard>,
    pub(super) bg_epoch: Instant,
    pub(super) last_raf_ms: Arc<AtomicU64>,
    _subscriptions: Vec<Subscription>,
}

impl LinvernoApp {
    pub(crate) fn new(
        settings: AppSettings,
        cli_add: Vec<PathBuf>,
        cli_play: bool,
        no_save: bool,
        ipc_guard: Option<SingleInstanceGuard>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let lang = Lang::from_str(&settings.language);
        let dsd_mode = DsdMode::from_str(&settings.dsd_mode);
        let analyzer_view = AnalyzerViewMode::from_str(&settings.analyzer_view);
        let split_style = SplitSpectrumStyle::from_str(&settings.split_spectrum_style);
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
        engine.set_stereo_active(analyzer_view.shows_stereo());
        engine.set_hires_active(
            analyzer_view == AnalyzerViewMode::Spectrum
                || (analyzer_view == AnalyzerViewMode::Split
                    && split_style == SplitSpectrumStyle::Fft),
        );
        engine.set_lufs_active(analyzer_view == AnalyzerViewMode::Loudness);
        engine.set_refresh_rate_hz(settings.fps_cap);

        let vol_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(100.0)
                .step(1.0)
                .default_value(settings.volume_pct)
        });

        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(lang.search_placeholder()));
        let playlist_rename_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(lang.pick("Playlist name…", "输入歌单名…"))
        });

        let sub_vol = cx.subscribe(&vol_slider, |this, _, event: &SliderEvent, cx| {
            if let SliderEvent::Change(val) = event {
                this.volume_pct = val.end().clamp(0.0, 100.0);
                if this.volume_pct > 0.5 {
                    this.muted_prev_vol = None;
                }
                this.engine.set_volume_pct(this.volume_pct);
                this.persist_settings_debounced(cx);
                cx.notify();
            }
        });

        let sub_search = cx.subscribe(&search_input, |this, state, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.search_query = state.read(cx).value().to_string();
                this.mark_library_dirty();
                this.prune_selection_to_visible();
                cx.notify();
            }
        });

        let sub_rename = cx.subscribe_in(
            &playlist_rename_input,
            window,
            |this, _, event: &InputEvent, win, cx| {
                if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    if this.renaming_playlist_id.is_some() {
                        this.commit_rename_playlist(win, cx);
                    }
                }
            },
        );

        let sub_bounds = cx.observe_window_bounds(window, |this, win, _cx| {
            let prev_size = this.last_win_size;
            this.record_window_bounds(win);
            let cur_size = match win.window_bounds() {
                WindowBounds::Windowed(b)
                | WindowBounds::Maximized(b)
                | WindowBounds::Fullscreen(b) => Some((f32::from(b.size.width), f32::from(b.size.height))),
            };
            this.last_win_size = cur_size;
            let size_changed = prev_size != cur_size;
            if this.synthetic_size_pending > 0 {
                this.synthetic_size_pending -= 1;
                return;
            }
            if size_changed {
                let posted = post_swapchain_sync(this.dark, false);
                this.synthetic_size_pending = this.synthetic_size_pending.saturating_add(posted);
            }
        });

        let sub_visibility = cx.observe_window_visibility(window, |this, vis, win, cx| match vis {
            WindowVisibility::Hidden => {
                this.was_hidden = true;
                this.engine.set_fft_active(false);
                this.sync_stereo_active();
                this.spectrogram_tex.borrow_mut().evict(win);
            }
            WindowVisibility::Visible => {
                let was_hidden = this.was_hidden;
                this.was_hidden = false;
                this.engine.set_fft_active(true);
                this.sync_stereo_active();
                if was_hidden {
                    this.spectrum.settled = false;
                    if this.page == Page::Analyzer && this.analyzer_view.shows_stereo() {
                        this.stereo.settled = false;
                    }
                    this.schedule_swapchain_resync(40, true, win, cx);
                }
                let _ = this.sync_playback_state(win, cx);
                this.ensure_raf(win, cx);
                if was_hidden {
                    cx.notify();
                }
            }
        });

        let sub_appearance = cx.observe_window_appearance(window, |this, win, cx| {
            this.schedule_swapchain_resync(60, true, win, cx);
        });

        let sub_display = cx.observe_window_display(window, |this, win, cx| {
            this.schedule_swapchain_resync(50, true, win, cx);
        });

        let sub_activation = cx.observe_window_activation(window, |this, win, cx| {
            if win.is_window_active() {
                if this.was_hidden {
                    this.was_hidden = false;
                    this.engine.set_fft_active(true);
                    this.sync_stereo_active();
                    this.spectrum.settled = false;
                    if this.page == Page::Analyzer && this.analyzer_view.shows_stereo() {
                        this.stereo.settled = false;
                    }
                    this.ensure_raf(win, cx);
                    let posted = post_swapchain_sync(this.dark, false);
                    this.synthetic_size_pending =
                        this.synthetic_size_pending.saturating_add(posted);
                } else {
                    this.sync_stereo_active();
                }
            }
        });

        let mut next_seq = 0_usize;
        let store = if no_save {
            PlaylistsStore::single_default(Vec::new(), settings.sort_idx)
        } else {
            load_playlists(settings.sort_idx)
        };
        let mut playlists: Vec<LocalPlaylist> = Vec::with_capacity(store.playlists.len());
        let mut active_playlist_idx = 0_usize;
        for (i, saved) in store.playlists.into_iter().enumerate() {
            if saved.id == store.active_id {
                active_playlist_idx = i;
            }
            let mut seen = HashSet::new();
            let mut entries = Vec::with_capacity(saved.tracks.len());
            for meta in saved.tracks {
                let key = track_key(&meta);
                if seen.insert(key) {
                    entries.push(TrackEntry::new(next_seq, meta));
                    next_seq += 1;
                }
            }
            playlists.push(LocalPlaylist {
                id: saved.id,
                name: saved.name,
                tracks: entries,
                sort_mode: SortMode::from_idx(saved.sort_idx),
            });
        }
        if playlists.is_empty() {
            playlists.push(LocalPlaylist {
                id: DEFAULT_PLAYLIST_ID.to_string(),
                name: String::new(),
                tracks: Vec::new(),
                sort_mode: SortMode::from_idx(settings.sort_idx),
            });
            active_playlist_idx = 0;
        }
        let next_playlist_uid = (playlists.len() as u64) + 1;
        let active_sort_mode = playlists[active_playlist_idx].sort_mode;
        let mut tracks = std::mem::take(&mut playlists[active_playlist_idx].tracks);

        // Import any CLI --add / positional paths into the active playlist
        let mut seen: HashSet<String> = tracks.iter().map(|t| t.path_key.clone()).collect();
        let mut first_cli_seq = None;
        let mut cli_added_any = false;
        let first_cli_key = cli_add.first().map(|p| canonical_key(p));
        if !cli_add.is_empty() {
            let (added, _) = collect_track_metas(&cli_add, &mut seen);
            cli_added_any = !added.is_empty();
            for meta in added {
                let seq = next_seq;
                if first_cli_seq.is_none() {
                    first_cli_seq = Some(seq);
                }
                tracks.push(TrackEntry::new(seq, meta));
                next_seq += 1;
            }
            if first_cli_seq.is_none() {
                if let Some(ref key) = first_cli_key {
                    first_cli_seq = tracks
                        .iter()
                        .find(|t| &t.path_key == key)
                        .map(|t| t.seq);
                }
            }
        }

        let restore_key = settings.last_track_key.clone();
        let restore_pos = settings.last_pos_secs.max(0.0);

        let now = Instant::now();
        let initial_view_pos = analyzer_view.slide_pos();
        let initial_style_pos = split_style.slide_pos();
        let initial_pl_max = playlists.len().saturating_sub(1).max(1) as f32;
        let spectrum_state = SpectrumState::new(settings.db_floor);
        let spec_snapshot_cache = Arc::new(spectrum_state.clone());
        let mut app = Self {
            focus_handle: cx.focus_handle(),
            engine,
            snap: AudioSnapshot::default(),
            selected_device_id: settings.device_id,
            last_ended_gen: 0,
            last_gapless_gen: 0,
            preloaded_for_seq: None,
            dark: settings.dark,
            lang,
            page: Page::Analyzer,
            analyzer_view,
            split_style,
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
            minimize_to_tray: settings.minimize_to_tray,
            force_quit: false,
            no_save,
            win_x: settings.win_x,
            win_y: settings.win_y,
            win_w: settings.win_w,
            win_h: settings.win_h,
            win_maximized: settings.win_maximized,
            vol_slider,
            search_input,
            search_query: String::new(),
            playback_filter_query: None,
            playlist_rename_input,
            renaming_playlist_id: None,
            lib_scroll: UniformListScrollHandle::new(),
            playlists,
            active_playlist_idx,
            playing_playlist_id: None,
            next_playlist_uid,
            tracks,
            visible_entries_cache: Rc::new(Vec::new()),
            visible_dur_secs: 0.0,
            offline_count: 0,
            visible_cache_dirty: true,
            next_seq,
            sort_mode: active_sort_mode,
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
            settings_submenu: None,
            library_gen: 0,
            is_stopped: true,
            settings_save_gen: 0,
            external_drag_count: None,
            external_drag_has_playlist: false,
            drop_blur_image: None,
            drop_blur_ready: false,
            drop_blur_gen: 0,
            drop_overlay_shown_at: None,
            wave_hover_ratio: None,
            wave_scrubbing: false,
            spec_hover_pos: None,
            stereo_hover_pos: None,
            lufs_hover_pos: None,
            title_marquee_secs: 0.0,
            title_hovered: false,
            title_overflow: Rc::new(Cell::new(false)),
            spectrum: spectrum_state,
            spec_snapshot_cache,
            spec_snapshot_dirty: false,
            spectrogram: Rc::new(RefCell::new(SpectrogramState::new())),
            spectrogram_tex: Rc::new(RefCell::new(SpectrogramTexCache::default())),
            stereo: StereoState::new(settings.db_floor),
            loudness: LoudnessState::new(),
            wave_bounds: Rc::new(Cell::new(None)),
            theme_anim: None,
            tab_anim: SlideAnim::new(0.0, 0.24),
            view_anim: SlideAnim::with_max(initial_view_pos, 0.22, 2.0),
            split_style_anim: SlideAnim::new(initial_style_pos, 0.22),
            playlist_anim: SlideAnim::with_max(active_playlist_idx as f32, 0.22, initial_pl_max),
            raf_running: false,
            last_frame: now,
            fps_budget_ms: 0.0,
            last_paint: now,
            last_pos_save: now,
            shuffle_rng: ShuffleRng::from_os_entropy(),
            shuffle_deck: Vec::new(),
            shuffle_pos: 0,
            synthetic_size_pending: 0,
            last_win_size: None,
            was_hidden: false,
            smtc: SmtcBridge::new(),
            taskbar: TaskbarProgress::new(),
            last_smtc_timeline: now,
            last_taskbar_push: now,
            ipc_guard,
            bg_epoch: now,
            last_raf_ms: Arc::new(AtomicU64::new(0)),
            _subscriptions: vec![
                sub_vol,
                sub_search,
                sub_rename,
                sub_bounds,
                sub_visibility,
                sub_appearance,
                sub_display,
                sub_activation,
            ],
        };

        sync_dwm_dark_mode(app.dark);
        app.taskbar.set_minimize_to_tray(app.minimize_to_tray);
        app.taskbar.set_language(app.lang == Lang::Zh);

        // Persist exact final window bounds + playback position synchronously right when window closes,
        // or intercept Close (`×` / Alt+F4) to hide into the Windows System Tray when enabled.
        let weak_close = cx.entity().downgrade();
        window.on_window_should_close(cx, move |win, app_cx| {
            let mut allow_close = true;
            let _ = weak_close.update(app_cx, |this, _cx| {
                if !this.was_hidden {
                    this.record_window_bounds(win);
                }
                this.snap = this.engine.snapshot();
                if this.minimize_to_tray && !this.force_quit && this.taskbar.hide_to_tray() {
                    this.was_hidden = true;
                    this.engine.set_fft_active(false);
                    this.sync_stereo_active();
                    this.spectrogram_tex.borrow_mut().evict(win);
                    this.persist_settings();
                    allow_close = false;
                    return;
                }
                this.persist_settings_sync();
                flush_playlists_saves();
            });
            allow_close
        });

        if cli_added_any {
            app.persist_library();
        }

        // Start playback from CLI or restore last active track & position (paused)
        if cli_play && !app.tracks.is_empty() {
            let start_seq = first_cli_seq.unwrap_or(app.tracks[0].seq);
            app.play_seq_at(start_seq, true, 0.0, window, cx);
        } else if !no_save {
            if let Some(ref key) = restore_key {
                let found = app
                    .tracks
                    .iter()
                    .find(|t| &t.path_key == key)
                    .or_else(|| {
                        app.playlists
                            .iter()
                            .flat_map(|pl| pl.tracks.iter())
                            .find(|t| &t.path_key == key)
                    })
                    .map(|t| (t.seq, t.meta.duration_secs));
                if let Some((seq, dur)) = found {
                    let clamped_pos = if dur > 0.0 {
                        (restore_pos as f64).min((dur as f64 - 0.5).max(0.0))
                    } else {
                        restore_pos as f64
                    };
                    app.play_seq_at(seq, false, clamped_pos, window, cx);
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
        let taskbar_wake = self.taskbar.wake_flag.clone();
        let ipc_wake = self.ipc_guard.as_ref().map(|g| g.wake_flag.clone());
        let engine_playing = self.engine.playing_flag();
        let engine_event_gen = self.engine.event_gen();
        let last_raf_ms_bg = self.last_raf_ms.clone();
        let epoch = self.bg_epoch;

        cx.spawn_in(window, async move |weak, cx| {
            // Brief startup delay so GPUI's native Win32 HWND is visible before SMTC/Taskbar attach
            cx.background_executor()
                .timer(Duration::from_millis(160))
                .await;
            let _ = weak.update_in(cx, |this, _win, _cx| {
                this.smtc.try_attach();
                this.taskbar.try_attach();
                this.sync_smtc();
            });

            let mut seen_ev_gen = engine_event_gen.load(Ordering::Acquire);

            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let has_smtc = smtc_wake.swap(false, Ordering::AcqRel);
                let has_taskbar = taskbar_wake.swap(false, Ordering::AcqRel);
                let has_ipc = ipc_wake
                    .as_ref()
                    .map(|f| f.swap(false, Ordering::AcqRel))
                    .unwrap_or(false);
                let cur_ev = engine_event_gen.load(Ordering::Acquire);
                let has_engine_ev = cur_ev != seen_ev_gen;
                if has_engine_ev {
                    seen_ev_gen = cur_ev;
                }
                // When the window is minimized, hidden to tray, occluded, or on another virtual
                // desktop, Windows pauses/throttles GPUI's `on_next_frame` RAF loop. Keep EOF
                // auto-advance, gapless preloading, SMTC timeline, and Taskbar progress running.
                let is_playing = engine_playing.load(Ordering::Relaxed);
                let now_ms = epoch.elapsed().as_millis() as u64;
                let raf_stalled = is_playing
                    && now_ms.saturating_sub(last_raf_ms_bg.load(Ordering::Relaxed)) >= 220;

                // Strictly ZERO UI-thread wakeups while idle (0.00% CPU!)
                if !has_smtc && !has_taskbar && !has_ipc && !has_engine_ev && !raf_stalled {
                    continue;
                }
                let alive = weak.update_in(cx, |this, win, cx| {
                    this.drain_os_events(win, cx);
                    let outcome = this.sync_playback_state(win, cx);
                    if outcome.state_changed || outcome.ended_advanced {
                        if !this.was_hidden {
                            this.ensure_raf(win, cx);
                        }
                        cx.notify();
                    } else if !this.was_hidden && (has_smtc || has_taskbar || has_ipc) {
                        this.ensure_raf(win, cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn drain_os_events(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                MediaKeyCommand::Seek(secs) => {
                    if self.snap.is_loaded {
                        self.seek_to(secs, cx);
                    }
                }
            }
        }

        let mut desktop_actions = Vec::new();
        while let Ok(act) = self.taskbar.rx.try_recv() {
            desktop_actions.push(act);
        }
        for act in desktop_actions {
            match act {
                DesktopAction::TogglePlay => self.toggle_play(window, cx),
                DesktopAction::Previous => self.step_track(-1, window, cx),
                DesktopAction::Next => self.step_track(1, window, cx),
                DesktopAction::MinimizedToTray => {
                    self.was_hidden = true;
                    self.engine.set_fft_active(false);
                    self.sync_stereo_active();
                    self.spectrogram_tex.borrow_mut().evict(window);
                }
                DesktopAction::RestoredFromTray => {
                    self.was_hidden = false;
                    self.engine.set_fft_active(true);
                    self.sync_stereo_active();
                    self.spectrum.settled = false;
                    if self.page == Page::Analyzer && self.analyzer_view.shows_stereo() {
                        self.stereo.settled = false;
                    }
                    self.sync_taskbar_progress(true);
                    self.schedule_swapchain_resync(40, true, window, cx);
                    self.ensure_raf(window, cx);
                    cx.notify();
                }
                DesktopAction::Quit => {
                    self.force_quit = true;
                    if !self.was_hidden {
                        self.record_window_bounds(window);
                    }
                    self.snap = self.engine.snapshot();
                    self.persist_settings_sync();
                    flush_playlists_saves();
                    cx.quit();
                    return;
                }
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

    pub(super) fn sync_smtc(&mut self) {
        self.smtc
            .update_status(self.snap.is_loaded, self.snap.is_playing, self.is_stopped);
        if let Some(cur) = self.current_track() {
            let title = cur.meta.title.clone();
            let artist = cur.meta.artist.clone();
            let album = cur.meta.album.clone();
            let png = self.cover_png.clone();
            self.smtc
                .update_metadata(&title, &artist, &album, png.as_deref());
            let tip = if artist.is_empty() {
                format!("L'inverno — {title}")
            } else {
                format!("L'inverno — {title} · {artist}")
            };
            self.taskbar.update_tray_tooltip(&tip);
        } else {
            self.smtc.update_metadata("", "", "", None);
            self.taskbar.update_tray_tooltip("L'inverno");
        }
        self.sync_smtc_timeline(true);
        self.sync_taskbar_progress(true);
    }

    pub(super) fn sync_smtc_timeline(&mut self, force: bool) {
        if !force && (!self.snap.is_playing || self.last_smtc_timeline.elapsed() < Duration::from_secs(4)) {
            return;
        }
        self.last_smtc_timeline = Instant::now();
        let dur = self.effective_duration_secs();
        if self.snap.is_loaded && !self.is_stopped && dur > 0.1 {
            self.smtc.update_timeline(self.snap.position_secs, dur);
        } else {
            self.smtc.update_timeline(0.0, 0.0);
        }
    }

    pub(super) fn sync_taskbar_progress(&mut self, force: bool) {
        if !force && (!self.snap.is_playing || self.last_taskbar_push.elapsed() < Duration::from_millis(250)) {
            return;
        }
        self.last_taskbar_push = Instant::now();
        let dur = self.effective_duration_secs();
        self.taskbar.update(
            self.snap.is_loaded,
            self.snap.is_playing,
            self.is_stopped,
            self.snap.position_secs,
            dur,
        );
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
                let posted = post_swapchain_sync(this.dark, force_recreate);
                this.synthetic_size_pending = this.synthetic_size_pending.saturating_add(posted);
                win.refresh();
                cx.notify();
            });
        })
        .detach();
    }

    /// Synchronizes all active DSP/telemetry flags (`stereo`, `hires`, `lufs`) with the currently
    /// visible page, analyzer mode, and split spectrum style so off-screen analyses cost 0 CPU/allocs.
    pub(crate) fn sync_stereo_active(&self) {
        let on_analyzer = !self.was_hidden && self.page == Page::Analyzer;
        self.engine
            .set_stereo_active(on_analyzer && self.analyzer_view.shows_stereo());
        self.engine.set_hires_active(
            on_analyzer
                && (self.analyzer_view == AnalyzerViewMode::Spectrum
                    || (self.analyzer_view == AnalyzerViewMode::Split
                        && self.split_style == SplitSpectrumStyle::Fft)),
        );
        self.engine
            .set_lufs_active(on_analyzer && self.analyzer_view == AnalyzerViewMode::Loudness);
    }

    pub(crate) fn set_analyzer_view(
        &mut self,
        mode: AnalyzerViewMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.analyzer_view == mode {
            return;
        }
        if self.analyzer_view == AnalyzerViewMode::Spectrum && mode != AnalyzerViewMode::Spectrum {
            self.spectrogram_tex.borrow_mut().evict(window);
        }
        if self.analyzer_view.shows_stereo() && !mode.shows_stereo() {
            self.stereo = StereoState::new(self.stereo.db_floor);
        }
        self.analyzer_view = mode;
        self.view_anim.animate_to(mode.slide_pos());
        self.spec_hover_pos = None;
        self.stereo_hover_pos = None;
        self.lufs_hover_pos = None;
        if mode.shows_stereo() {
            self.stereo.settled = false;
        }
        self.sync_stereo_active();
        self.persist_settings();
        self.ensure_raf(window, cx);
        cx.notify();
    }

    pub(crate) fn set_split_style(
        &mut self,
        style: SplitSpectrumStyle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.split_style == style {
            return;
        }
        self.split_style = style;
        self.split_style_anim.animate_to(style.slide_pos());
        self.sync_stereo_active();
        self.persist_settings();
        self.ensure_raf(window, cx);
        cx.notify();
    }

    pub(crate) fn set_lang(&mut self, lang: Lang, window: &mut Window, cx: &mut Context<Self>) {
        if self.lang == lang {
            return;
        }
        self.lang = lang;
        self.status_hint = None;
        self.search_input
            .update(cx, |s, cx| s.set_placeholder(lang.search_placeholder(), window, cx));
        self.playlist_rename_input.update(cx, |s, cx| {
            s.set_placeholder(lang.pick("Playlist name…", "输入歌单名…"), window, cx)
        });
        self.taskbar.set_language(lang == Lang::Zh);
        self.persist_settings();
        cx.notify();
    }

    pub(crate) fn set_minimize_to_tray(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.minimize_to_tray == enabled {
            return;
        }
        self.minimize_to_tray = enabled;
        self.taskbar.set_minimize_to_tray(enabled);
        self.persist_settings();
        cx.notify();
    }

    pub(crate) fn active_playlist_id(&self) -> &str {
        self.playlists
            .get(self.active_playlist_idx)
            .map(|p| p.id.as_str())
            .unwrap_or(DEFAULT_PLAYLIST_ID)
    }

    pub(crate) fn active_playlist_display_name(&self) -> String {
        self.playlists
            .get(self.active_playlist_idx)
            .map(|p| p.display_name(self.lang))
            .unwrap_or_else(|| self.lang.pick("Default", "默认曲库").to_string())
    }

    pub(crate) fn track_by_seq(&self, seq: usize) -> Option<&TrackEntry> {
        if let Some(t) = self.tracks.iter().find(|t| t.seq == seq) {
            return Some(t);
        }
        for (i, pl) in self.playlists.iter().enumerate() {
            if i == self.active_playlist_idx {
                continue;
            }
            if let Some(t) = pl.tracks.iter().find(|t| t.seq == seq) {
                return Some(t);
            }
        }
        None
    }

    pub(crate) fn playlist_idx_of_seq(&self, seq: usize) -> Option<usize> {
        if self.tracks.iter().any(|t| t.seq == seq) {
            return Some(self.active_playlist_idx);
        }
        for (i, pl) in self.playlists.iter().enumerate() {
            if i != self.active_playlist_idx && pl.tracks.iter().any(|t| t.seq == seq) {
                return Some(i);
            }
        }
        None
    }

    fn build_settings_snapshot(&self) -> AppSettings {
        let last_track_key = self.current_track().map(|t| t.path_key.clone());
        AppSettings {
            dark: self.dark,
            language: self.lang.as_str().to_string(),
            volume_pct: self.volume_pct,
            db_floor: self.spectrum.db_floor,
            analyzer_view: self.analyzer_view.as_str().to_string(),
            split_spectrum_style: self.split_style.as_str().to_string(),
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
            minimize_to_tray: self.minimize_to_tray,
        }
    }

    pub(crate) fn persist_settings(&self) {
        if self.no_save {
            return;
        }
        save_settings_async(self.build_settings_snapshot());
    }

    /// Coalesces rapid continuous slider/scroll volume updates into a single disk write after 250 ms.
    pub(crate) fn persist_settings_debounced(&mut self, cx: &mut Context<Self>) {
        if self.no_save {
            return;
        }
        self.settings_save_gen = self.settings_save_gen.wrapping_add(1);
        let save_gen = self.settings_save_gen;
        cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let _ = weak.update(cx, |this, _| {
                if this.settings_save_gen == save_gen {
                    this.persist_settings();
                }
            });
        })
        .detach();
    }

    pub(crate) fn persist_settings_sync(&self) {
        if self.no_save {
            return;
        }
        // Route through the same serialized background writer + flush so window-close never
        // races an in-flight `linverno-settings-io` write on `settings.json`.
        save_settings_async(self.build_settings_snapshot());
        flush_settings_saves();
    }

    pub(crate) fn persist_library(&self) {
        if self.no_save {
            return;
        }
        let active_id = self.active_playlist_id().to_string();
        let playlists: Vec<SavedPlaylist> = self
            .playlists
            .iter()
            .enumerate()
            .map(|(idx, pl)| {
                let (entries, sort_mode) = if idx == self.active_playlist_idx {
                    (self.tracks.as_slice(), self.sort_mode)
                } else {
                    (pl.tracks.as_slice(), pl.sort_mode)
                };
                SavedPlaylist {
                    id: pl.id.clone(),
                    name: pl.name.clone(),
                    tracks: entries.iter().map(|t| t.meta.clone()).collect(),
                    sort_idx: sort_mode.to_idx(),
                }
            })
            .collect();
        save_playlists_async(PlaylistsStore {
            active_id,
            playlists,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::PlayOrder;
    use super::render::ease_out_quart;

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
            for &lang in &crate::i18n::Lang::ALL {
                assert!(!mode.menu_title_for(lang).is_empty());
            }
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

    #[test]
    fn slide_anim_critically_damped_converges_without_overshoot() {
        let mut anim = super::SlideAnim::with_max(0.0, 0.22, 2.0);
        anim.animate_to(2.0);
        let mut prev = 0.0_f32;
        let mut finished = false;
        for _ in 0..80 {
            let (_, done) = anim.step(0.016);
            assert!(anim.pos() >= prev - 1e-6 && anim.pos() <= 2.0);
            prev = anim.pos();
            if done {
                finished = true;
                break;
            }
        }
        assert!(finished);
        assert_eq!(anim.pos(), 2.0);
    }

    #[test]
    fn slide_anim_dynamic_playlist_bounds_and_snap_work_cleanly() {
        let mut anim = super::SlideAnim::with_max(0.0, 0.22, 1.0);
        anim.set_max_pos(4.0);
        anim.animate_to(3.0);
        assert!(anim.is_active());
        for _ in 0..80 {
            let (_, done) = anim.step(0.016);
            if done {
                break;
            }
        }
        assert_eq!(anim.pos(), 3.0);
        assert!(!anim.is_active());

        // Shrinking playlist count clamps cleanly and snap_to cancels active motion.
        anim.animate_to(1.0);
        assert!(anim.is_active());
        anim.set_max_pos(2.0);
        anim.snap_to(2.0);
        assert!(!anim.is_active());
        assert_eq!(anim.pos(), 2.0);
    }
}

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use wasapi::{DeviceEnumerator, DeviceEventCallbacks, Direction, Role, initialize_mta};

use crate::audio::decoder::AudioSource;
use crate::audio::dsd::DsdMode;
use crate::audio::fft::FftAnalyzer;
use crate::audio::loudness::{
    self, DEFAULT_TARGET_LUFS, NormSource, ProvisionalLoudnessGuard, normalize_gain_db,
    normalize_gain_db_from_tag,
};

use super::scan::{loudness_cache_key, preload_scan_loudness, spawn_waveform_scan};
use super::stream::ActiveStream;
use super::wasapi_io::{MmcssGuard, enumerate_devices, should_write_after_wait};
use super::{
    AudioDeviceInfo, AudioSnapshot, Cmd, PendingGapless, PreloadedTrack, SignalPathInfo,
    norm_db_to_lin,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum FadeOutAction {
    Pause,
    Stop,
}

struct FadeOutState {
    action: FadeOutAction,
    rem: usize,
    total: usize,
    /// Hardware buffer frames to drain with silence after `rem == 0` so the 6 ms ramp reaches the DAC.
    drain_rem: Option<usize>,
    deadline: Instant,
}

/// Self-contained state machine for the dedicated WASAPI/DSP audio thread, replacing a 1,340-line
/// procedural loop with focused helpers (`publish`, `refresh_norm`, `reopen_stream_and_resume`,
/// `try_prefill_and_start`).
struct PlaybackWorker {
    rx: mpsc::Receiver<Cmd>,
    tx: mpsc::Sender<Cmd>,
    shared: Arc<Mutex<AudioSnapshot>>,
    devices: Arc<Mutex<Vec<AudioDeviceInfo>>>,
    fft_active: Arc<AtomicBool>,
    stereo_active: Arc<AtomicBool>,
    hires_active: Arc<AtomicBool>,
    lufs_active: Arc<AtomicBool>,
    analysis_interval_ms: Arc<AtomicU32>,
    scan_gen: Arc<AtomicU64>,
    playing_flag: Arc<AtomicBool>,
    event_gen: Arc<AtomicU64>,
    volume: f32,
    volume_cur: f32,
    exclusive: bool,
    dsd_mode: DsdMode,
    device_id: Option<String>,
    norm_on: bool,
    norm_target_lufs: f64,
    av_sync_offset_ms: i32,
    no_save: bool,

    source: Option<AudioSource>,
    current_path: Option<PathBuf>,
    cur_start_secs: f64,
    cur_end_secs: Option<f64>,
    stream: Option<ActiveStream>,
    preloaded: Option<PreloadedTrack>,
    preload_gen: Arc<AtomicU64>,
    pending_gapless: Option<PendingGapless>,
    playing: bool,
    fade_out: Option<FadeOutState>,
    pending_default_switch: Option<Instant>,
    device_lost: bool,
    was_playing_before_loss: bool,
    cur_rg_gain: Option<f32>,
    cur_rg_peak: Option<f32>,
    cur_scanned_lufs: Option<(f64, f64)>,
    norm_gain_db: f32,
    norm_source: NormSource,
    norm_gain_cur: f32,
    norm_gain_target: f32,
    fade_in_rem: usize,
    fade_in_total: usize,
    last_error: Option<Arc<str>>,
    last_chain: Arc<str>,
    cached_signal_path: Option<Arc<SignalPathInfo>>,
    last_bit_perfect: bool,

    fft: FftAnalyzer,
    last_fft_t: Instant,
    out_f32: Vec<f32>,
    out_bytes: Vec<u8>,
    applied_gen: u64,
}

impl PlaybackWorker {
    #[allow(clippy::too_many_arguments)]
    fn new(
        rx: mpsc::Receiver<Cmd>,
        tx: mpsc::Sender<Cmd>,
        shared: Arc<Mutex<AudioSnapshot>>,
        devices: Arc<Mutex<Vec<AudioDeviceInfo>>>,
        fft_active: Arc<AtomicBool>,
        stereo_active: Arc<AtomicBool>,
        hires_active: Arc<AtomicBool>,
        lufs_active: Arc<AtomicBool>,
        analysis_interval_ms: Arc<AtomicU32>,
        scan_gen: Arc<AtomicU64>,
        playing_flag: Arc<AtomicBool>,
        event_gen: Arc<AtomicU64>,
        volume: f32,
        exclusive: bool,
        dsd_mode: DsdMode,
        device_id: Option<String>,
        norm_on: bool,
        norm_target_lufs: f64,
        av_sync_offset_ms: i32,
        no_save: bool,
    ) -> Self {
        Self {
            rx,
            tx,
            shared,
            devices,
            fft_active,
            stereo_active,
            hires_active,
            lufs_active,
            analysis_interval_ms,
            scan_gen,
            playing_flag,
            event_gen,
            volume,
            volume_cur: volume,
            exclusive,
            dsd_mode,
            device_id,
            norm_on,
            norm_target_lufs: if norm_target_lufs.is_finite() {
                norm_target_lufs
            } else {
                DEFAULT_TARGET_LUFS
            },
            av_sync_offset_ms,
            no_save,
            source: None,
            current_path: None,
            cur_start_secs: 0.0,
            cur_end_secs: None,
            stream: None,
            preloaded: None,
            preload_gen: Arc::new(AtomicU64::new(0)),
            pending_gapless: None,
            playing: false,
            fade_out: None,
            pending_default_switch: None,
            device_lost: false,
            was_playing_before_loss: false,
            cur_rg_gain: None,
            cur_rg_peak: None,
            cur_scanned_lufs: None,
            norm_gain_db: 0.0,
            norm_source: NormSource::Off,
            norm_gain_cur: 1.0,
            norm_gain_target: 1.0,
            fade_in_rem: 0,
            fade_in_total: 512,
            last_error: None,
            last_chain: Arc::from("SHARED · DEFAULT"),
            cached_signal_path: None,
            last_bit_perfect: false,
            fft: FftAnalyzer::new(),
            last_fft_t: Instant::now(),
            out_f32: Vec::with_capacity(8192),
            out_bytes: Vec::with_capacity(32768),
            applied_gen: 0,
        }
    }

    fn current_dur_secs(&self) -> f64 {
        match &self.source {
            Some(src) => match self.cur_end_secs {
                Some(e) => (e - self.cur_start_secs).max(0.0),
                None => (src.duration_secs() - self.cur_start_secs).max(0.0),
            },
            None => 0.0,
        }
    }

    /// Recomputes effective loudness normalization gain & source badge.
    /// Pass `snap_immediate = true` on new track/stream opens, `false` to slew smoothly mid-track.
    fn refresh_norm(&mut self, snap_immediate: bool) {
        let (db, src_tag, target_lin) = if !self.norm_on || self.source.is_none() {
            (0.0, NormSource::Off, 1.0)
        } else if self.last_bit_perfect {
            (0.0, NormSource::BitstreamNa, 1.0)
        } else if let Some(rg) = self.cur_rg_gain {
            let db = normalize_gain_db_from_tag(rg, self.cur_rg_peak, self.norm_target_lufs);
            (db, NormSource::Tag, norm_db_to_lin(db))
        } else if let Some((lufs, pk)) = self.cur_scanned_lufs {
            let db = normalize_gain_db(lufs, Some(pk), self.norm_target_lufs);
            (db, NormSource::Scan, norm_db_to_lin(db))
        } else if !self.no_save {
            let cached = self.current_path.as_ref().and_then(|p| {
                let end = self
                    .pending_gapless
                    .as_ref()
                    .map_or(self.cur_end_secs, |pg| pg.prev_end_secs);
                let key = loudness::cache_key_for(p, self.cur_start_secs, end);
                loudness::cache_get_key(p, &key)
            });
            if let Some((lufs, pk)) = cached {
                self.cur_scanned_lufs = Some((lufs, pk));
                let db = normalize_gain_db(lufs, Some(pk), self.norm_target_lufs);
                (db, NormSource::Cache, norm_db_to_lin(db))
            } else {
                (0.0, NormSource::Scanning, 1.0)
            }
        } else {
            (0.0, NormSource::Scanning, 1.0)
        };

        self.norm_gain_db = db;
        self.norm_source = src_tag;
        self.norm_gain_target = target_lin;
        if snap_immediate {
            self.norm_gain_cur = target_lin;
        }
        if let Some(ref mut s) = self.stream {
            s.arm_scan_guard(self.norm_source == NormSource::Scanning);
        }
    }

    /// Rebuilds the cached `Arc<SignalPathInfo>` strictly when stream/source/error changes so
    /// 166 Hz `publish()` and 60–144 FPS UI `snapshot()` perform zero heap allocations.
    fn refresh_signal_path(&mut self) {
        let fallback_opt = self.last_error.as_deref().map(str::to_string);
        self.cached_signal_path = match (self.stream.as_ref(), self.source.as_ref()) {
            (Some(s), Some(src)) => Some(Arc::new(s.signal_path_info(src, &fallback_opt))),
            _ => None,
        };
    }

    fn publish(&self, inc_ended: bool, gapless_seq_committed: Option<usize>) {
        let reported_playing = self.playing && self.fade_out.is_none();
        self.playing_flag.store(reported_playing, Ordering::Relaxed);
        let stopping_now = self
            .fade_out
            .as_ref()
            .is_some_and(|fo| fo.action == FadeOutAction::Stop);
        let mut bump_ev = inc_ended || gapless_seq_committed.is_some();
        if let Ok(mut g) = self.shared.lock() {
            if g.is_playing != reported_playing || g.device_lost != self.device_lost {
                bump_ev = true;
            }
            g.applied_gen = self.applied_gen;
            g.is_playing = reported_playing;
            g.is_loaded = self.source.is_some();
            g.device_lost = self.device_lost;
            if let Some(src) = &self.source {
                if stopping_now {
                    g.position_secs = 0.0;
                    let dur = self.current_dur_secs();
                    g.duration_secs = if dur > 0.0 { dur as f32 } else { 0.0 };
                } else if let (Some(pg), Some(s)) = (self.pending_gapless.as_ref(), self.stream.as_ref()) {
                    // During the 115 ms lookahead overlap at Track A's tail, keep progress smoothly on Track A
                    let pad = s.estimated_hw_padding_frames();
                    let rem = (pg.boundary_frames + pad) as f64 / s.out_rate.max(1) as f64;
                    g.position_secs = (pg.prev_dur_secs - rem).max(0.0) as f32;
                    g.duration_secs = if pg.prev_dur_secs > 0.0 {
                        pg.prev_dur_secs as f32
                    } else {
                        0.0
                    };
                } else {
                    let unplayed = self
                        .stream
                        .as_ref()
                        .map(|s| s.total_unplayed_secs(src.sample_rate()))
                        .unwrap_or(0.0);
                    let dur = self.current_dur_secs();
                    g.position_secs =
                        (src.position_secs() - unplayed - self.cur_start_secs).max(0.0) as f32;
                    g.duration_secs = if dur > 0.0 { dur as f32 } else { 0.0 };
                }
            } else {
                g.position_secs = 0.0;
                g.duration_secs = 0.0;
            }
            g.rms = if reported_playing { self.fft.rms } else { 0.0 };
            g.rms_l = if reported_playing { self.fft.rms_l } else { 0.0 };
            g.rms_r = if reported_playing { self.fft.rms_r } else { 0.0 };
            g.clipped = reported_playing && self.fft.clipped;
            g.source_clip_events = self.fft.source_clip_events;
            g.output_clip_events = self.fft.output_clip_events;
            g.fft_sample_rate = self.fft.sample_rate;
            if reported_playing {
                g.bands_db = self.fft.bands_db;
                g.hires_db = self.fft.hires_db;
                g.stereo = self.fft.stereo;
            } else {
                g.bands_db.fill(-120.0);
                g.hires_db.fill(-120.0);
                g.stereo = crate::stereo::StereoFrame::default();
            }
            g.loudness = self.fft.live_loudness.snapshot.clone();
            g.chain_label = Arc::clone(&self.last_chain);
            g.signal_path = self.cached_signal_path.clone();
            g.is_bit_perfect = self.last_bit_perfect;
            g.norm_gain_db = self.norm_gain_db;
            g.norm_source = self.norm_source;
            g.error = self.last_error.clone();
            if inc_ended {
                g.track_ended_gen = g.track_ended_gen.wrapping_add(1);
            }
            if let Some(gseq) = gapless_seq_committed {
                g.gapless_advanced_gen = g.gapless_advanced_gen.wrapping_add(1);
                g.gapless_seq = Some(gseq);
            }
        }
        if bump_ev {
            self.event_gen.fetch_add(1, Ordering::Release);
        }
    }

    fn rewind_unplayed(&mut self) {
        if let (Some(src), Some(s)) = (self.source.as_mut(), self.stream.as_ref()) {
            let unplayed = s.queued_lookahead_secs(src.sample_rate());
            if unplayed > 0.001 {
                src.seek((src.position_secs() - unplayed).max(self.cur_start_secs));
            }
        }
    }

    /// Resets signal-path diagnostics back to idle when no WASAPI stream is open (Stop / EOF).
    fn reset_idle_chain(&mut self) {
        self.last_chain = Arc::from(if self.exclusive {
            "EXCL · IDLE"
        } else {
            "SHARED · IDLE"
        });
        self.last_bit_perfect = false;
        self.last_error = None;
        self.cached_signal_path = None;
    }

    fn open_stream_into_state(&mut self) -> bool {
        let Some(src) = &self.source else {
            self.stream = None;
            self.reset_idle_chain();
            return false;
        };
        match ActiveStream::open(
            self.device_id.as_deref(),
            self.exclusive,
            self.dsd_mode,
            src.sample_rate(),
            src.channels(),
            src.dsd_info(),
        ) {
            Ok((s, warn)) => {
                self.last_chain = Arc::from(s.chain_label.as_str());
                self.last_bit_perfect = s.dsd_wire.is_some();
                self.last_error = warn.map(Arc::from);
                self.stream = Some(s);
                self.refresh_signal_path();
                true
            }
            Err(e) => {
                self.stream = None;
                self.last_chain = Arc::from("OUTPUT ERROR");
                self.last_bit_perfect = false;
                self.last_error = Some(Arc::from(e));
                self.cached_signal_path = None;
                false
            }
        }
    }

    fn arm_fade_in(&mut self, secs: f64) {
        let rate = self.stream.as_ref().map_or(48_000, |s| s.out_rate) as f64;
        let frames = (rate * secs).round().clamp(128.0, 2048.0) as usize;
        self.fade_in_rem = frames;
        self.fade_in_total = frames;
    }

    fn start_fade_out(&mut self, action: FadeOutAction) -> bool {
        if self.last_bit_perfect {
            return false;
        }
        let Some(ref s) = self.stream else {
            return false;
        };
        let fade_frames = ((s.out_rate as f64) * 0.006)
            .round()
            .clamp(128.0, 2048.0) as usize;
        let buf_ms = if s.out_rate > 0 {
            (s.buffer_frames as f64 * 1000.0 / s.out_rate as f64).ceil() as u64
        } else {
            30
        };
        self.fade_out = Some(FadeOutState {
            action,
            rem: fade_frames,
            total: fade_frames,
            drain_rem: None,
            deadline: Instant::now() + Duration::from_millis((buf_ms * 2 + 60).max(95)),
        });
        true
    }

    /// If an eager gapless swap was in-flight (`self.source` already points to Track B while UI
    /// is still on Track A), restores `self.source` and `self.cur_end_secs` back to Track A.
    fn abort_pending_gapless_to_track_a(&mut self) {
        if let Some(pg) = self.pending_gapless.take() {
            self.cur_end_secs = pg.prev_end_secs;
            if let Some(ref path) = self.current_path {
                if let Ok(src) = AudioSource::open(path) {
                    self.source = Some(src);
                }
            }
        }
    }

    /// Commits an in-flight eager gapless swap (`self.source` is already Track B) and rewinds
    /// Track B back to `pg.start_secs`, returning the committed `track_seq` for UI sync.
    fn commit_pending_gapless_early(&mut self) -> Option<usize> {
        let pg = self.pending_gapless.take()?;
        if let Some(ref mut src) = self.source {
            src.seek(pg.start_secs);
        }
        Some(self.commit_gapless_handoff(pg))
    }

    fn finish_stop(&mut self) {
        self.playing = false;
        self.device_lost = false;
        self.was_playing_before_loss = false;
        self.preload_gen.fetch_add(1, Ordering::AcqRel);
        self.preloaded = None;
        self.abort_pending_gapless_to_track_a();
        if let Some(s) = self.stream.take() {
            let _ = s.audio_client.stop_stream();
        }
        self.reset_idle_chain();
        if let Some(ref mut src) = self.source {
            src.seek(self.cur_start_secs);
        }
        self.fft.clear();
        self.fft.reset_clip_counts();
        self.fft.reset_loudness();
    }

    fn spawn_lufs_scan_if_needed(&self) {
        if self.norm_source == NormSource::Scanning
            && self.cur_rg_gain.is_none()
            && self.cur_scanned_lufs.is_none()
        {
            if let Some(ref path) = self.current_path {
                spawn_waveform_scan(
                    path.clone(),
                    self.cur_start_secs,
                    self.cur_end_secs,
                    self.shared.clone(),
                    self.scan_gen.clone(),
                    self.tx.clone(),
                    self.no_save,
                    true,
                );
            }
        }
    }

    fn try_prefill_and_start(&mut self) -> bool {
        let seg_dur = self.current_dur_secs();
        self.arm_fade_in(0.010);
        let (Some(s), Some(src_ref)) = (self.stream.as_mut(), self.source.as_mut()) else {
            return false;
        };
        s.arm_preamble();
        match s.prefill_and_start(
            src_ref,
            &mut self.cur_end_secs,
            seg_dur,
            self.exclusive,
            self.dsd_mode,
            self.norm_on,
            self.norm_target_lufs,
            &mut self.preloaded,
            &mut self.pending_gapless,
            &mut self.volume_cur,
            self.volume,
            &mut self.norm_gain_cur,
            self.norm_gain_target,
            &mut self.fade_in_rem,
            self.fade_in_total,
            &mut self.out_f32,
            &mut self.out_bytes,
            &mut self.fft,
        ) {
            Ok(crossed) => {
                if crossed {
                    if let Some(pg) = self.pending_gapless.take() {
                        let gseq = self.commit_gapless_handoff(pg);
                        self.publish(false, Some(gseq));
                    }
                }
                true
            }
            Err(_) => false,
        }
    }

    fn commit_gapless_handoff(&mut self, pg: PendingGapless) -> usize {
        self.current_path = Some(pg.path.clone());
        self.cur_start_secs = pg.start_secs;
        self.cur_end_secs = pg.end_secs;
        self.cur_rg_gain = pg.rg_gain_db;
        self.cur_rg_peak = pg.rg_peak;
        self.cur_scanned_lufs = pg.scanned_lufs;
        self.fft.reset_clip_counts();
        self.fft.reset_loudness();
        if let (Some(s), Some(src)) = (self.stream.as_mut(), self.source.as_ref()) {
            s.refresh_chain_label(src);
            self.last_chain = Arc::from(s.chain_label.as_str());
            if !src.is_dsd() && (!self.exclusive || s.wasapi_mode.contains("Exclusive")) {
                self.last_error = None;
            }
        }
        self.refresh_signal_path();
        // Gain has already transitioned sample-accurately inside `fill_and_write`;
        // keep any subsequent refinement slewing smoothly.
        self.refresh_norm(false);
        if let Some(ref mut s) = self.stream {
            if self.norm_source == NormSource::Scanning {
                s.active_scan_guard = pg.scan_guard.or_else(|| {
                    Some(ProvisionalLoudnessGuard::new(s.out_rate, s.out_channels))
                });
            } else {
                s.active_scan_guard = None;
            }
        }
        let need_lufs = !self.last_bit_perfect
            && self.cur_rg_gain.is_none()
            && self.cur_scanned_lufs.is_none();
        spawn_waveform_scan(
            pg.path,
            self.cur_start_secs,
            self.cur_end_secs,
            self.shared.clone(),
            self.scan_gen.clone(),
            self.tx.clone(),
            self.no_save,
            need_lufs,
        );
        pg.track_seq
    }

    /// Completes an in-flight anti-click Pause/Stop fade-out cleanly, resetting the WASAPI buffer
    /// so resume never plays stale ping-pong samples and never triggers `AUDCLNT_E_BUFFER_TOO_LARGE`.
    fn finalize_fade_out(&mut self) -> Option<usize> {
        let Some(fo) = self.fade_out.take() else {
            return None;
        };
        self.playing = false;
        match fo.action {
            FadeOutAction::Pause => {
                let gseq = if self.pending_gapless.is_some() {
                    self.commit_pending_gapless_early()
                } else {
                    self.rewind_unplayed();
                    None
                };
                if let Some(ref mut s) = self.stream {
                    let _ = s.audio_client.stop_stream();
                    let _ = s.audio_client.reset_stream();
                    s.reset_resampler();
                    s.needs_prefill = true;
                    s.last_write_t = None;
                }
                self.fft.clear();
                gseq
            }
            FadeOutAction::Stop => {
                self.finish_stop();
                None
            }
        }
    }

    /// Stops & rewinds the active stream, negotiates a fresh WASAPI stream with current
    /// `(device_id, exclusive, dsd_mode)`, recomputes normalization, and resumes smoothly if playing.
    /// Returns any early-committed gapless `track_seq` so the caller can publish it.
    fn reopen_stream_and_resume(&mut self, mark_lost_on_fail: bool) -> Option<usize> {
        let mut gseq = self.finalize_fade_out();
        let was_playing = self.playing || self.was_playing_before_loss;
        let had_stream_or_loss = self.stream.is_some() || self.device_lost || was_playing;
        if self.pending_gapless.is_some() {
            gseq = gseq.or_else(|| self.commit_pending_gapless_early());
        } else {
            self.rewind_unplayed();
        }
        if let Some(s) = self.stream.take() {
            let _ = s.audio_client.stop_stream();
        }
        self.fft.clear();
        self.playing = false;
        self.device_lost = false;
        self.volume_cur = self.volume;
        if mark_lost_on_fail {
            self.was_playing_before_loss = false;
        }

        if self.source.is_some() && had_stream_or_loss {
            let prev_bit_perfect = self.last_bit_perfect;
            let opened = self.open_stream_into_state();
            if !opened && mark_lost_on_fail {
                self.device_lost = true;
                self.was_playing_before_loss = was_playing;
            }
            self.refresh_norm(true);
            if prev_bit_perfect && !self.last_bit_perfect {
                self.spawn_lufs_scan_if_needed();
            }
            if was_playing {
                if self.try_prefill_and_start() {
                    self.playing = true;
                    self.was_playing_before_loss = false;
                } else if mark_lost_on_fail {
                    self.stream = None;
                    self.device_lost = true;
                    self.was_playing_before_loss = true;
                    self.last_chain = Arc::from("DEVICE DISCONNECTED");
                    self.last_error =
                        Some(Arc::from("Audio device disconnected · reconnecting…"));
                    self.cached_signal_path = None;
                }
            }
        } else if self.source.is_some() {
            // Stopped with no active endpoint: update idle chain label without seizing WASAPI Exclusive
            self.reset_idle_chain();
        } else {
            self.last_bit_perfect = false;
            self.last_error = None;
            self.last_chain = Arc::from(if self.exclusive {
                "EXCL · DEFAULT"
            } else {
                "SHARED · DEFAULT"
            });
            self.cached_signal_path = None;
        }
        gseq
    }

    fn handle_cmd(&mut self, cmd: Cmd) -> bool {
        match cmd {
            Cmd::Shutdown => {
                self.preload_gen.fetch_add(1, Ordering::AcqRel);
                let _ = self.finalize_fade_out();
                if let Some(ref s) = self.stream {
                    let _ = s.audio_client.stop_stream();
                }
                return false;
            }
            Cmd::RefreshDevices => {
                if let Ok(mut d) = self.devices.lock() {
                    *d = enumerate_devices();
                }
            }
            Cmd::DefaultDeviceChanged(new_id) => {
                if let Ok(mut d) = self.devices.lock() {
                    *d = enumerate_devices();
                }
                if self.device_id.is_none()
                    && self.source.is_some()
                    && (self.stream.is_some() || self.device_lost)
                {
                    let cur_id = self.stream.as_ref().map(|s| s.device_id_actual.as_str());
                    let changed = match new_id.as_deref() {
                        Some(nid) if !nid.is_empty() => cur_id != Some(nid) || self.device_lost,
                        _ => false,
                    };
                    if changed {
                        // Debounce rapid Windows audio endpoint transitions (e.g. USB DAC init / BT switch)
                        self.pending_default_switch =
                            Some(Instant::now() + Duration::from_millis(160));
                    }
                }
            }
            Cmd::SetVolume(v) => {
                self.volume = v.clamp(0.0, 1.0);
                if !self.playing {
                    self.volume_cur = self.volume;
                }
            }
            Cmd::SetAvSyncOffset(seq, ms) => {
                self.applied_gen = self.applied_gen.max(seq);
                self.av_sync_offset_ms = ms.clamp(-50, 200);
                self.publish(false, None);
            }
            Cmd::SetNormTarget(seq, target_lufs) => {
                self.applied_gen = self.applied_gen.max(seq);
                if target_lufs.is_finite() {
                    self.norm_target_lufs = target_lufs.clamp(-24.0, -9.0);
                }
                self.refresh_norm(false);
                self.publish(false, None);
            }
            Cmd::SetNorm {
                seq,
                rg_gain_db,
                rg_peak,
                norm_on: want,
            } => {
                self.applied_gen = self.applied_gen.max(seq);
                self.norm_on = want;
                self.cur_rg_gain = rg_gain_db;
                self.cur_rg_peak = rg_peak;
                self.refresh_norm(false);
                if self.norm_on && !self.last_bit_perfect {
                    if let (Some(pg), Some(s)) = (self.pending_gapless.as_mut(), self.stream.as_ref()) {
                        if pg.rg_gain_db.is_none()
                            && pg.scanned_lufs.is_none()
                            && pg.scan_guard.is_none()
                        {
                            let mut guard =
                                ProvisionalLoudnessGuard::new(s.out_rate, s.out_channels);
                            let skip_samples = pg.boundary_frames.saturating_mul(s.out_channels);
                            if s.pcm_lookahead.len() > skip_samples {
                                let tail: Vec<f32> =
                                    s.pcm_lookahead.iter().skip(skip_samples).copied().collect();
                                let frames = tail.len() / s.out_channels.max(1);
                                if frames > 0 {
                                    guard.process_interleaved(&tail, frames);
                                }
                            }
                            pg.scan_guard = Some(guard);
                        }
                    }
                }
                self.publish(false, None);
            }
            Cmd::LoudnessReady {
                cache_key,
                lufs,
                peak_db,
            } => {
                let end = self
                    .pending_gapless
                    .as_ref()
                    .map_or(self.cur_end_secs, |pg| pg.prev_end_secs);
                let cur_key = self
                    .current_path
                    .as_ref()
                    .map(|p| loudness_cache_key(p, self.cur_start_secs, end));
                if cur_key.as_ref() == Some(&cache_key) {
                    self.cur_scanned_lufs = Some((lufs, peak_db));
                    self.refresh_norm(false);
                    self.publish(false, None);
                }
            }
            Cmd::LoudnessFailed { cache_key } => {
                let end = self
                    .pending_gapless
                    .as_ref()
                    .map_or(self.cur_end_secs, |pg| pg.prev_end_secs);
                let cur_key = self
                    .current_path
                    .as_ref()
                    .map(|p| loudness_cache_key(p, self.cur_start_secs, end));
                if cur_key.as_ref() == Some(&cache_key)
                    && self.norm_source == NormSource::Scanning
                {
                    self.norm_source = NormSource::Off;
                    self.norm_gain_db = 0.0;
                    self.norm_gain_target = 1.0;
                    if let Some(ref mut s) = self.stream {
                        s.arm_scan_guard(false);
                    }
                    self.publish(false, None);
                }
            }
            Cmd::PreloadNext {
                track_seq,
                path,
                rg_gain_db,
                rg_peak,
                start_secs,
                end_secs,
            } => {
                let already = self
                    .preloaded
                    .as_ref()
                    .is_some_and(|p| p.track_seq == track_seq && p.path == path);
                if !already {
                    // Open & seek next track off the real-time audio thread to avoid
                    // stalling a 10 ms Exclusive hardware period on slow disks / large files.
                    // Also pre-resolve EBU R128 loudness (cache hit or background full scan)
                    // BEFORE gapless handoff so uncached loud tracks never blast at 0.0 dB!
                    let my_gen = self.preload_gen.fetch_add(1, Ordering::AcqRel) + 1;
                    let pg_flag = self.preload_gen.clone();
                    let tx_bg = self.tx.clone();
                    let no_save = self.no_save;
                    let should_prescan =
                        self.norm_on && !self.last_bit_perfect && rg_gain_db.is_none();
                    thread::Builder::new()
                        .name("linverno-preload".into())
                        .spawn(move || {
                            if pg_flag.load(Ordering::Acquire) != my_gen {
                                return;
                            }
                            let cache_key = loudness_cache_key(&path, start_secs, end_secs);
                            let cached_lufs = if !no_save && rg_gain_db.is_none() {
                                loudness::cache_get_key(&path, &cache_key.to_string_lossy())
                            } else {
                                None
                            };
                            let Ok(mut next_src) = AudioSource::open(&path) else {
                                return;
                            };
                            if start_secs > 0.0 {
                                next_src.seek(start_secs);
                            }
                            if pg_flag.load(Ordering::Acquire) != my_gen {
                                return;
                            }
                            let scan_path = path.clone();
                            let _ = tx_bg.send(Cmd::PreloadedReady(
                                my_gen,
                                Box::new(PreloadedTrack {
                                    track_seq,
                                    path,
                                    source: next_src,
                                    rg_gain_db,
                                    rg_peak,
                                    scanned_lufs: cached_lufs,
                                    start_secs,
                                    end_secs,
                                }),
                            ));
                            if should_prescan && cached_lufs.is_none() {
                                if let Some((lufs, peak_db)) = preload_scan_loudness(
                                    &scan_path,
                                    start_secs,
                                    end_secs,
                                    &pg_flag,
                                    my_gen,
                                    no_save,
                                ) {
                                    let _ = tx_bg.send(Cmd::PreloadedLoudnessReady {
                                        req_gen: my_gen,
                                        cache_key,
                                        lufs,
                                        peak_db,
                                    });
                                }
                            }
                        })
                        .ok();
                }
            }
            Cmd::PreloadedReady(req_gen, track) => {
                if self.preload_gen.load(Ordering::Acquire) == req_gen {
                    self.preloaded = Some(*track);
                }
            }
            Cmd::PreloadedLoudnessReady {
                req_gen,
                cache_key,
                lufs,
                peak_db,
            } => {
                if self.preload_gen.load(Ordering::Acquire) == req_gen {
                    if let Some(ref mut pre) = self.preloaded {
                        if loudness_cache_key(&pre.path, pre.start_secs, pre.end_secs) == cache_key
                        {
                            pre.scanned_lufs = Some((lufs, peak_db));
                        }
                    }
                }
                if let Some(ref mut pg) = self.pending_gapless {
                    if loudness_cache_key(&pg.path, pg.start_secs, pg.end_secs) == cache_key {
                        pg.scanned_lufs = Some((lufs, peak_db));
                        pg.scan_guard = None;
                    }
                }
                let cur_key = self
                    .current_path
                    .as_ref()
                    .map(|p| loudness_cache_key(p, self.cur_start_secs, self.cur_end_secs));
                if cur_key.as_ref() == Some(&cache_key) && self.cur_scanned_lufs.is_none() {
                    self.cur_scanned_lufs = Some((lufs, peak_db));
                    self.refresh_norm(false);
                    self.publish(false, None);
                }
            }
            Cmd::ClearPreload => {
                self.preload_gen.fetch_add(1, Ordering::AcqRel);
                self.preloaded = None;
            }
            Cmd::Load {
                seq,
                path,
                auto_play,
                rg_gain_db,
                rg_peak,
                norm_on: want_norm,
                start_secs,
                end_secs,
                initial_pos_secs,
            } => {
                self.applied_gen = self.applied_gen.max(seq);
                let _ = self.finalize_fade_out();
                self.pending_default_switch = None;
                if let Some(s) = self.stream.take() {
                    let _ = s.audio_client.stop_stream();
                }
                self.cached_signal_path = None;
                self.preload_gen.fetch_add(1, Ordering::AcqRel);
                self.preloaded = None;
                self.pending_gapless = None;
                self.playing = false;
                self.device_lost = false;
                self.was_playing_before_loss = false;
                self.volume_cur = self.volume;
                self.fft.clear();
                self.fft.reset_clip_counts();
                self.fft.reset_loudness();
                self.norm_on = want_norm;
                self.cur_rg_gain = rg_gain_db;
                self.cur_rg_peak = rg_peak;
                self.cur_scanned_lufs = None;
                self.cur_start_secs = start_secs.max(0.0);
                self.cur_end_secs = end_secs;

                match AudioSource::open(&path) {
                    Ok(mut src) => {
                        let seek_target = self.cur_start_secs + initial_pos_secs.max(0.0);
                        if seek_target > 0.0 {
                            src.seek(seek_target);
                        }
                        self.current_path = Some(path.clone());
                        self.source = Some(src);
                        if !self.open_stream_into_state() {
                            self.device_lost = true;
                            self.was_playing_before_loss = auto_play;
                        }
                        self.refresh_norm(true);

                        let need_lufs = !self.last_bit_perfect
                            && self.cur_rg_gain.is_none()
                            && self.cur_scanned_lufs.is_none();
                        spawn_waveform_scan(
                            path,
                            self.cur_start_secs,
                            self.cur_end_secs,
                            self.shared.clone(),
                            self.scan_gen.clone(),
                            self.tx.clone(),
                            self.no_save,
                            need_lufs,
                        );

                        if auto_play && self.stream.is_some() {
                            if self.try_prefill_and_start() {
                                self.playing = true;
                            } else {
                                self.stream = None;
                                self.device_lost = true;
                                self.was_playing_before_loss = true;
                                self.last_chain = Arc::from("DEVICE DISCONNECTED");
                                self.last_error =
                                    Some(Arc::from("Audio device disconnected · reconnecting…"));
                                self.cached_signal_path = None;
                            }
                        }
                    }
                    Err(e) => {
                        self.source = None;
                        self.current_path = None;
                        self.last_bit_perfect = false;
                        self.norm_gain_db = 0.0;
                        self.norm_source = NormSource::Off;
                        self.norm_gain_target = 1.0;
                        self.norm_gain_cur = 1.0;
                        self.last_chain = Arc::from("LOAD ERROR");
                        self.last_error = Some(Arc::from(e));
                        self.cached_signal_path = None;
                    }
                }
                self.publish(false, None);
            }
            Cmd::Play(seq) => {
                self.applied_gen = self.applied_gen.max(seq);
                let mut early_gseq = None;
                if let Some(fo) = self.fade_out.take() {
                    if fo.action == FadeOutAction::Pause && self.stream.is_some() {
                        // Resumed mid-ramp: cancel pause fade-out smoothly without stopping WASAPI!
                        self.playing = true;
                        self.arm_fade_in(0.010);
                        self.publish(false, None);
                        return true;
                    } else {
                        self.fade_out = Some(fo);
                        early_gseq = self.finalize_fade_out();
                    }
                }
                if self.source.is_some() && !self.playing {
                    if self.stream.is_none() {
                        let opened = self.open_stream_into_state();
                        self.device_lost = !opened;
                        self.was_playing_before_loss = !opened;
                        self.refresh_norm(true);
                    }
                    if self.stream.is_some() {
                        self.volume_cur = self.volume;
                        if self.try_prefill_and_start() {
                            self.playing = true;
                            self.device_lost = false;
                            self.was_playing_before_loss = false;
                        } else {
                            self.stream = None;
                            self.device_lost = true;
                            self.was_playing_before_loss = true;
                            self.last_chain = Arc::from("DEVICE DISCONNECTED");
                            self.last_error =
                                Some(Arc::from("Audio device disconnected · reconnecting…"));
                            self.cached_signal_path = None;
                        }
                    }
                }
                self.publish(false, early_gseq);
            }
            Cmd::Pause(seq) => {
                self.applied_gen = self.applied_gen.max(seq);
                self.was_playing_before_loss = false;
                if self.fade_out.is_some() {
                    self.publish(false, None);
                    return true;
                }
                let mut early_gseq = None;
                if self.playing {
                    if self.start_fade_out(FadeOutAction::Pause) {
                        self.publish(false, None);
                        return true;
                    }
                    // Bit-perfect DSD pause: rewind & reset WASAPI + lookahead cleanly so resume
                    // re-prefills with aligned DoP markers and fresh preamble (never double-locks).
                    self.playing = false;
                    if self.pending_gapless.is_some() {
                        early_gseq = self.commit_pending_gapless_early();
                    } else {
                        self.rewind_unplayed();
                    }
                    if let Some(ref mut s) = self.stream {
                        let _ = s.audio_client.stop_stream();
                        let _ = s.audio_client.reset_stream();
                        s.reset_resampler();
                        s.needs_prefill = true;
                        s.last_write_t = None;
                    }
                    self.fft.clear();
                }
                self.publish(false, early_gseq);
            }
            Cmd::Stop(seq) => {
                self.applied_gen = self.applied_gen.max(seq);
                self.was_playing_before_loss = false;
                if let Some(ref mut fo) = self.fade_out {
                    fo.action = FadeOutAction::Stop;
                    self.publish(false, None);
                    return true;
                }
                if self.playing && self.start_fade_out(FadeOutAction::Stop) {
                    self.publish(false, None);
                    return true;
                }
                self.finish_stop();
                self.publish(false, None);
            }
            Cmd::Unload(seq) => {
                self.applied_gen = self.applied_gen.max(seq);
                self.fade_out = None;
                self.scan_gen.fetch_add(1, Ordering::AcqRel);
                self.finish_stop();
                self.source = None;
                self.current_path = None;
                self.cur_start_secs = 0.0;
                self.cur_end_secs = None;
                self.cur_rg_gain = None;
                self.cur_rg_peak = None;
                self.cur_scanned_lufs = None;
                self.norm_gain_db = 0.0;
                self.norm_source = NormSource::Off;
                self.norm_gain_target = 1.0;
                self.norm_gain_cur = 1.0;
                if let Ok(mut g) = self.shared.lock() {
                    g.waveform = Arc::new(crate::waveform::WaveformData::empty());
                    g.waveform_version = g.waveform_version.wrapping_add(1);
                    g.wave_scanning = false;
                }
                self.publish(false, None);
            }
            Cmd::Seek(seq, secs) => {
                self.applied_gen = self.applied_gen.max(seq);
                let early_gseq = self.finalize_fade_out();
                self.abort_pending_gapless_to_track_a();
                if let Some(ref mut src) = self.source {
                    let mut target = self.cur_start_secs + secs.max(0.0);
                    if let Some(end) = self.cur_end_secs {
                        target = target.min((end - 0.005).max(self.cur_start_secs));
                    }
                    src.seek(target);
                    if let Some(ref mut s) = self.stream {
                        s.reset_resampler();
                        s.arm_preamble();
                        if !self.playing {
                            let _ = s.audio_client.reset_stream();
                            s.needs_prefill = true;
                            s.last_write_t = None;
                        }
                    }
                    self.arm_fade_in(0.005);
                    self.fft.clear();
                    self.fft.reset_loudness();
                }
                self.publish(false, early_gseq);
            }
            Cmd::SetExclusive(seq, want) => {
                self.applied_gen = self.applied_gen.max(seq);
                let mut gseq = None;
                if self.exclusive != want {
                    self.exclusive = want;
                    gseq = self.reopen_stream_and_resume(false);
                }
                self.publish(false, gseq);
            }
            Cmd::SetDsdMode(seq, want_mode) => {
                self.applied_gen = self.applied_gen.max(seq);
                let mut gseq = None;
                if self.dsd_mode != want_mode {
                    self.dsd_mode = want_mode;
                    if self.source.as_ref().is_some_and(|s| s.is_dsd()) {
                        gseq = self.reopen_stream_and_resume(false);
                    }
                }
                self.publish(false, gseq);
            }
            Cmd::SelectDevice(seq, id) => {
                self.applied_gen = self.applied_gen.max(seq);
                self.pending_default_switch = None;
                self.device_id = id;
                let gseq = if self.current_path.is_some() && self.source.is_some() {
                    self.reopen_stream_and_resume(true)
                } else {
                    self.reopen_stream_and_resume(false)
                };
                self.publish(false, gseq);
            }
        }
        true
    }

    fn try_reconnect_lost_device(&mut self) {
        let fresh = enumerate_devices();
        if let Ok(mut d) = self.devices.lock() {
            *d = fresh;
        }
        if self.open_stream_into_state() {
            self.refresh_norm(true);
            if self.was_playing_before_loss {
                if self.try_prefill_and_start() {
                    self.playing = true;
                    self.device_lost = false;
                    self.was_playing_before_loss = false;
                } else {
                    self.stream = None;
                    self.device_lost = true;
                    self.last_chain = Arc::from("DEVICE DISCONNECTED");
                    self.last_error =
                        Some(Arc::from("Audio device disconnected · reconnecting…"));
                    self.cached_signal_path = None;
                }
            } else {
                self.device_lost = false;
            }
            self.publish(false, None);
        }
    }

    fn apply_pending_default_switch(&mut self) {
        self.pending_default_switch = None;
        if self.device_id.is_some()
            || self.source.is_none()
            || (self.stream.is_none() && !self.device_lost)
        {
            return;
        }
        let default_id = DeviceEnumerator::new()
            .ok()
            .and_then(|en| en.get_default_device(Direction::Render).ok())
            .and_then(|d| d.get_id().ok());
        let cur_id = self.stream.as_ref().map(|s| s.device_id_actual.as_str());
        if let Some(ref def_id) = default_id {
            if cur_id != Some(def_id.as_str()) || self.device_lost {
                let gseq = self.reopen_stream_and_resume(true);
                self.publish(false, gseq);
            }
        }
    }

    fn tick_active_playback(&mut self) {
        if self
            .fade_out
            .as_ref()
            .is_some_and(|fo| Instant::now() >= fo.deadline)
        {
            let gseq = self.finalize_fade_out();
            self.publish(false, gseq);
            return;
        }

        let mut ended = false;
        let mut lost = false;
        let mut fade_out_done = false;
        let mut fade_written_frames = 0_usize;
        let mut fade_buf_frames = 0_usize;
        let mut gapless_committed: Option<usize> = None;
        let mut crossed_pg: Option<PendingGapless> = None;
        let seg_dur = self.current_dur_secs();
        let fade_total = self.fade_out.as_ref().map_or(0, |fo| fo.total);
        let mut fade_rem = self.fade_out.as_ref().map_or(0, |fo| fo.rem);
        let was_fade_zero = fade_total > 0 && fade_rem == 0;

        let fft_on = self.fft_active.load(Ordering::Relaxed);
        let interval_ms = if fft_on {
            self.analysis_interval_ms
                .load(Ordering::Relaxed)
                .clamp(4, 16) as u64
        } else {
            // Window hidden/minimized: sleep cleanly on WASAPI buffer events instead of 250 Hz polls
            50
        };

        if let (Some(s), Some(src)) = (self.stream.as_mut(), self.source.as_mut()) {
            let wait_ms = interval_ms
                .saturating_sub(self.last_fft_t.elapsed().as_millis() as u64)
                .clamp(1, interval_ms) as u32;
            let should_write = if let Some(ref ev) = s.event {
                let signaled = ev.wait_for_event(wait_ms).is_ok();
                should_write_after_wait(s.is_exclusive_events, signaled)
            } else {
                thread::sleep(Duration::from_millis(wait_ms.min(4) as u64));
                true
            };

            if should_write {
                match s.audio_client.get_available_space_in_frames() {
                    Ok(avail) => {
                        let avail = avail as usize;
                        if avail > 0 {
                            match s.fill_and_write(
                                src,
                                &mut self.cur_end_secs,
                                seg_dur,
                                self.exclusive,
                                self.dsd_mode,
                                self.norm_on,
                                self.norm_target_lufs,
                                false,
                                &mut self.preloaded,
                                &mut self.pending_gapless,
                                avail,
                                &mut self.volume_cur,
                                self.volume,
                                &mut self.norm_gain_cur,
                                self.norm_gain_target,
                                &mut self.fade_in_rem,
                                self.fade_in_total,
                                &mut fade_rem,
                                fade_total,
                                &mut self.out_f32,
                                &mut self.out_bytes,
                                &mut self.fft,
                            ) {
                                Ok((eof, crossed)) => {
                                    s.last_write_t = Some(Instant::now());
                                    if fade_total > 0 {
                                        fade_written_frames = avail;
                                        fade_buf_frames = s.buffer_frames.max(avail);
                                    } else {
                                        if crossed {
                                            crossed_pg = self.pending_gapless.take();
                                        }
                                        if eof {
                                            ended = true;
                                        }
                                    }
                                }
                                Err(_) => lost = true,
                            }
                        }
                    }
                    Err(_) => lost = true,
                }
            } else if s.is_exclusive_events
                && s.last_write_t
                    .is_some_and(|t| t.elapsed() >= Duration::from_millis(1500))
                && (s.audio_client.get_current_padding().is_err()
                    || s.last_write_t
                        .is_some_and(|t| t.elapsed() >= Duration::from_millis(2000)))
            {
                lost = true;
            }
        }

        if let Some(ref mut fo) = self.fade_out {
            fo.rem = fade_rem;
            if fade_written_frames > 0 && fo.rem == 0 {
                if !was_fade_zero {
                    // Ramp just finished writing; drain buffered frames ahead of it so ramp reaches DAC
                    fo.drain_rem = Some(fade_buf_frames);
                } else if let Some(rem_d) = fo.drain_rem {
                    let next_d = rem_d.saturating_sub(fade_written_frames);
                    fo.drain_rem = Some(next_d);
                    if next_d == 0 {
                        fade_out_done = true;
                    }
                } else {
                    fade_out_done = true;
                }
            }
        }
        if fade_out_done {
            let gseq = self.finalize_fade_out();
            self.publish(false, gseq);
            return;
        }

        if let Some(pg) = crossed_pg {
            gapless_committed = Some(self.commit_gapless_handoff(pg));
        }

        if !lost
            && self.fade_out.is_none()
            && (self.last_fft_t.elapsed() >= Duration::from_millis(interval_ms)
                || gapless_committed.is_some())
        {
            if let Some(ref s) = self.stream {
                let full = self.fft_active.load(Ordering::Relaxed);
                let want_stereo = full && self.stereo_active.load(Ordering::Relaxed);
                let want_hires = full && self.hires_active.load(Ordering::Relaxed);
                let want_lufs = full && self.lufs_active.load(Ordering::Relaxed);
                let lag = s.fft_lag_samples(self.av_sync_offset_ms);
                self.fft
                    .compute_with_flags(s.fft_rate, lag, full, want_hires, want_lufs);
                if want_stereo {
                    self.fft.compute_stereo(s.fft_rate, lag);
                }
                self.last_fft_t = Instant::now();
                self.publish(false, gapless_committed);
            }
        }

        if lost {
            if self.fade_out.is_some() {
                let gseq = self.finalize_fade_out();
                self.publish(false, gseq);
                return;
            }
            let early_gseq = if self.pending_gapless.is_some() {
                self.commit_pending_gapless_early()
            } else {
                self.rewind_unplayed();
                None
            };
            if let Some(s) = self.stream.take() {
                let _ = s.audio_client.stop_stream();
            }
            self.playing = false;
            self.device_lost = true;
            self.was_playing_before_loss = true;
            self.fft.clear();
            self.last_error = Some(Arc::from("Audio device disconnected · waiting for reconnect…"));
            self.last_chain = Arc::from("DEVICE DISCONNECTED");
            self.cached_signal_path = None;
            self.last_bit_perfect = false;
            if let Ok(mut d) = self.devices.lock() {
                *d = enumerate_devices();
            }
            self.publish(false, early_gseq);
        } else if ended {
            self.playing = false;
            self.was_playing_before_loss = false;
            if let Some(s) = self.stream.take() {
                let _ = s.audio_client.stop_stream();
            }
            self.reset_idle_chain();
            self.pending_gapless = None;
            if let Some(ref mut src) = self.source {
                src.seek(self.cur_start_secs);
            }
            self.fft.clear();
            self.publish(true, None);
        }
    }

    fn run(mut self) {
        let _ = initialize_mta();
        let _mmcss_guard = MmcssGuard::enter_pro_audio();

        if let Ok(mut d) = self.devices.lock() {
            *d = enumerate_devices();
        }

        // Register Windows IMMNotificationClient so `System Default` seamlessly follows newly
        // plugged-in DACs / Windows default endpoint changes and keeps the device list fresh.
        let _dev_notif = DeviceEnumerator::new().ok().and_then(|en| {
            let mut cbs = DeviceEventCallbacks::new();
            let tx_def = self.tx.clone();
            cbs.set_default_device_callback(move |dir, role, id| {
                if dir == Direction::Render && role == Role::Console {
                    let _ = tx_def.send(Cmd::DefaultDeviceChanged(id));
                }
            });
            let tx_add = self.tx.clone();
            cbs.set_device_added_callback(move |_| {
                let _ = tx_add.send(Cmd::RefreshDevices);
            });
            let tx_rem = self.tx.clone();
            cbs.set_device_removed_callback(move |_| {
                let _ = tx_rem.send(Cmd::RefreshDevices);
            });
            let tx_st = self.tx.clone();
            cbs.set_device_state_callback(move |_, _| {
                let _ = tx_st.send(Cmd::RefreshDevices);
            });
            en.register_notification_callback(cbs).ok()
        });

        loop {
            if self
                .pending_default_switch
                .is_some_and(|deadline| Instant::now() >= deadline)
            {
                self.apply_pending_default_switch();
            }

            // - Active playback / fade-out drain: non-blocking command poll (WASAPI event paces tick)
            // - Pending System Default hot-switch debounce: short wait until debounce matures
            // - Disconnected device recovery: wake every 800 ms to probe device reconnection
            // - Normal idle/paused: block completely on channel (0.0% CPU!)
            let cmd_opt = if self.playing && self.stream.is_some() {
                self.rx.try_recv().ok()
            } else if let Some(deadline) = self.pending_default_switch {
                let wait = deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(200));
                match self.rx.recv_timeout(wait) {
                    Ok(c) => Some(c),
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        self.apply_pending_default_switch();
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            } else if self.device_lost && self.source.is_some() {
                match self.rx.recv_timeout(Duration::from_millis(800)) {
                    Ok(c) => Some(c),
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        self.try_reconnect_lost_device();
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            } else {
                match self.rx.recv() {
                    Ok(c) => Some(c),
                    Err(_) => break,
                }
            };

            if let Some(cmd) = cmd_opt {
                if !self.handle_cmd(cmd) {
                    break;
                }
                continue;
            }

            if self.playing {
                self.tick_active_playback();
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn audio_thread_main(
    rx: mpsc::Receiver<Cmd>,
    tx: mpsc::Sender<Cmd>,
    shared: Arc<Mutex<AudioSnapshot>>,
    devices: Arc<Mutex<Vec<AudioDeviceInfo>>>,
    fft_active: Arc<AtomicBool>,
    stereo_active: Arc<AtomicBool>,
    hires_active: Arc<AtomicBool>,
    lufs_active: Arc<AtomicBool>,
    analysis_interval_ms: Arc<AtomicU32>,
    scan_gen: Arc<AtomicU64>,
    playing_flag: Arc<AtomicBool>,
    event_gen: Arc<AtomicU64>,
    volume: f32,
    exclusive: bool,
    dsd_mode: DsdMode,
    device_id: Option<String>,
    norm_on: bool,
    norm_target_lufs: f64,
    av_sync_offset_ms: i32,
    no_save: bool,
) {
    PlaybackWorker::new(
        rx,
        tx,
        shared,
        devices,
        fft_active,
        stereo_active,
        hires_active,
        lufs_active,
        analysis_interval_ms,
        scan_gen,
        playing_flag,
        event_gen,
        volume,
        exclusive,
        dsd_mode,
        device_id,
        norm_on,
        norm_target_lufs,
        av_sync_offset_ms,
        no_save,
    )
    .run();
}

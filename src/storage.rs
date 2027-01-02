use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};
use std::time::{Duration, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::audio::loudness::DEFAULT_TARGET_LUFS;
use crate::tags::TrackMeta;

fn default_norm_target() -> f64 {
    DEFAULT_TARGET_LUFS
}

fn default_analyzer_view() -> String {
    "spectrum".to_string()
}

fn default_split_spectrum_style() -> String {
    "bars".to_string()
}

fn default_language() -> String {
    "en".to_string()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub dark: bool,
    #[serde(default = "default_language")]
    pub language: String,
    pub volume_pct: f32,
    pub db_floor: f32,
    #[serde(default = "default_analyzer_view")]
    pub analyzer_view: String,
    #[serde(default = "default_split_spectrum_style")]
    pub split_spectrum_style: String,
    pub fps_cap: u32,
    pub exclusive: bool,
    pub dsd_mode: String,
    pub norm_on: bool,
    #[serde(default)]
    pub norm_album_mode: bool,
    #[serde(default = "default_norm_target")]
    pub norm_target_lufs: f64,
    pub av_sync_offset_ms: i32,
    pub order_idx: u8,
    pub sort_idx: u8,
    pub device_id: Option<String>,
    pub last_dir: Option<PathBuf>,
    // Persisted window geometry (logical/screen coordinates validated against active monitors)
    pub win_x: Option<f32>,
    pub win_y: Option<f32>,
    pub win_w: Option<f32>,
    pub win_h: Option<f32>,
    pub win_maximized: bool,
    // Remember last active track & playback position across restarts
    pub last_track_key: Option<String>,
    pub last_pos_secs: f32,
    // Optional Windows system tray behavior (hide window to notification area on minimize)
    #[serde(default)]
    pub minimize_to_tray: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            dark: true,
            language: default_language(),
            volume_pct: 80.0,
            db_floor: -72.0,
            analyzer_view: default_analyzer_view(),
            split_spectrum_style: default_split_spectrum_style(),
            fps_cap: 60,
            exclusive: false,
            dsd_mode: "DoP".to_string(),
            norm_on: false,
            norm_album_mode: false,
            norm_target_lufs: DEFAULT_TARGET_LUFS,
            av_sync_offset_ms: 0,
            order_idx: 0,
            sort_idx: 0,
            device_id: None,
            last_dir: None,
            win_x: None,
            win_y: None,
            win_w: None,
            win_h: None,
            win_maximized: false,
            last_track_key: None,
            last_pos_secs: 0.0,
            minimize_to_tray: false,
        }
    }
}

impl AppSettings {
    /// Clamps and repairs any non-finite or out-of-range numeric settings loaded from disk.
    pub fn sanitized(mut self) -> Self {
        self.volume_pct = if self.volume_pct.is_finite() {
            self.volume_pct.clamp(0.0, 100.0)
        } else {
            80.0
        };
        self.db_floor = if self.db_floor.is_finite() {
            self.db_floor.clamp(-120.0, -48.0)
        } else {
            -72.0
        };
        self.norm_target_lufs = if self.norm_target_lufs.is_finite() {
            self.norm_target_lufs.clamp(-24.0, -9.0)
        } else {
            DEFAULT_TARGET_LUFS
        };
        self.av_sync_offset_ms = self.av_sync_offset_ms.clamp(-50, 200);
        self.last_pos_secs = if self.last_pos_secs.is_finite() {
            self.last_pos_secs.max(0.0)
        } else {
            0.0
        };
        if !self.win_x.is_some_and(f32::is_finite)
            || !self.win_y.is_some_and(f32::is_finite)
            || !self.win_w.is_some_and(|w| w.is_finite() && w >= 400.0)
            || !self.win_h.is_some_and(|h| h.is_finite() && h >= 300.0)
        {
            self.win_x = None;
            self.win_y = None;
            self.win_w = None;
            self.win_h = None;
        }
        self
    }
}

pub fn data_dir() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let base = dirs::config_dir()
            .or_else(dirs::data_local_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        let dir = base.join("Linverno");
        let _ = fs::create_dir_all(&dir);
        dir
    })
    .clone()
}

/// Returns `(mtime_secs, file_size)` for cache validation across tags, waveform & loudness stores.
pub fn file_sig(path: &Path) -> Option<(u64, u64)> {
    let md = fs::metadata(path).ok()?;
    let mtime = md
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some((mtime, md.len()))
}

/// Atomically writes `bytes` to `path` via a unique sibling `.tmp` file + `rename` so sudden exit
/// or power loss never leaves a half-written JSON/binary cache file on disk.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir)?;
    }
    let pid = std::process::id();
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("linverno");
    let tmp = path.with_file_name(format!(".{file_name}.{pid}.{seq}.tmp"));

    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.flush()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }

    if let Err(first_err) = fs::rename(&tmp, path) {
        // Brief retry in case Windows Defender momentarily scans the newly written temp file.
        std::thread::sleep(std::time::Duration::from_millis(12));
        if fs::rename(&tmp, path).is_err() {
            let _ = fs::remove_file(&tmp);
            return Err(first_err);
        }
    }
    Ok(())
}

pub fn load_settings() -> AppSettings {
    let p = data_dir().join("settings.json");
    fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str::<AppSettings>(&s).ok())
        .unwrap_or_default()
        .sanitized()
}

pub fn save_settings(settings: &AppSettings) {
    let p = data_dir().join("settings.json");
    if let Ok(json) = serde_json::to_string_pretty(settings) {
        let _ = atomic_write(&p, json.as_bytes());
    }
}

struct SettingsWriter {
    tx: mpsc::Sender<AppSettings>,
    pending: Arc<(Mutex<usize>, Condvar)>,
}

static SETTINGS_WRITER: OnceLock<SettingsWriter> = OnceLock::new();

fn settings_writer() -> &'static SettingsWriter {
    SETTINGS_WRITER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<AppSettings>();
        let pending = Arc::new((Mutex::new(0_usize), Condvar::new()));
        let pend_bg = pending.clone();
        let _ = std::thread::Builder::new()
            .name("linverno-settings-io".into())
            .spawn(move || {
                while let Ok(mut latest) = rx.recv() {
                    let mut batch = 1_usize;
                    while let Ok(newer) = rx.try_recv() {
                        latest = newer;
                        batch += 1;
                    }
                    save_settings(&latest);
                    let (lock, cv) = &*pend_bg;
                    if let Ok(mut cnt) = lock.lock() {
                        *cnt = cnt.saturating_sub(batch);
                        if *cnt == 0 {
                            cv.notify_all();
                        }
                    }
                }
            });
        SettingsWriter { tx, pending }
    })
}

/// Non-blocking settings persistence for periodic checkpoints & UI interaction: coalesces rapid
/// updates on a single dedicated background writer thread so the UI thread never stalls on disk I/O.
pub fn save_settings_async(settings: AppSettings) {
    let w = settings_writer();
    let (lock, _) = &*w.pending;
    if let Ok(mut cnt) = lock.lock() {
        *cnt += 1;
    }
    if w.tx.send(settings).is_err() {
        if let Ok(mut cnt) = lock.lock() {
            *cnt = cnt.saturating_sub(1);
        }
    }
}

/// Waits briefly on clean window close so the latest queued `settings.json` write finishes
/// without racing the background writer thread.
pub fn flush_settings_saves() {
    let Some(w) = SETTINGS_WRITER.get() else {
        return;
    };
    let (lock, cv) = &*w.pending;
    if let Ok(mut cnt) = lock.lock() {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while *cnt > 0 {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            if rem.is_zero() {
                break;
            }
            match cv.wait_timeout(cnt, rem) {
                Ok((g, _)) => cnt = g,
                Err(_) => break,
            }
        }
    }
}

pub const DEFAULT_PLAYLIST_ID: &str = "default";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedPlaylist {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub tracks: Vec<TrackMeta>,
    #[serde(default)]
    pub sort_idx: u8,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlaylistsStore {
    pub active_id: String,
    pub playlists: Vec<SavedPlaylist>,
}

impl PlaylistsStore {
    pub fn single_default(tracks: Vec<TrackMeta>, sort_idx: u8) -> Self {
        Self {
            active_id: DEFAULT_PLAYLIST_ID.to_string(),
            playlists: vec![SavedPlaylist {
                id: DEFAULT_PLAYLIST_ID.to_string(),
                name: String::new(),
                tracks,
                sort_idx,
            }],
        }
    }

    pub fn sanitized(mut self) -> Self {
        let mut seen_ids = std::collections::HashSet::new();
        self.playlists.retain_mut(|pl| {
            let trimmed = pl.id.trim();
            if trimmed.is_empty() {
                return false;
            }
            if trimmed.len() != pl.id.len() {
                pl.id = trimmed.to_string();
            }
            seen_ids.insert(pl.id.clone())
        });
        if self.playlists.is_empty() {
            return Self::single_default(Vec::new(), 0);
        }
        if !self.playlists.iter().any(|p| p.id == self.active_id) {
            self.active_id = self.playlists[0].id.clone();
        }
        self
    }
}

pub fn load_library() -> Vec<TrackMeta> {
    let p = data_dir().join("library.json");
    fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<TrackMeta>>(&s).ok())
        .unwrap_or_default()
}

/// Loads all saved local playlists from `playlists.json`, transparently migrating legacy single-list
/// `library.json` installations on first run.
pub fn load_playlists(default_sort_idx: u8) -> PlaylistsStore {
    let p = data_dir().join("playlists.json");
    if let Ok(raw) = fs::read_to_string(&p) {
        if let Ok(store) = serde_json::from_str::<PlaylistsStore>(&raw) {
            if !store.playlists.is_empty() {
                return store.sanitized();
            }
        }
    }
    PlaylistsStore::single_default(load_library(), default_sort_idx)
}

pub fn save_playlists(store: &PlaylistsStore) {
    let p = data_dir().join("playlists.json");
    if let Ok(json) = serde_json::to_string(store) {
        let _ = atomic_write(&p, json.as_bytes());
    }
}

struct PlaylistsWriter {
    tx: mpsc::Sender<PlaylistsStore>,
    pending: Arc<(Mutex<usize>, Condvar)>,
}

static PLAYLISTS_WRITER: OnceLock<PlaylistsWriter> = OnceLock::new();

fn playlists_writer() -> &'static PlaylistsWriter {
    PLAYLISTS_WRITER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<PlaylistsStore>();
        let pending = Arc::new((Mutex::new(0_usize), Condvar::new()));
        let pend_bg = pending.clone();
        let _ = std::thread::Builder::new()
            .name("linverno-playlists-io".into())
            .spawn(move || {
                while let Ok(mut latest) = rx.recv() {
                    let mut batch = 1_usize;
                    while let Ok(newer) = rx.try_recv() {
                        latest = newer;
                        batch += 1;
                    }
                    save_playlists(&latest);
                    let (lock, cv) = &*pend_bg;
                    if let Ok(mut cnt) = lock.lock() {
                        *cnt = cnt.saturating_sub(batch);
                        if *cnt == 0 {
                            cv.notify_all();
                        }
                    }
                }
            });
        PlaylistsWriter { tx, pending }
    })
}

/// Non-blocking multi-playlist persistence: coalesces rapid edits onto a dedicated background thread
/// so switching/importing/deleting playlists stays 0 ms stall-free even with 10,000+ tracks.
pub fn save_playlists_async(store: PlaylistsStore) {
    let w = playlists_writer();
    let (lock, _) = &*w.pending;
    if let Ok(mut cnt) = lock.lock() {
        *cnt += 1;
    }
    if w.tx.send(store).is_err() {
        if let Ok(mut cnt) = lock.lock() {
            *cnt = cnt.saturating_sub(1);
        }
    }
}

/// Waits briefly on clean window close so any in-flight background `playlists.json` write finishes.
pub fn flush_playlists_saves() {
    let Some(w) = PLAYLISTS_WRITER.get() else {
        return;
    };
    let (lock, cv) = &*w.pending;
    if let Ok(mut cnt) = lock.lock() {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while *cnt > 0 {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            if rem.is_zero() {
                break;
            }
            match cv.wait_timeout(cnt, rem) {
                Ok((g, _)) => cnt = g,
                Err(_) => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_replaces_existing_file_cleanly() {
        let dir = std::env::temp_dir().join(format!(
            "linverno_atomic_test_{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        let target = dir.join("settings.json");

        atomic_write(&target, b"{\"v\":1}").expect("first write");
        assert_eq!(fs::read_to_string(&target).unwrap(), "{\"v\":1}");

        atomic_write(&target, b"{\"v\":2,\"ok\":true}").expect("overwrite");
        assert_eq!(fs::read_to_string(&target).unwrap(), "{\"v\":2,\"ok\":true}");

        // No stray .tmp files left behind
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "stray temp files: {leftovers:?}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_settings_sanitized_clamps_corrupt_values() {
        let bad = AppSettings {
            volume_pct: f32::NAN,
            db_floor: -45.0,
            win_w: Some(100.0),
            win_h: Some(f32::INFINITY),
            win_x: Some(f32::NAN),
            win_y: Some(120.0),
            last_pos_secs: -5.0,
            norm_target_lufs: -2.0,
            av_sync_offset_ms: 999,
            ..AppSettings::default()
        };
        let s = bad.sanitized();
        assert_eq!(s.volume_pct, 80.0);
        assert_eq!(s.db_floor, -48.0);
        assert_eq!(s.win_w, None);
        assert_eq!(s.win_h, None);
        assert_eq!(s.win_x, None);
        assert_eq!(s.win_y, None);
        assert_eq!(s.last_pos_secs, 0.0);
        assert_eq!(s.norm_target_lufs, -9.0);
        assert_eq!(s.av_sync_offset_ms, 200);
    }

    #[test]
    fn playlists_store_sanitizes_duplicates_and_repairs_missing_active_id() {
        let raw = PlaylistsStore {
            active_id: "missing".to_string(),
            playlists: vec![
                SavedPlaylist {
                    id: "  ".to_string(),
                    name: "Bad".to_string(),
                    tracks: Vec::new(),
                    sort_idx: 0,
                },
                SavedPlaylist {
                    id: "p1".to_string(),
                    name: "Classical".to_string(),
                    tracks: Vec::new(),
                    sort_idx: 2,
                },
                SavedPlaylist {
                    id: "p1".to_string(),
                    name: "Duplicate".to_string(),
                    tracks: Vec::new(),
                    sort_idx: 0,
                },
            ],
        };
        let clean = raw.sanitized();
        assert_eq!(clean.playlists.len(), 1);
        assert_eq!(clean.active_id, "p1");
        assert_eq!(clean.playlists[0].name, "Classical");

        let empty = PlaylistsStore {
            active_id: "none".to_string(),
            playlists: Vec::new(),
        }
        .sanitized();
        assert_eq!(empty.playlists.len(), 1);
        assert_eq!(empty.active_id, DEFAULT_PLAYLIST_ID);
    }
}

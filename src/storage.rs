use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::audio::loudness::DEFAULT_TARGET_LUFS;
use crate::tags::TrackMeta;

fn default_norm_target() -> f64 {
    DEFAULT_TARGET_LUFS
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub dark: bool,
    pub volume_pct: f32,
    pub db_floor: f32,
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
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            dark: true,
            volume_pct: 80.0,
            db_floor: -72.0,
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
        }
    }
}

pub fn data_dir() -> PathBuf {
    let base = dirs::config_dir()
        .or_else(dirs::data_local_dir)
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("Linverno");
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn load_settings() -> AppSettings {
    let p = data_dir().join("settings.json");
    fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_settings(settings: &AppSettings) {
    let p = data_dir().join("settings.json");
    if let Ok(json) = serde_json::to_string_pretty(settings) {
        let _ = fs::write(p, json);
    }
}

pub fn load_library() -> Vec<TrackMeta> {
    let p = data_dir().join("library.json");
    fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<TrackMeta>>(&s).ok())
        .unwrap_or_default()
}

pub fn save_library(tracks: &[TrackMeta]) {
    let p = data_dir().join("library.json");
    if let Ok(json) = serde_json::to_string(tracks) {
        let _ = fs::write(p, json);
    }
}

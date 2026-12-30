use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use gpui_kit::*;

use crate::fonts::{mono_canvas_font, shape_canvas_line};
use crate::library::fmt_time;
use crate::storage::{atomic_write, data_dir, file_sig};
use crate::theme::{Palette, lerp_color};
use crate::ui::{lerp_f32, paint_hover_pill, pal_darkness};

/// High-resolution waveform envelope (2000 bins, matching Avalonia's studio-grade scrub bar).
pub const WAVE_BINS: usize = 2000;

#[derive(Clone)]
pub struct WaveformData {
    pub peak: Vec<f32>,
    pub rms: Vec<f32>,
    pub valid_bins: usize,
}

impl WaveformData {
    pub fn empty() -> Self {
        Self {
            peak: vec![0.0; WAVE_BINS],
            rms: vec![0.0; WAVE_BINS],
            valid_bins: 0,
        }
    }
}

// ── Persisted Waveform Envelope Disk Cache (`waveforms.bin`, deflate-compressed) ──

const WAVE_CACHE_MAGIC: &[u8; 4] = b"LVWV";
const WAVE_CACHE_VER: u32 = 1;

#[derive(Clone)]
struct WaveCacheEntry {
    mtime_secs: u64,
    size: u64,
    peak_u8: Vec<u8>,
    rms_u8: Vec<u8>,
}

struct WaveCacheState {
    loaded: bool,
    map: HashMap<String, WaveCacheEntry>,
}

static WAVE_CACHE: OnceLock<Mutex<WaveCacheState>> = OnceLock::new();
static WAVE_CACHE_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn wave_cache_lock() -> &'static Mutex<WaveCacheState> {
    WAVE_CACHE.get_or_init(|| {
        Mutex::new(WaveCacheState {
            loaded: false,
            map: HashMap::new(),
        })
    })
}

const MAX_WAVE_CACHE_ENTRIES: usize = 4096;

fn wave_cache_path() -> PathBuf {
    data_dir().join("waveforms.bin")
}

fn prune_wave_cache(map: &mut HashMap<String, WaveCacheEntry>, max_entries: usize) {
    if map.len() <= max_entries {
        return;
    }
    let mut keys: Vec<(String, u64)> = map
        .iter()
        .map(|(k, v)| (k.clone(), v.mtime_secs))
        .collect();
    keys.sort_by_key(|(_, m)| *m);
    let drop_n = map.len().saturating_sub(max_entries);
    for (k, _) in keys.into_iter().take(drop_n) {
        map.remove(&k);
    }
}

fn serialize_wave_cache(map: &HashMap<String, WaveCacheEntry>) -> Option<Vec<u8>> {
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(WAVE_CACHE_MAGIC).ok()?;
    enc.write_all(&WAVE_CACHE_VER.to_le_bytes()).ok()?;
    enc.write_all(&(map.len() as u32).to_le_bytes()).ok()?;
    for (key, entry) in map {
        if entry.peak_u8.len() != WAVE_BINS || entry.rms_u8.len() != WAVE_BINS {
            continue;
        }
        let kb = key.as_bytes();
        enc.write_all(&(kb.len() as u32).to_le_bytes()).ok()?;
        enc.write_all(kb).ok()?;
        enc.write_all(&entry.mtime_secs.to_le_bytes()).ok()?;
        enc.write_all(&entry.size.to_le_bytes()).ok()?;
        enc.write_all(&entry.peak_u8).ok()?;
        enc.write_all(&entry.rms_u8).ok()?;
    }
    enc.finish().ok()
}

fn deserialize_wave_cache(compressed: &[u8]) -> Option<HashMap<String, WaveCacheEntry>> {
    let mut dec = DeflateDecoder::new(compressed);
    let mut raw = Vec::new();
    dec.read_to_end(&mut raw).ok()?;
    if raw.len() < 12 || &raw[0..4] != WAVE_CACHE_MAGIC {
        return None;
    }
    let ver = u32::from_le_bytes(raw[4..8].try_into().ok()?);
    if ver != WAVE_CACHE_VER {
        return None;
    }
    let count = u32::from_le_bytes(raw[8..12].try_into().ok()?) as usize;
    let mut pos = 12_usize;
    let mut map = HashMap::with_capacity(count.min(16_384));
    for _ in 0..count {
        if pos + 4 > raw.len() {
            break;
        }
        let klen = u32::from_le_bytes(raw[pos..pos + 4].try_into().ok()?) as usize;
        pos += 4;
        if pos + klen + 16 + WAVE_BINS * 2 > raw.len() {
            break;
        }
        let key = String::from_utf8(raw[pos..pos + klen].to_vec()).ok()?;
        pos += klen;
        let mtime_secs = u64::from_le_bytes(raw[pos..pos + 8].try_into().ok()?);
        pos += 8;
        let size = u64::from_le_bytes(raw[pos..pos + 8].try_into().ok()?);
        pos += 8;
        let peak_u8 = raw[pos..pos + WAVE_BINS].to_vec();
        pos += WAVE_BINS;
        let rms_u8 = raw[pos..pos + WAVE_BINS].to_vec();
        pos += WAVE_BINS;
        map.insert(
            key,
            WaveCacheEntry {
                mtime_secs,
                size,
                peak_u8,
                rms_u8,
            },
        );
    }
    Some(map)
}

fn ensure_wave_cache_loaded(state: &mut WaveCacheState) {
    if state.loaded {
        return;
    }
    state.loaded = true;
    if let Ok(bytes) = fs::read(wave_cache_path()) {
        if let Some(m) = deserialize_wave_cache(&bytes) {
            state.map = m;
        }
    }
}

pub fn cache_get(backing_path: &Path, cache_key: &str) -> Option<WaveformData> {
    let (mtime, size) = file_sig(backing_path)?;
    let key = cache_key.to_ascii_lowercase();
    let mut g = wave_cache_lock().lock().ok()?;
    ensure_wave_cache_loaded(&mut g);
    let e = g.map.get(&key)?;
    if e.mtime_secs != mtime
        || e.size != size
        || e.peak_u8.len() != WAVE_BINS
        || e.rms_u8.len() != WAVE_BINS
    {
        return None;
    }
    let peak = e.peak_u8.iter().map(|&b| b as f32 / 255.0).collect();
    let rms = e.rms_u8.iter().map(|&b| b as f32 / 255.0).collect();
    Some(WaveformData {
        peak,
        rms,
        valid_bins: WAVE_BINS,
    })
}

pub fn cache_put(backing_path: &Path, cache_key: &str, data: &WaveformData) {
    if data.valid_bins < WAVE_BINS
        || data.peak.len() != WAVE_BINS
        || data.rms.len() != WAVE_BINS
    {
        return;
    }
    let Some((mtime_secs, size)) = file_sig(backing_path) else {
        return;
    };
    let peak_u8: Vec<u8> = data
        .peak
        .iter()
        .map(|&v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
        .collect();
    let rms_u8: Vec<u8> = data
        .rms
        .iter()
        .map(|&v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
        .collect();
    let key = cache_key.to_ascii_lowercase();
    if let Ok(mut g) = wave_cache_lock().lock() {
        ensure_wave_cache_loaded(&mut g);
        g.map.insert(
            key,
            WaveCacheEntry {
                mtime_secs,
                size,
                peak_u8,
                rms_u8,
            },
        );
        prune_wave_cache(&mut g.map, MAX_WAVE_CACHE_ENTRIES);
    } else {
        return;
    }

    // Snapshot the map under `WAVE_CACHE`, then deflate-compress & persist outside the lock so
    // real-time track switches / gapless handoffs never stall behind zlib deflate or disk I/O.
    let wlock = WAVE_CACHE_WRITE_LOCK.get_or_init(|| Mutex::new(()));
    if let Ok(_wg) = wlock.lock() {
        let map_snapshot = wave_cache_lock().lock().ok().map(|g| g.map.clone());
        if let Some(bytes) = map_snapshot.and_then(|m| serialize_wave_cache(&m)) {
            let p = wave_cache_path();
            let _ = atomic_write(&p, &bytes);
        }
    }
}

/// Builds a symmetric closed envelope polygon spanning column slice `[col_start, col_end)`.
fn build_symmetric_wave_path(
    ox: f32,
    mid_y: f32,
    heights: &[f32],
    col_start: usize,
    col_end: usize,
) -> Option<gpui_kit::Path> {
    if col_end <= col_start || col_end > heights.len() {
        return None;
    }
    let mut pb = PathBuilder::fill();
    let x_first = ox + col_start as f32;
    let x_last = ox + col_end as f32;
    pb.move_to(point(px(x_first), px(mid_y - heights[col_start])));
    for (i, &h) in heights[col_start..col_end].iter().enumerate() {
        pb.line_to(point(px(ox + (col_start + i) as f32 + 0.5), px(mid_y - h)));
    }
    pb.line_to(point(px(x_last), px(mid_y - heights[col_end - 1])));
    pb.line_to(point(px(x_last), px(mid_y + heights[col_end - 1])));
    for (i, &h) in heights[col_start..col_end].iter().enumerate().rev() {
        pb.line_to(point(px(ox + (col_start + i) as f32 + 0.5), px(mid_y + h)));
    }
    pb.line_to(point(px(x_first), px(mid_y + heights[col_start])));
    pb.close();
    pb.build().ok()
}

/// Builds either the upper (`sign = -1.0`) or lower (`sign = +1.0`) half-envelope polygon
/// spanning `[0, col_end)` so top/bottom amber peak gradients apply cleanly in 1 GPU draw call.
fn build_half_wave_path(
    ox: f32,
    mid_y: f32,
    heights: &[f32],
    col_end: usize,
    sign: f32,
) -> Option<gpui_kit::Path> {
    if col_end == 0 || col_end > heights.len() {
        return None;
    }
    let mut pb = PathBuilder::fill();
    pb.move_to(point(px(ox), px(mid_y)));
    pb.line_to(point(px(ox), px(mid_y + sign * heights[0])));
    for (i, &h) in heights[..col_end].iter().enumerate() {
        pb.line_to(point(px(ox + i as f32 + 0.5), px(mid_y + sign * h)));
    }
    pb.line_to(point(px(ox + col_end as f32), px(mid_y + sign * heights[col_end - 1])));
    pb.line_to(point(px(ox + col_end as f32), px(mid_y)));
    pb.close();
    pb.build().ok()
}

/// Cached per-column downsampled waveform heights, prefix maxima, AND pre-built GPU polygon
/// paths for the active `(play_col, ox, mid_y)` geometry (turns ~95–99% of high-FPS playback
/// frames into O(1) cached path clones with zero polygon construction!).
struct WaveColumnsCache {
    version: u64,
    valid_bins: usize,
    cols: usize,
    max_half_bits: u32,
    pk_heights: Vec<f32>,
    rm_heights: Vec<f32>,
    prefix_max_pk: Vec<f32>,
    prefix_max_rm: Vec<f32>,
    path_key: Option<(usize, u32, u32)>,
    played_pk_top: Option<gpui_kit::Path>,
    played_pk_bot: Option<gpui_kit::Path>,
    played_rm_top: Option<gpui_kit::Path>,
    played_rm_bot: Option<gpui_kit::Path>,
    unplayed_pk: Option<gpui_kit::Path>,
    unplayed_rm: Option<gpui_kit::Path>,
}

struct LevelLabelCache {
    color_bits: [u32; 4],
    scale_bits: u32,
    l_line: Rc<ShapedLine>,
    r_line: Rc<ShapedLine>,
}

thread_local! {
    static WAVE_COLS_CACHE: RefCell<Option<WaveColumnsCache>> = const { RefCell::new(None) };
    static LEVEL_LABEL_CACHE: RefCell<Option<LevelLabelCache>> = const { RefCell::new(None) };
}

/// High-density 1px-stride symmetric dual-layer waveform scrub bar rendered via batched GPU
/// `PathBuilder::fill()` + `paint_path()` (at most 6 GPU draw calls instead of ~3,000 quads/frame):
/// - Smooth vertical gradient (frost cyan center → warm amber tips on high peaks > 0.72)
/// - Dual-layer outer peak (translucent) + inner RMS core (crisp)
/// - Interactive hover vertical hairline + floating `Roboto Mono` timestamp preview pill
#[allow(clippy::too_many_arguments)]
pub fn render_waveform_canvas(
    data: Arc<WaveformData>,
    waveform_version: u64,
    progress: f32,
    duration_secs: f32,
    hover_ratio: Option<f32>,
    has_track: bool,
    pal: Palette,
    bounds_slot: Rc<Cell<Option<Bounds<Pixels>>>>,
) -> impl IntoElement {
    let progress = if progress.is_finite() {
        progress.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let duration_secs = if duration_secs.is_finite() {
        duration_secs.max(0.0)
    } else {
        0.0
    };
    let hover_ratio = hover_ratio.filter(|v| v.is_finite());

    canvas(
        move |bounds, _window, _cx| {
            bounds_slot.set(Some(bounds));
            bounds
        },
        move |bounds, _, window, cx| {
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            if w <= 8.0 || h <= 6.0 {
                return;
            }
            let d = pal_darkness(pal);
            let ox: f32 = bounds.origin.x.into();
            let oy: f32 = bounds.origin.y.into();
            let ox_snap = ox.floor();
            let mid_y = (oy + h * 0.5).floor();
            let max_half = (h * 0.5 - 2.0).max(4.0);

            // Subtle zero centerline
            window.paint_quad(fill(
                Bounds::new(point(px(ox_snap), px(mid_y)), size(px(w), px(1.0))),
                pal.line.alpha(0.65),
            ));

            if !has_track {
                return;
            }

            let total_bins = data.peak.len().min(data.rms.len());
            let valid = data.valid_bins.min(total_bins);
            if total_bins > 0 && valid > 0 {
                let cols = (w.floor() as usize).max(1);
                let play_col = ((progress * cols as f32).round() as usize).min(cols);
                let max_half_bits = max_half.to_bits();

                WAVE_COLS_CACHE.with(|cell| {
                    let mut cache_opt = cell.borrow_mut();
                    let need_rebuild = cache_opt.as_ref().is_none_or(|c| {
                        c.version != waveform_version
                            || c.valid_bins != valid
                            || c.cols != cols
                            || c.max_half_bits != max_half_bits
                    });
                    if need_rebuild {
                        let mut pk_heights = Vec::with_capacity(cols);
                        let mut rm_heights = Vec::with_capacity(cols);
                        let mut prefix_max_pk = Vec::with_capacity(cols);
                        let mut prefix_max_rm = Vec::with_capacity(cols);
                        let mut run_pk = 0.0_f32;
                        let mut run_rm = 0.0_f32;

                        for k in 0..cols {
                            let b0 = (k * total_bins) / cols;
                            let mut b1 = ((k + 1) * total_bins) / cols;
                            if b1 <= b0 {
                                b1 = (b0 + 1).min(total_bins);
                            }
                            if b0 >= valid {
                                break;
                            }
                            let b_end = b1.min(valid);
                            let mut pk = 0.0_f32;
                            let mut sum_sq = 0.0_f64;
                            for b in b0..b_end {
                                let bp = data.peak[b];
                                let br = data.rms[b];
                                let bp = if bp.is_finite() { bp.clamp(0.0, 1.0) } else { 0.0 };
                                let br = if br.is_finite() { br.clamp(0.0, 1.0) } else { 0.0 };
                                if bp > pk {
                                    pk = bp;
                                }
                                sum_sq += (br as f64) * (br as f64);
                            }
                            let rm = (sum_sq / (b_end - b0).max(1) as f64).sqrt() as f32;
                            let pk_h = (pk * max_half).max(1.0);
                            let rm_ratio = (rm * 1.15).min(pk);
                            let rm_h = (rm_ratio * max_half).max(0.75);
                            if pk > run_pk {
                                run_pk = pk;
                            }
                            if rm_ratio > run_rm {
                                run_rm = rm_ratio;
                            }
                            pk_heights.push(pk_h);
                            rm_heights.push(rm_h);
                            prefix_max_pk.push(run_pk);
                            prefix_max_rm.push(run_rm);
                        }
                        *cache_opt = Some(WaveColumnsCache {
                            version: waveform_version,
                            valid_bins: valid,
                            cols,
                            max_half_bits,
                            pk_heights,
                            rm_heights,
                            prefix_max_pk,
                            prefix_max_rm,
                            path_key: None,
                            played_pk_top: None,
                            played_pk_bot: None,
                            played_rm_top: None,
                            played_rm_bot: None,
                            unplayed_pk: None,
                            unplayed_rm: None,
                        });
                    }

                    let cached = cache_opt.as_mut().unwrap();
                    let valid_cols = cached.pk_heights.len();
                    let played_cols = play_col.min(valid_cols);
                    let pkey = (played_cols, ox_snap.to_bits(), mid_y.to_bits());
                    if cached.path_key != Some(pkey) {
                        let pk_h = &cached.pk_heights;
                        let rm_h = &cached.rm_heights;
                        cached.played_pk_top = (played_cols > 0)
                            .then(|| build_half_wave_path(ox_snap, mid_y, pk_h, played_cols, -1.0))
                            .flatten();
                        cached.played_pk_bot = (played_cols > 0)
                            .then(|| build_half_wave_path(ox_snap, mid_y, pk_h, played_cols, 1.0))
                            .flatten();
                        cached.played_rm_top = (played_cols > 0)
                            .then(|| build_half_wave_path(ox_snap, mid_y, rm_h, played_cols, -1.0))
                            .flatten();
                        cached.played_rm_bot = (played_cols > 0)
                            .then(|| build_half_wave_path(ox_snap, mid_y, rm_h, played_cols, 1.0))
                            .flatten();
                        cached.unplayed_pk = (valid_cols > played_cols)
                            .then(|| {
                                build_symmetric_wave_path(ox_snap, mid_y, pk_h, played_cols, valid_cols)
                            })
                            .flatten();
                        cached.unplayed_rm = (valid_cols > played_cols)
                            .then(|| {
                                build_symmetric_wave_path(ox_snap, mid_y, rm_h, played_cols, valid_cols)
                            })
                            .flatten();
                        cached.path_key = Some(pkey);
                    }

                    let (max_played_pk, max_played_rm) = if played_cols > 0 {
                        (
                            cached.prefix_max_pk[played_cols - 1],
                            cached.prefix_max_rm[played_cols - 1],
                        )
                    } else {
                        (0.0, 0.0)
                    };

                    let outer_alpha = lerp_f32(0.44, 0.46, d);
                    let core_alpha = lerp_f32(0.92, 0.94, d);
                    let un_outer = pal.wave_unplayed.alpha(lerp_f32(0.42, 0.45, d));
                    let un_core = pal.wave_unplayed_rms.alpha(lerp_f32(0.80, 0.84, d));

                    let played_fill = |max_ratio: f32, alpha: f32, is_top: bool| -> Background {
                        if max_ratio <= 0.72 {
                            pal.accent.alpha(alpha).into()
                        } else {
                            let t = ((max_ratio - 0.72) / 0.28).clamp(0.0, 1.0);
                            let tip = lerp_color(pal.accent, pal.amber, t * 0.85).alpha(alpha);
                            let base = pal.accent.alpha(alpha);
                            let knee = ((max_ratio - 0.72) / max_ratio).clamp(0.08, 0.48);
                            if is_top {
                                linear_gradient(
                                    180.0,
                                    linear_color_stop(tip, 0.0),
                                    linear_color_stop(base, knee),
                                )
                            } else {
                                linear_gradient(
                                    180.0,
                                    linear_color_stop(base, 1.0 - knee),
                                    linear_color_stop(tip, 1.0),
                                )
                            }
                        }
                    };

                    // 1. Played envelope (up to 4 cached GPU paths: outer/core × top/bottom)
                    if let Some(ref p) = cached.played_pk_top {
                        window.paint_path(p.clone(), played_fill(max_played_pk, outer_alpha, true));
                    }
                    if let Some(ref p) = cached.played_pk_bot {
                        window.paint_path(p.clone(), played_fill(max_played_pk, outer_alpha, false));
                    }
                    if let Some(ref p) = cached.played_rm_top {
                        window.paint_path(p.clone(), played_fill(max_played_rm, core_alpha, true));
                    }
                    if let Some(ref p) = cached.played_rm_bot {
                        window.paint_path(p.clone(), played_fill(max_played_rm, core_alpha, false));
                    }

                    // 2. Unplayed envelope (2 cached symmetric GPU paths)
                    if let Some(ref p) = cached.unplayed_pk {
                        window.paint_path(p.clone(), un_outer);
                    }
                    if let Some(ref p) = cached.unplayed_rm {
                        window.paint_path(p.clone(), un_core);
                    }
                });

                // Crisp 2px playhead needle
                let play_x = (ox_snap + play_col as f32).clamp(ox_snap, ox_snap + w - 2.0);
                window.paint_quad(fill(
                    Bounds::new(point(px(play_x), px(oy + 1.0)), size(px(2.0), px(h - 2.0))),
                    pal.amber,
                ));
            }

            // Hover / drag hairline + floating Roboto Mono timestamp preview pill
            if let Some(hr) = hover_ratio {
                let hr = hr.clamp(0.0, 1.0);
                let hx = (ox_snap + hr * w).round().clamp(ox_snap, ox_snap + w - 1.0);
                window.paint_quad(fill(
                    Bounds::new(point(px(hx), px(oy + 1.0)), size(px(1.0), px(h - 2.0))),
                    pal.text.alpha(lerp_f32(0.62, 0.72, d)),
                ));

                if duration_secs > 0.0 {
                    let preview_txt = fmt_time(duration_secs * hr);
                    let font = mono_canvas_font(window, FontWeight::BOLD);
                    let shaped = shape_canvas_line(window, preview_txt, 10.5, &font, pal.text);
                    let tw: f32 = shaped.width.into();
                    let pill_w = tw + 10.0;
                    let pill_x = (hx - pill_w * 0.5).clamp(ox + 2.0, ox + w - pill_w - 2.0);
                    paint_hover_pill(
                        window,
                        cx,
                        &shaped,
                        pill_x,
                        oy + 2.0,
                        5.0,
                        16.0,
                        3.0,
                        1.5,
                        pal,
                        d,
                    );
                }
            }
        },
    )
    .size_full()
}

/// Compact dual-rail stereo L / R studio metering bar with recessed glass troughs,
/// segmented LED graduation notches, and crisp floating peak-hold needles.
pub fn render_level_meter(
    level_l: f32,
    level_r: f32,
    peak_l: f32,
    peak_r: f32,
    pal: Palette,
) -> impl IntoElement {
    let clamp01 = |v: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
    let level_l = clamp01(level_l);
    let level_r = clamp01(level_r);
    let peak_l = clamp01(peak_l);
    let peak_r = clamp01(peak_r);
    canvas(
        move |bounds, _window, _cx| bounds,
        move |bounds, _, window, cx| {
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            if w <= 18.0 || h <= 8.0 {
                return;
            }
            let d = pal_darkness(pal);
            let ox: f32 = bounds.origin.x.into();
            let oy: f32 = bounds.origin.y.into();

            let label_w = 12.0_f32;
            let bar_x = ox + label_w;
            let bar_w = (w - label_w).max(6.0);
            let gap = 3.0_f32;
            let rail_h = ((h - gap) * 0.5).max(4.0);

            let trough_top = lerp_color(
                lerp_color(pal.line, pal.track_bg, 0.25),
                lerp_color(pal.bg, pal.track_bg, 0.20),
                d,
            );
            let trough_bot = lerp_color(
                lerp_color(pal.track_bg, pal.panel, 0.35),
                lerp_color(pal.track_bg, pal.panel, 0.20),
                d,
            );
            let notch_col = lerp_color(pal.panel, pal.bg, d).alpha(lerp_f32(0.62, 0.55, d));
            let inner_lip_col =
                lerp_color(rgb(0x0d253f).into(), Hsla::black(), d).alpha(lerp_f32(0.14, 0.34, d));

            let lbl_col = pal.muted.alpha(0.85);
            let color_bits = [
                lbl_col.h.to_bits(),
                lbl_col.s.to_bits(),
                lbl_col.l.to_bits(),
                lbl_col.a.to_bits(),
            ];
            let scale_bits = window.scale_factor().to_bits();
            let (l_line, r_line) = LEVEL_LABEL_CACHE.with(|cell| {
                let mut guard = cell.borrow_mut();
                if let Some(ref c) = *guard {
                    if c.color_bits == color_bits && c.scale_bits == scale_bits {
                        return (c.l_line.clone(), c.r_line.clone());
                    }
                }
                let font = mono_canvas_font(window, FontWeight::BOLD);
                let l_line = Rc::new(shape_canvas_line(window, "L", 8.5, &font, lbl_col));
                let r_line = Rc::new(shape_canvas_line(window, "R", 8.5, &font, lbl_col));
                *guard = Some(LevelLabelCache {
                    color_bits,
                    scale_bits,
                    l_line: l_line.clone(),
                    r_line: r_line.clone(),
                });
                (l_line, r_line)
            });

            for (idx, (shaped, lvl, pk)) in [
                (&l_line, level_l, peak_l),
                (&r_line, level_r, peak_r),
            ]
            .into_iter()
            .enumerate()
            {
                let ry = oy + idx as f32 * (rail_h + gap);
                let r = px(rail_h * 0.45);

                // Micro channel label aligned cleanly to rail centerline (cached ShapedLine)
                let _ = shaped.paint(
                    point(px(ox), px(ry + (rail_h - 10.0) * 0.5)),
                    px(10.0),
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );

                // Recessed trough
                window.paint_quad(PaintQuad {
                    bounds: Bounds::new(point(px(bar_x), px(ry)), size(px(bar_w), px(rail_h))),
                    corner_radii: Corners::all(r),
                    background: linear_gradient(
                        180.0,
                        linear_color_stop(trough_top, 0.0),
                        linear_color_stop(trough_bot, 1.0),
                    ),
                    border_widths: Edges::default(),
                    border_color: transparent_black(),
                    border_style: BorderStyle::Solid,
                });

                let inner_x = bar_x + 1.0;
                let inner_y = ry + 1.0;
                let inner_w = (bar_w - 2.0).max(0.0);
                let inner_h = (rail_h - 2.0).max(1.5);
                let ir = px(inner_h * 0.45);

                // Subtle upper cavity shadow
                window.paint_quad(PaintQuad {
                    bounds: Bounds::new(
                        point(px(bar_x + 1.0), px(ry + 0.5)),
                        size(px((bar_w - 2.0).max(1.0)), px(1.5)),
                    ),
                    corner_radii: Corners::all(px(1.0)),
                    background: inner_lip_col.into(),
                    border_widths: Edges::default(),
                    border_color: transparent_black(),
                    border_style: BorderStyle::Solid,
                });

                if lvl > 0.002 && inner_w > 2.0 {
                    let fw = (inner_w * lvl).max(inner_h * 0.6).min(inner_w);
                    let end_col = if lvl > 0.78 {
                        let t = ((lvl - 0.78) / 0.22).clamp(0.0, 1.0);
                        lerp_color(pal.accent, pal.amber, t * 0.90)
                    } else {
                        pal.accent
                    };
                    let grad = linear_gradient(
                        90.0,
                        linear_color_stop(pal.accent_dim, 0.0),
                        linear_color_stop(end_col, 1.0),
                    );
                    window.paint_quad(PaintQuad {
                        bounds: Bounds::new(
                            point(px(inner_x), px(inner_y)),
                            size(px(fw), px(inner_h)),
                        ),
                        corner_radii: Corners::all(ir),
                        background: grad,
                        border_widths: Edges::default(),
                        border_color: transparent_black(),
                        border_style: BorderStyle::Solid,
                    });
                    // Subtle glass specular glaze along top half
                    let shine_h = (inner_h * 0.42).max(1.0);
                    window.paint_quad(PaintQuad {
                        bounds: Bounds::new(
                            point(px(inner_x + 0.5), px(inner_y)),
                            size(px((fw - 1.0).max(1.0)), px(shine_h)),
                        ),
                        corner_radii: Corners::all(px(shine_h * 0.5)),
                        background: Hsla::white().alpha(lerp_f32(0.38, 0.25, d)).into(),
                        border_widths: Edges::default(),
                        border_color: transparent_black(),
                        border_style: BorderStyle::Solid,
                    });
                }

                // Segmented LED graduation notches
                let segments = ((inner_w / 10.0).round() as usize).clamp(8, 24);
                for s in 1..segments {
                    let nx = (inner_x + (inner_w * s as f32 / segments as f32)).round();
                    window.paint_quad(fill(
                        Bounds::new(point(px(nx), px(inner_y)), size(px(1.0), px(inner_h))),
                        notch_col,
                    ));
                }

                // Floating peak-hold needle (only when peak clearly sits ahead of live level or active)
                if pk > 0.015 && inner_w > 4.0 {
                    let px_x = (inner_x + (inner_w * pk).min(inner_w - 2.0)).round();
                    let pk_col = if pk > 0.78 {
                        pal.amber
                    } else {
                        lerp_color(pal.accent, Hsla::white(), lerp_f32(0.15, 0.55, d))
                    };
                    window.paint_quad(PaintQuad {
                        bounds: Bounds::new(
                            point(px(px_x), px(inner_y)),
                            size(px(2.0), px(inner_h)),
                        ),
                        corner_radii: Corners::all(px(0.8)),
                        background: pk_col.into(),
                        border_widths: Edges::default(),
                        border_color: transparent_black(),
                        border_style: BorderStyle::Solid,
                    });
                }
            }
        },
    )
    .h(px(17.0))
    .w_full()
}

#[cfg(test)]
mod tests {
    use super::{
        WAVE_BINS, WaveCacheEntry, deserialize_wave_cache, prune_wave_cache, serialize_wave_cache,
    };
    use std::collections::HashMap;

    #[test]
    fn waveform_cache_roundtrip_preserves_bins_within_quantization_step() {
        let mut map = HashMap::new();
        let peak_u8: Vec<u8> = (0..WAVE_BINS).map(|i| ((i * 37) % 256) as u8).collect();
        let rms_u8: Vec<u8> = (0..WAVE_BINS).map(|i| ((i * 17) % 200) as u8).collect();
        map.insert(
            "e:\\music\\vivaldi\\winter.dsf".to_string(),
            WaveCacheEntry {
                mtime_secs: 1_756_017_962,
                size: 1_534_641_767,
                peak_u8: peak_u8.clone(),
                rms_u8: rms_u8.clone(),
            },
        );
        let blob = serialize_wave_cache(&map).expect("serialize");
        let parsed = deserialize_wave_cache(&blob).expect("deserialize");
        let entry = parsed
            .get("e:\\music\\vivaldi\\winter.dsf")
            .expect("entry present");
        assert_eq!(entry.mtime_secs, 1_756_017_962);
        assert_eq!(entry.size, 1_534_641_767);
        assert_eq!(entry.peak_u8, peak_u8);
        assert_eq!(entry.rms_u8, rms_u8);
    }

    #[test]
    fn waveform_cache_prunes_oldest_entries_beyond_cap() {
        let mut map = HashMap::new();
        for i in 0..10_u64 {
            map.insert(
                format!("track_{i}.flac"),
                WaveCacheEntry {
                    mtime_secs: 100 + i,
                    size: 1024,
                    peak_u8: vec![0; WAVE_BINS],
                    rms_u8: vec![0; WAVE_BINS],
                },
            );
        }
        prune_wave_cache(&mut map, 4);
        assert_eq!(map.len(), 4);
        for kept in 6..10_u64 {
            assert!(map.contains_key(&format!("track_{kept}.flac")));
        }
    }
}

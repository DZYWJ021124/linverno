use std::cell::Cell;
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use gpui_kit::*;

use crate::fonts::FONT_MONO;
use crate::library::fmt_time;
use crate::theme::Palette;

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

fn wave_cache_lock() -> &'static Mutex<WaveCacheState> {
    WAVE_CACHE.get_or_init(|| {
        Mutex::new(WaveCacheState {
            loaded: false,
            map: HashMap::new(),
        })
    })
}

fn wave_cache_path() -> PathBuf {
    let base = dirs::config_dir()
        .or_else(dirs::data_local_dir)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("Linverno").join("waveforms.bin")
}

fn wave_file_sig(path: &Path) -> Option<(u64, u64)> {
    let md = fs::metadata(path).ok()?;
    let mtime = md
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some((mtime, md.len()))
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
    let (mtime, size) = wave_file_sig(backing_path)?;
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
    let Some((mtime_secs, size)) = wave_file_sig(backing_path) else {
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
        let p = wave_cache_path();
        if let Some(dir) = p.parent() {
            let _ = fs::create_dir_all(dir);
        }
        if let Some(bytes) = serialize_wave_cache(&g.map) {
            let _ = fs::write(&p, bytes);
        }
    }
}

/// High-density 1px-stride symmetric dual-layer waveform scrub bar:
/// - Exact 1-logical-pixel integer column stride (zero uneven spacing / Moiré aliasing)
/// - Smooth vertical gradient (frost cyan center → warm amber tips on high peaks)
/// - Dual-layer outer peak (translucent) + inner RMS core (crisp)
/// - Interactive hover vertical hairline + floating `Roboto Mono` timestamp preview pill
#[allow(clippy::too_many_arguments)]
pub fn render_waveform_canvas(
    data: Arc<WaveformData>,
    progress: f32,
    duration_secs: f32,
    hover_ratio: Option<f32>,
    has_track: bool,
    pal: Palette,
    bounds_slot: Rc<Cell<Option<Bounds<Pixels>>>>,
) -> impl IntoElement {
    let progress = progress.clamp(0.0, 1.0);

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

                let outer_alpha = if pal.dark { 0.46 } else { 0.44 };
                let core_alpha = if pal.dark { 0.94 } else { 0.92 };
                let un_outer = pal.wave_unplayed.alpha(if pal.dark { 0.45 } else { 0.42 });
                let un_core = pal.wave_unplayed_rms.alpha(if pal.dark { 0.84 } else { 0.80 });

                let played_top_grad = |pk_ratio: f32, alpha: f32| -> Background {
                    if pk_ratio <= 0.72 {
                        pal.accent.alpha(alpha).into()
                    } else {
                        let t = ((pk_ratio - 0.72) / 0.28).clamp(0.0, 1.0);
                        let tip = lerp_hsla(pal.accent, pal.amber, t * 0.85).alpha(alpha);
                        let base = pal.accent.alpha(alpha);
                        linear_gradient(
                            180.0,
                            linear_color_stop(tip, 0.0),
                            linear_color_stop(base, 0.48),
                        )
                    }
                };

                let played_bot_grad = |pk_ratio: f32, alpha: f32| -> Background {
                    if pk_ratio <= 0.72 {
                        pal.accent.alpha(alpha).into()
                    } else {
                        let t = ((pk_ratio - 0.72) / 0.28).clamp(0.0, 1.0);
                        let tip = lerp_hsla(pal.accent, pal.amber, t * 0.85).alpha(alpha);
                        let base = pal.accent.alpha(alpha);
                        linear_gradient(
                            180.0,
                            linear_color_stop(base, 0.52),
                            linear_color_stop(tip, 1.0),
                        )
                    }
                };

                for k in 0..cols {
                    let b0 = (k * total_bins) / cols;
                    let mut b1 = ((k + 1) * total_bins) / cols;
                    if b1 <= b0 {
                        b1 = (b0 + 1).min(total_bins);
                    }
                    if b0 >= valid {
                        continue;
                    }
                    let b_end = b1.min(valid);
                    let mut pk = 0.0_f32;
                    let mut sum_sq = 0.0_f64;
                    for b in b0..b_end {
                        let bp = data.peak[b];
                        let br = data.rms[b];
                        if bp > pk {
                            pk = bp;
                        }
                        sum_sq += (br as f64) * (br as f64);
                    }
                    let rm = (sum_sq / (b_end - b0).max(1) as f64).sqrt() as f32;
                    let pk_h = (pk * max_half).max(1.0);
                    let rm_h = (rm * max_half * 1.15).min(pk_h).max(0.75);
                    let bx = ox_snap + k as f32;
                    let played = k < play_col;

                    if played {
                        window.paint_quad(fill(
                            Bounds::new(point(px(bx), px(mid_y - pk_h)), size(px(1.0), px(pk_h))),
                            played_top_grad(pk, outer_alpha),
                        ));
                        window.paint_quad(fill(
                            Bounds::new(point(px(bx), px(mid_y)), size(px(1.0), px(pk_h))),
                            played_bot_grad(pk, outer_alpha),
                        ));
                        let rm_ratio = (rm * 1.15).min(pk);
                        window.paint_quad(fill(
                            Bounds::new(point(px(bx), px(mid_y - rm_h)), size(px(1.0), px(rm_h))),
                            played_top_grad(rm_ratio, core_alpha),
                        ));
                        window.paint_quad(fill(
                            Bounds::new(point(px(bx), px(mid_y)), size(px(1.0), px(rm_h))),
                            played_bot_grad(rm_ratio, core_alpha),
                        ));
                    } else {
                        window.paint_quad(fill(
                            Bounds::new(
                                point(px(bx), px(mid_y - pk_h)),
                                size(px(1.0), px(pk_h * 2.0)),
                            ),
                            un_outer,
                        ));
                        window.paint_quad(fill(
                            Bounds::new(
                                point(px(bx), px(mid_y - rm_h)),
                                size(px(1.0), px(rm_h * 2.0)),
                            ),
                            un_core,
                        ));
                    }
                }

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
                    pal.text.alpha(if pal.dark { 0.72 } else { 0.62 }),
                ));

                if duration_secs > 0.0 {
                    let preview_txt = fmt_time(duration_secs * hr);
                    let mut font = window.text_style().font();
                    font.family = FONT_MONO.into();
                    font.weight = FontWeight::BOLD;
                    let run = TextRun {
                        len: preview_txt.len(),
                        font,
                        color: pal.text,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let shaped =
                        window
                            .text_system()
                            .shape_line(preview_txt.into(), px(10.5), &[run], None);
                    let tw: f32 = shaped.width.into();
                    let pill_w = tw + 10.0;
                    let pill_h = 16.0_f32;
                    let pill_x = (hx - pill_w * 0.5).clamp(ox + 2.0, ox + w - pill_w - 2.0);
                    let pill_y = oy + 2.0;

                    window.paint_quad(PaintQuad {
                        bounds: Bounds::new(
                            point(px(pill_x), px(pill_y)),
                            size(px(pill_w), px(pill_h)),
                        ),
                        corner_radii: Corners::all(px(3.0)),
                        background: pal.panel.alpha(0.94).into(),
                        border_widths: Edges::all(px(1.0)),
                        border_color: pal.accent.alpha(0.55),
                        border_style: BorderStyle::Solid,
                    });
                    let _ = shaped.paint(
                        point(px(pill_x + 5.0), px(pill_y + 1.5)),
                        px(13.0),
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                }
            }
        },
    )
    .size_full()
}

fn lerp_hsla(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let ar = a.to_rgb();
    let br = b.to_rgb();
    let t = t.clamp(0.0, 1.0);
    Rgba {
        r: ar.r + (br.r - ar.r) * t,
        g: ar.g + (br.g - ar.g) * t,
        b: ar.b + (br.b - ar.b) * t,
        a: ar.a + (br.a - ar.a) * t,
    }
    .into()
}

pub fn render_level_meter(level: f32, pal: Palette) -> impl IntoElement {
    let level = level.clamp(0.0, 1.0);
    canvas(
        move |bounds, _window, _cx| bounds,
        move |bounds, _, window, _cx| {
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            if w <= 4.0 || h <= 4.0 {
                return;
            }
            let ox: f32 = bounds.origin.x.into();
            let oy: f32 = bounds.origin.y.into();
            let r = px(h * 0.45);
            let trough_top = if pal.dark {
                lerp_hsla(pal.bg, pal.track_bg, 0.20)
            } else {
                lerp_hsla(pal.line, pal.track_bg, 0.35)
            };
            let trough_bot = if pal.dark {
                lerp_hsla(pal.track_bg, pal.panel, 0.20)
            } else {
                lerp_hsla(pal.track_bg, pal.panel, 0.45)
            };
            // Borderless recessed studio metering trough
            window.paint_quad(PaintQuad {
                bounds,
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

            let inner_x = ox + 1.5;
            let inner_y = oy + 1.5;
            let inner_w = (w - 3.0).max(0.0);
            let inner_h = (h - 3.0).max(1.0);
            let ir = px(inner_h * 0.45);

            if level > 0.002 && inner_w > 2.0 {
                let fw = (inner_w * level).max(inner_h * 0.6).min(inner_w);
                let end_col = if level > 0.78 {
                    let t = ((level - 0.78) / 0.22).clamp(0.0, 1.0);
                    lerp_hsla(pal.accent, pal.amber, t * 0.90)
                } else {
                    pal.accent
                };
                let grad = linear_gradient(
                    90.0,
                    linear_color_stop(pal.accent_dim, 0.0),
                    linear_color_stop(end_col, 1.0),
                );
                window.paint_quad(PaintQuad {
                    bounds: Bounds::new(point(px(inner_x), px(inner_y)), size(px(fw), px(inner_h))),
                    corner_radii: Corners::all(ir),
                    background: grad,
                    border_widths: Edges::default(),
                    border_color: transparent_black(),
                    border_style: BorderStyle::Solid,
                });
                // Subtle glass specular glaze along top half of lit bar
                let shine_h = (inner_h * 0.44).max(1.5);
                window.paint_quad(PaintQuad {
                    bounds: Bounds::new(
                        point(px(inner_x + 0.5), px(inner_y)),
                        size(px((fw - 1.0).max(1.0)), px(shine_h)),
                    ),
                    corner_radii: Corners::all(px(shine_h * 0.5)),
                    background: Hsla::white().alpha(if pal.dark { 0.28 } else { 0.42 }).into(),
                    border_widths: Edges::default(),
                    border_color: transparent_black(),
                    border_style: BorderStyle::Solid,
                });
            }

            // Precision recessed segment graduation notches (subtle LED bar-graph feel)
            let notch_col = if pal.dark {
                pal.bg.alpha(0.55)
            } else {
                pal.panel.alpha(0.55)
            };
            let segments = ((inner_w / 10.0).round() as usize).clamp(8, 24);
            for s in 1..segments {
                let nx = (inner_x + (inner_w * s as f32 / segments as f32)).round();
                window.paint_quad(fill(
                    Bounds::new(point(px(nx), px(inner_y)), size(px(1.0), px(inner_h))),
                    notch_col,
                ));
            }
        },
    )
    .h(px(10.0))
    .w_full()
}

#[cfg(test)]
mod tests {
    use super::{WAVE_BINS, WaveCacheEntry, deserialize_wave_cache, serialize_wave_cache};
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
}

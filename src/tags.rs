use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::RenderImage;
use lofty::config::ParseOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey};
use serde::{Deserialize, Serialize};

pub const AUDIO_EXTS: &[&str] = &[
    "flac", "wav", "mp3", "m4a", "alac", "aac", "ogg", "aiff", "aif", "dsf", "dff",
];

pub const PLAYLIST_EXTS: &[&str] = &["m3u", "m3u8", "cue"];

pub fn is_audio_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| AUDIO_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

pub fn is_playlist_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| PLAYLIST_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrackMeta {
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub album: String,
    #[serde(default)]
    pub disc_number: u32,
    pub track_number: u32,
    pub format: String,
    pub sample_rate: u32,
    pub bit_depth: u32,
    pub channels: u32,
    pub duration_secs: f32,
    pub is_dsd: bool,
    pub rg_gain_db: Option<f32>,
    pub rg_peak: Option<f32>,
    #[serde(default)]
    pub rg_album_gain_db: Option<f32>,
    #[serde(default)]
    pub rg_album_peak: Option<f32>,
    pub mtime_secs: u64,
    pub file_size: u64,
    #[serde(default)]
    pub cue_start_secs: Option<f64>,
    #[serde(default)]
    pub cue_end_secs: Option<f64>,
}

impl TrackMeta {
    pub fn spec_label(&self) -> String {
        if self.is_dsd {
            let mult = match self.sample_rate {
                r if r >= 22_000_000 => "DSD512",
                r if r >= 11_000_000 => "DSD256",
                r if r >= 5_500_000 => "DSD128",
                _ => "DSD64",
            };
            format!("{} · {:.1} MHz · 1-bit", mult, self.sample_rate as f64 / 1_000_000.0)
        } else if self.sample_rate > 0 {
            let khz = if self.sample_rate % 1000 == 0 {
                format!("{} kHz", self.sample_rate / 1000)
            } else {
                format!("{:.1} kHz", self.sample_rate as f64 / 1000.0)
            };
            if self.bit_depth > 0 {
                format!("{} · {} · {}-bit", self.format, khz, self.bit_depth)
            } else {
                format!("{} · {}", self.format, khz)
            }
        } else {
            self.format.clone()
        }
    }

    pub fn fallback_title(path: &Path) -> String {
        path.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Unknown Track")
            .to_string()
    }
}

pub fn file_stat(path: &Path) -> (u64, u64) {
    crate::storage::file_sig(path).unwrap_or((0, 0))
}

fn parse_db_str(s: &str) -> Option<f32> {
    let cleaned = s.trim().trim_end_matches("dB").trim_end_matches("db").trim();
    cleaned.parse::<f32>().ok().filter(|v| v.is_finite())
}

fn parse_peak_str(s: &str) -> Option<f32> {
    s.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0)
}

/// Applies text metadata, disc/track numbers, and ReplayGain tags from a lofty `Tag` onto `meta`
/// without overwriting already-populated fields. Shared across PCM containers and DSF ID3v2 chunks.
fn apply_tag_to_meta(tag: &lofty::tag::Tag, meta: &mut TrackMeta, fallback_title: &str) {
    if meta.title == fallback_title {
        if let Some(t) = tag.title() {
            let s = t.trim();
            if !s.is_empty() {
                meta.title = s.to_string();
            }
        }
    }
    if meta.artist.is_empty() {
        if let Some(a) = tag.artist() {
            let s = a.trim();
            if !s.is_empty() {
                meta.artist = s.to_string();
            }
        }
    }
    if meta.album.is_empty() {
        if let Some(al) = tag.album() {
            let s = al.trim();
            if !s.is_empty() {
                meta.album = s.to_string();
            }
        }
    }
    if meta.disc_number == 0 {
        if let Some(d) = tag.disk() {
            meta.disc_number = d;
        }
    }
    if meta.track_number == 0 {
        if let Some(tr) = tag.track() {
            meta.track_number = tr;
        }
    }
    if meta.rg_gain_db.is_none() {
        if let Some(v) = tag.get_string(ItemKey::ReplayGainTrackGain) {
            meta.rg_gain_db = parse_db_str(v);
        }
    }
    if meta.rg_peak.is_none() {
        if let Some(v) = tag.get_string(ItemKey::ReplayGainTrackPeak) {
            meta.rg_peak = parse_peak_str(v);
        }
    }
    if meta.rg_album_gain_db.is_none() {
        if let Some(v) = tag.get_string(ItemKey::ReplayGainAlbumGain) {
            meta.rg_album_gain_db = parse_db_str(v);
        }
    }
    if meta.rg_album_peak.is_none() {
        if let Some(v) = tag.get_string(ItemKey::ReplayGainAlbumPeak) {
            meta.rg_album_peak = parse_peak_str(v);
        }
    }
}

/// Reads metadata + audio properties cleanly without retaining huge cover blobs in memory.
pub fn read_track_meta(path: &Path) -> TrackMeta {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let (mtime_secs, file_size) = file_stat(path);

    let mut meta = TrackMeta {
        path: path.to_path_buf(),
        title: TrackMeta::fallback_title(path),
        artist: String::new(),
        album: String::new(),
        disc_number: 0,
        track_number: 0,
        format: ext.to_ascii_uppercase(),
        sample_rate: 0,
        bit_depth: 0,
        channels: 2,
        duration_secs: 0.0,
        is_dsd: ext == "dsf" || ext == "dff",
        rg_gain_db: None,
        rg_peak: None,
        rg_album_gain_db: None,
        rg_album_peak: None,
        mtime_secs,
        file_size,
        cue_start_secs: None,
        cue_end_secs: None,
    };

    if meta.is_dsd {
        if let Some((rate, ch, dur)) = probe_dsd_header(path, ext == "dsf") {
            meta.sample_rate = rate;
            meta.channels = ch;
            meta.bit_depth = 1;
            meta.duration_secs = dur;
        }
        if ext == "dsf" {
            read_dsf_id3_meta(path, &mut meta);
        }
        return meta;
    }

    // Read metadata via lofty (skipping picture decoding during library scan for instant load)
    let opts = ParseOptions::new().read_cover_art(false);
    if let Ok(probe) = Probe::open(path) {
        if let Ok(probe) = probe.guess_file_type() {
            if let Ok(tagged) = probe.options(opts).read() {
                let props = tagged.properties();
                if let Some(sr) = props.sample_rate() {
                    meta.sample_rate = sr;
                }
                if let Some(bd) = props.bit_depth() {
                    meta.bit_depth = bd as u32;
                }
                if let Some(ch) = props.channels() {
                    meta.channels = ch as u32;
                }
                let dur = props.duration().as_secs_f32();
                if dur > 0.0 {
                    meta.duration_secs = dur;
                }

                // Check all tags (primary first, then fallback tags e.g. WAV LIST/INFO + ID3v2)
                let mut tags: Vec<&lofty::tag::Tag> = Vec::new();
                if let Some(p) = tagged.primary_tag() {
                    tags.push(p);
                }
                for t in tagged.tags() {
                    if !tags.iter().any(|existing| std::ptr::eq(*existing, t)) {
                        tags.push(t);
                    }
                }
                let fallback_title = TrackMeta::fallback_title(path);
                for tag in tags {
                    apply_tag_to_meta(tag, &mut meta, &fallback_title);
                }
            }
        }
    }

    // Refine format label for M4A (ALAC vs AAC)
    if ext == "m4a" && meta.bit_depth >= 16 {
        meta.format = "ALAC".to_string();
    }

    meta
}

const COVER_IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "bmp"];
const COVER_BASE_NAMES: &[&str] = &[
    "cover",
    "folder",
    "front",
    "album",
    "albumart",
    "artwork",
    "jacket",
    "booklet",
    "disc",
    "cd",
    "scan",
];
const MAX_EXTERNAL_COVER_BYTES: u64 = 25 * 1024 * 1024;

/// Finds the highest-priority external album cover image in the same folder as `audio_path`
/// (exact audio file stem first, then `cover` / `folder` / `front` / `album` / `jacket` ...).
pub fn find_folder_cover_path(audio_path: &Path) -> Option<PathBuf> {
    let dir = audio_path.parent()?;
    let track_stem_lc = audio_path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());
    let rd = std::fs::read_dir(dir).ok()?;

    let mut best: Option<(usize, PathBuf)> = None;
    for entry in rd.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let Some(ext) = p.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        let ext_lc = ext.to_ascii_lowercase();
        let Some(ext_rank) = COVER_IMAGE_EXTS.iter().position(|&e| e == ext_lc) else {
            continue;
        };
        let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let stem_lc = stem.to_ascii_lowercase();

        let name_rank = if track_stem_lc.as_deref() == Some(stem_lc.as_str()) {
            Some(0_usize)
        } else {
            COVER_BASE_NAMES
                .iter()
                .position(|&name| name == stem_lc)
                .map(|idx| idx + 1)
        };
        let Some(nr) = name_rank else {
            continue;
        };
        if let Ok(md) = entry.metadata() {
            if md.len() == 0 || md.len() > MAX_EXTERNAL_COVER_BYTES {
                continue;
            }
        }
        let score = nr * 10 + ext_rank;
        if best.as_ref().is_none_or(|(b, _)| score < *b) {
            best = Some((score, p));
        }
    }
    best.map(|(_, p)| p)
}

/// Loads raw album cover bytes: checks embedded tags first (PCM containers + DSF ID3v2),
/// then falls back to an external cover image (`cover.jpg`, `folder.png`, etc.) in the same folder.
pub fn read_cover_art_raw(path: &Path) -> Option<Vec<u8>> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let embedded: Option<Vec<u8>> = if ext == "dsf" {
        extract_dsf_cover_bytes(path)
    } else if ext == "dff" {
        None
    } else {
        Probe::open(path)
            .ok()
            .and_then(|p| p.guess_file_type().ok())
            .and_then(|p| p.options(ParseOptions::new().read_cover_art(true)).read().ok())
            .and_then(|tagged| {
                tagged
                    .primary_tag()
                    .and_then(|t| t.pictures().first())
                    .or_else(|| tagged.tags().iter().find_map(|t| t.pictures().first()))
                    .map(|pic| pic.data().to_vec())
            })
    };

    if let Some(bytes) = embedded {
        if !bytes.is_empty() {
            return Some(bytes);
        }
    }

    let ext_cover = find_folder_cover_path(path)?;
    let bytes = std::fs::read(ext_cover).ok()?;
    if bytes.is_empty() { None } else { Some(bytes) }
}

fn dyn_image_to_render_image(img: image::DynamicImage) -> Arc<RenderImage> {
    let mut bgra = img.to_rgba8();
    for pixel in bgra.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![image::Frame::new(bgra)]))
}

/// Extracts album cover art (embedded or sibling folder fallback) for the currently playing track:
/// - Downscaled 256×256 BGRA `RenderImage` for GPUI (~256 KB RAM, renders immediately on frame 1)
/// - Compact PNG-encoded thumbnail bytes for Windows SMTC media flyout (reuses the same decode!)
pub fn read_cover_art(path: &Path) -> Option<(Arc<RenderImage>, Vec<u8>)> {
    let raw_bytes = read_cover_art_raw(path)?;
    let dyn_img = image::load_from_memory(&raw_bytes).ok()?;
    let thumb = if dyn_img.width() > 256 || dyn_img.height() > 256 {
        dyn_img.resize_to_fill(256, 256, image::imageops::FilterType::Triangle)
    } else {
        dyn_img
    };

    // Encode a compact 256×256 PNG for SMTC (avoids handing multi-MB raw embeds to WinRT)
    let mut smtc_bytes = Vec::new();
    let _ = thumb.write_to(&mut Cursor::new(&mut smtc_bytes), image::ImageFormat::Png);

    let render_img = dyn_image_to_render_image(thumb);
    Some((
        render_img,
        if smtc_bytes.is_empty() {
            raw_bytes
        } else {
            smtc_bytes
        },
    ))
}

/// On-demand high-resolution album artwork decode (up to 1024 px longest edge, aspect preserved)
/// for the interactive cover lightbox modal. Never kept in memory when the lightbox is closed.
pub fn read_cover_art_hires(path: &Path) -> Option<(Arc<RenderImage>, u32, u32)> {
    let raw_bytes = read_cover_art_raw(path)?;
    let dyn_img = image::load_from_memory(&raw_bytes).ok()?;
    let (orig_w, orig_h) = (dyn_img.width(), dyn_img.height());
    let fitted = if orig_w > 1024 || orig_h > 1024 {
        dyn_img.resize(1024, 1024, image::imageops::FilterType::Lanczos3)
    } else {
        dyn_img
    };
    Some((dyn_image_to_render_image(fitted), orig_w, orig_h))
}

/// Probes DSF or DFF container header for (dsd_rate, channels, duration_secs).
pub fn probe_dsd_header(path: &Path, is_dsf: bool) -> Option<(u32, u32, f32)> {
    let mut f = File::open(path).ok()?;
    if is_dsf {
        let mut hdr = [0u8; 80];
        f.read_exact(&mut hdr).ok()?;
        if &hdr[0..4] != b"DSD " || &hdr[28..32] != b"fmt " {
            return None;
        }
        let channels = u32::from_le_bytes(hdr[52..56].try_into().ok()?);
        let rate = u32::from_le_bytes(hdr[56..60].try_into().ok()?);
        let sample_count = u64::from_le_bytes(hdr[64..72].try_into().ok()?);
        let dur = if rate > 0 {
            sample_count as f32 / rate as f32
        } else {
            0.0
        };
        Some((rate, channels.max(1), dur))
    } else {
        // DSDIFF (FRM8)
        let mut hdr = [0u8; 16];
        f.read_exact(&mut hdr).ok()?;
        if &hdr[0..4] != b"FRM8" || &hdr[12..16] != b"DSD " {
            return None;
        }
        let mut rate = 2_822_400_u32;
        let mut channels = 2_u32;
        let mut dsd_bytes = 0_u64;
        let file_len = f.metadata().ok()?.len();
        while f.stream_position().ok()? + 12 <= file_len {
            let mut ch = [0u8; 12];
            if f.read_exact(&mut ch).is_err() {
                break;
            }
            let id = &ch[0..4];
            let sz = u64::from_be_bytes(ch[4..12].try_into().ok()?);
            let pos = f.stream_position().ok()?;
            if id == b"PROP" && sz >= 4 {
                let mut ptype = [0u8; 4];
                let _ = f.read_exact(&mut ptype);
                let end = pos + sz;
                while f.stream_position().ok()? + 12 <= end {
                    let mut sub = [0u8; 12];
                    if f.read_exact(&mut sub).is_err() {
                        break;
                    }
                    let sid = &sub[0..4];
                    let ssz = u64::from_be_bytes(sub[4..12].try_into().ok()?);
                    let spos = f.stream_position().ok()?;
                    if sid == b"FS  " && ssz >= 4 {
                        let mut b = [0u8; 4];
                        if f.read_exact(&mut b).is_ok() {
                            rate = u32::from_be_bytes(b);
                        }
                    } else if sid == b"CHNL" && ssz >= 2 {
                        let mut b = [0u8; 2];
                        if f.read_exact(&mut b).is_ok() {
                            channels = u16::from_be_bytes(b) as u32;
                        }
                    }
                    let _ = f.seek(SeekFrom::Start(spos + ssz + (ssz & 1)));
                }
                let _ = f.seek(SeekFrom::Start(end + (sz & 1)));
            } else if id == b"DSD " {
                dsd_bytes = sz;
                break;
            } else {
                let _ = f.seek(SeekFrom::Start(pos + sz + (sz & 1)));
            }
        }
        let samples_per_ch = if channels > 0 {
            (dsd_bytes / channels as u64) * 8
        } else {
            0
        };
        let dur = if rate > 0 {
            samples_per_ch as f32 / rate as f32
        } else {
            0.0
        };
        Some((rate, channels.max(1), dur))
    }
}

fn read_dsf_id3_meta(path: &Path, meta: &mut TrackMeta) {
    let Ok(mut f) = File::open(path) else { return };
    let mut hdr = [0u8; 28];
    if f.read_exact(&mut hdr).is_err() || &hdr[0..4] != b"DSD " {
        return;
    }
    let meta_ptr = u64::from_le_bytes(hdr[20..28].try_into().unwrap_or([0; 8]));
    if meta_ptr == 0 || f.seek(SeekFrom::Start(meta_ptr)).is_err() {
        return;
    }
    let mut id3_bytes = Vec::new();
    if f.read_to_end(&mut id3_bytes).is_err() || id3_bytes.len() < 10 || &id3_bytes[0..3] != b"ID3"
    {
        return;
    }
    if let Ok(tagged) = Probe::with_file_type(Cursor::new(id3_bytes), lofty::file::FileType::Mpeg)
        .options(ParseOptions::new().read_cover_art(false).read_properties(false))
        .read()
    {
        let fallback_title = TrackMeta::fallback_title(path);
        if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
            apply_tag_to_meta(tag, meta, &fallback_title);
        }
        for tag in tagged.tags() {
            apply_tag_to_meta(tag, meta, &fallback_title);
        }
    }
}

fn extract_dsf_cover_bytes(path: &Path) -> Option<Vec<u8>> {
    let mut f = File::open(path).ok()?;
    let mut hdr = [0u8; 28];
    f.read_exact(&mut hdr).ok()?;
    if &hdr[0..4] != b"DSD " {
        return None;
    }
    let meta_ptr = u64::from_le_bytes(hdr[20..28].try_into().ok()?);
    if meta_ptr == 0 {
        return None;
    }
    f.seek(SeekFrom::Start(meta_ptr)).ok()?;
    let mut id3_bytes = Vec::new();
    f.read_to_end(&mut id3_bytes).ok()?;
    if id3_bytes.len() < 10 || &id3_bytes[0..3] != b"ID3" {
        return None;
    }
    let tagged = Probe::with_file_type(Cursor::new(id3_bytes), lofty::file::FileType::Mpeg)
        .options(ParseOptions::new().read_cover_art(true).read_properties(false))
        .read()
        .ok()?;
    tagged
        .primary_tag()
        .and_then(|t| t.pictures().first())
        .or_else(|| tagged.tags().iter().find_map(|t| t.pictures().first()))
        .map(|p| p.data().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_folder_cover_respects_priority_and_ignores_unrelated_files() {
        let dir = std::env::temp_dir().join(format!(
            "linverno_cover_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let audio = dir.join("01_Winter.dff");
        std::fs::write(&audio, b"FRM8").unwrap();
        std::fs::write(dir.join("notes.txt"), b"hello").unwrap();
        std::fs::write(dir.join("random.jpg"), b"notcover").unwrap();

        // No standard cover name yet -> None
        assert!(find_folder_cover_path(&audio).is_none());

        // `Folder.PNG` found (case-insensitive)
        let folder_png = dir.join("Folder.PNG");
        std::fs::write(&folder_png, b"png").unwrap();
        assert_eq!(find_folder_cover_path(&audio).as_deref(), Some(folder_png.as_path()));

        // `cover.jpg` outranks `Folder.PNG`
        let cover_jpg = dir.join("cover.jpg");
        std::fs::write(&cover_jpg, b"jpg").unwrap();
        assert_eq!(find_folder_cover_path(&audio).as_deref(), Some(cover_jpg.as_path()));

        // Exact track stem `01_Winter.png` outranks generic `cover.jpg`
        let stem_png = dir.join("01_Winter.png");
        std::fs::write(&stem_png, b"stem").unwrap();
        assert_eq!(find_folder_cover_path(&audio).as_deref(), Some(stem_png.as_path()));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

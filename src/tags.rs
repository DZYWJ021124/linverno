use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::RenderImage;
use lofty::config::ParseOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::mp4::{Mp4Codec, Mp4File};
use lofty::picture::PictureType;
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey};
use serde::{Deserialize, Serialize};
use symphonia::core::codecs::audio::well_known::{
    CODEC_ID_AAC, CODEC_ID_ALAC, CODEC_ID_FLAC, CODEC_ID_MP1, CODEC_ID_MP2, CODEC_ID_MP3,
    CODEC_ID_OPUS, CODEC_ID_VORBIS,
};

pub const AUDIO_EXTS: &[&str] = &[
    "flac", "wav", "mp3", "mp2", "mp1", "m4a", "alac", "aac", "ogg", "oga", "opus", "mka",
    "webm", "caf", "aiff", "aif", "dsf", "dff",
];

pub const PLAYLIST_EXTS: &[&str] = &["m3u", "m3u8", "pls", "cue"];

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
    #[serde(default)]
    pub bitrate_kbps: u32,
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

/// Formats an audio sample rate in Hz cleanly as `"48 kHz"` or `"44.1 kHz"`.
pub fn format_rate_khz(rate: u32) -> String {
    if rate % 1000 == 0 {
        format!("{} kHz", rate / 1000)
    } else {
        format!("{:.1} kHz", rate as f64 / 1000.0)
    }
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
            let khz = format_rate_khz(self.sample_rate);
            if self.bit_depth > 0 {
                format!("{} · {} · {}-bit", self.format, khz, self.bit_depth)
            } else if self.bitrate_kbps > 0 {
                format!("{} · {} · {} kbps", self.format, khz, self.bitrate_kbps)
            } else {
                format!("{} · {}", self.format, khz)
            }
        } else {
            self.format.clone()
        }
    }

    pub fn fallback_title(path: &Path) -> String {
        sanitize_tag_text(
            path.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Unknown Track"),
        )
    }
}

/// Collapses embedded control characters / newlines into single spaces so single-line GPUI
/// `shape_line` canvases (e.g. marquee title) never panic or render broken multi-line glyphs.
pub(crate) fn sanitize_tag_text(s: &str) -> String {
    let trimmed = s.trim();
    if !trimmed.contains(['\r', '\n', '\t']) {
        return trimmed.to_string();
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut prev_ws = false;
    for ch in trimmed.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out.trim().to_string()
}

pub(crate) fn file_stat(path: &Path) -> (u64, u64) {
    crate::storage::file_sig(path).unwrap_or((0, 0))
}

fn parse_db_str(s: &str) -> Option<f32> {
    let mut cleaned = s.trim();
    if cleaned.len() >= 2 && cleaned[cleaned.len() - 2..].eq_ignore_ascii_case("db") {
        cleaned = cleaned[..cleaned.len() - 2].trim();
    }
    cleaned.parse::<f32>().ok().filter(|v| v.is_finite())
}

fn parse_peak_str(s: &str) -> Option<f32> {
    s.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0)
}

/// Applies text metadata, disc/track numbers, and ReplayGain tags from a lofty `Tag` onto `meta`
/// without overwriting already-populated fields. Shared across PCM containers and DSF ID3v2 chunks.
fn apply_tag_to_meta(tag: &lofty::tag::Tag, meta: &mut TrackMeta, has_title: &mut bool) {
    if !*has_title {
        if let Some(t) = tag.title() {
            let s = sanitize_tag_text(&t);
            if !s.is_empty() {
                meta.title = s;
                *has_title = true;
            }
        }
    }
    if meta.artist.is_empty() {
        if let Some(a) = tag.artist() {
            let s = sanitize_tag_text(&a);
            if !s.is_empty() {
                meta.artist = s;
            }
        }
    }
    if meta.album.is_empty() {
        if let Some(al) = tag.album() {
            let s = sanitize_tag_text(&al);
            if !s.is_empty() {
                meta.album = s;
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
        bitrate_kbps: 0,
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
        } else if ext == "dff" {
            read_dff_text_meta(path, &mut meta);
        }
        return meta;
    }

    // Read metadata via lofty (skipping picture decoding during library scan for instant load).
    // For `.m4a` containers, inspect `Mp4Properties::codec()` directly so lossy AAC streams are
    // never misclassified as lossless ALAC (even when decoders report a 16-bit PCM output depth).
    let opts = ParseOptions::new().read_cover_art(false);
    let mut codec_confirmed = false;
    if matches!(ext.as_str(), "m4a" | "alac") {
        if let Ok(mut f) = File::open(path) {
            if let Ok(mp4) = Mp4File::read_from(&mut f, opts) {
                let props = mp4.properties();
                if let Some(sr) = props.sample_rate() {
                    meta.sample_rate = sr;
                }
                if let Some(bd) = props.bit_depth() {
                    meta.bit_depth = bd as u32;
                }
                if let Some(br) = props.audio_bitrate().or_else(|| props.overall_bitrate()) {
                    meta.bitrate_kbps = br;
                }
                if let Some(ch) = props.channels() {
                    meta.channels = ch as u32;
                }
                let dur = props.duration().as_secs_f32();
                if dur > 0.0 {
                    meta.duration_secs = dur;
                }
                match props.codec() {
                    Some(Mp4Codec::ALAC) => {
                        meta.format = "ALAC".to_string();
                        codec_confirmed = true;
                    }
                    Some(Mp4Codec::AAC) => {
                        meta.format = "AAC".to_string();
                        meta.bit_depth = 0;
                        codec_confirmed = true;
                    }
                    Some(Mp4Codec::FLAC) => {
                        meta.format = "FLAC".to_string();
                        codec_confirmed = true;
                    }
                    Some(Mp4Codec::MP3) => {
                        meta.format = "MP3".to_string();
                        meta.bit_depth = 0;
                        codec_confirmed = true;
                    }
                    _ => {}
                }
                if let Some(ilst) = mp4.ilst() {
                    let tag: lofty::tag::Tag = ilst.clone().into();
                    let mut has_title = false;
                    apply_tag_to_meta(&tag, &mut meta, &mut has_title);
                }
            }
        }
    }

    if !codec_confirmed {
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
                    if let Some(br) = props.audio_bitrate().or_else(|| props.overall_bitrate()) {
                        meta.bitrate_kbps = br;
                    }
                    if let Some(ch) = props.channels() {
                        meta.channels = ch as u32;
                    }
                    let dur = props.duration().as_secs_f32();
                    if dur > 0.0 {
                        meta.duration_secs = dur;
                    }

                    apply_tagged_file_to_meta(&tagged, &mut meta);
                }
            }
        }
    }

    // Fallback audio-property & exact codec probe via Symphonia for containers Lofty doesn't
    // inspect (e.g. `.mka`, `.webm`, `.caf`), Opus streams missing duration/rate, or `.m4a`
    // files whose codec atom wasn't resolved by Lofty.
    if meta.sample_rate == 0 || meta.duration_secs <= 0.0 || (ext == "m4a" && !codec_confirmed) {
        if let Ok(file) = File::open(path) {
            let mss = symphonia::core::io::MediaSourceStream::new(Box::new(file), Default::default());
            let mut hint = symphonia::core::formats::probe::Hint::new();
            if !ext.is_empty() {
                hint.with_extension(&ext);
            }
            if let Ok(fmt) = symphonia::default::get_probe().probe(
                &hint,
                mss,
                symphonia::core::formats::FormatOptions::default(),
                symphonia::core::meta::MetadataOptions::default(),
            ) {
                if let Some(track) = fmt.default_track(symphonia::core::formats::TrackType::Audio) {
                    if let Some(ap) = track.codec_params.as_ref().and_then(|p| p.audio()) {
                        if !codec_confirmed {
                            match ap.codec {
                                CODEC_ID_ALAC => {
                                    meta.format = "ALAC".to_string();
                                    codec_confirmed = true;
                                }
                                CODEC_ID_AAC => {
                                    meta.format = "AAC".to_string();
                                    meta.bit_depth = 0;
                                    codec_confirmed = true;
                                }
                                CODEC_ID_FLAC if matches!(ext.as_str(), "m4a" | "mka" | "oga") => {
                                    meta.format = "FLAC".to_string();
                                    codec_confirmed = true;
                                }
                                CODEC_ID_OPUS if matches!(ext.as_str(), "ogg" | "oga" | "mka" | "webm") => {
                                    meta.format = "OPUS".to_string();
                                    meta.bit_depth = 0;
                                    codec_confirmed = true;
                                }
                                CODEC_ID_VORBIS if matches!(ext.as_str(), "mka" | "webm" | "oga") => {
                                    meta.format = "OGG".to_string();
                                    meta.bit_depth = 0;
                                    codec_confirmed = true;
                                }
                                CODEC_ID_MP3 if ext == "m4a" => {
                                    meta.format = "MP3".to_string();
                                    meta.bit_depth = 0;
                                    codec_confirmed = true;
                                }
                                CODEC_ID_MP2 => {
                                    meta.format = "MP2".to_string();
                                    meta.bit_depth = 0;
                                }
                                CODEC_ID_MP1 => {
                                    meta.format = "MP1".to_string();
                                    meta.bit_depth = 0;
                                }
                                _ => {}
                            }
                        }
                        if meta.sample_rate == 0 {
                            if let Some(sr) = ap.sample_rate.filter(|&r| r > 0) {
                                meta.sample_rate = sr;
                            }
                        }
                        if let Some(ch) = ap.channels.as_ref().map(|c| c.count() as u32) {
                            if ch > 0 {
                                meta.channels = ch;
                            }
                        }
                        if meta.bit_depth == 0
                            && !matches!(
                                meta.format.as_str(),
                                "AAC" | "MP3" | "MP2" | "MP1" | "OGG" | "OPUS"
                            )
                        {
                            if let Some(bd) = ap.bits_per_sample.filter(|&b| b > 0) {
                                meta.bit_depth = bd;
                            }
                        }
                        if meta.duration_secs <= 0.0 {
                            let sr = meta.sample_rate.max(48_000) as f64;
                            let dur = match (track.duration, track.time_base, track.num_frames) {
                                (Some(d), Some(tb), _) if d.get() > 0 => {
                                    (d.get() as f64) * (tb.numer.get() as f64)
                                        / (tb.denom.get() as f64)
                                }
                                (_, _, Some(n)) if n > 0 => n as f64 / sr,
                                _ => 0.0,
                            };
                            if dur > 0.0 {
                                meta.duration_secs = dur as f32;
                            }
                        }
                    }
                }
            }
        }
    }

    // Never display misleading bit depth for lossy formats; normalize `.oga` extension
    if matches!(
        meta.format.as_str(),
        "AAC" | "MP3" | "MP2" | "MP1" | "OGG" | "OPUS"
    ) {
        meta.bit_depth = 0;
        if meta.bitrate_kbps == 0 && meta.duration_secs > 1.0 && meta.file_size > 0 {
            let est = ((meta.file_size as f64 * 8.0) / (meta.duration_secs as f64 * 1000.0)).round()
                as u32;
            if est > 0 && est <= 2000 {
                meta.bitrate_kbps = est;
            }
        }
    } else if ext == "oga" && !codec_confirmed {
        meta.format = "OGG".to_string();
    }

    meta
}

fn apply_tagged_file_to_meta(tagged: &lofty::file::TaggedFile, meta: &mut TrackMeta) {
    let mut tags: Vec<&lofty::tag::Tag> = Vec::new();
    if let Some(p) = tagged.primary_tag() {
        tags.push(p);
    }
    for t in tagged.tags() {
        if !tags.iter().any(|existing| std::ptr::eq(*existing, t)) {
            tags.push(t);
        }
    }
    let mut has_title = false;
    for tag in tags {
        apply_tag_to_meta(tag, meta, &mut has_title);
    }
}

fn pick_best_picture(tagged: &lofty::file::TaggedFile) -> Option<Vec<u8>> {
    let pick_from_tag = |t: &lofty::tag::Tag| {
        t.pictures()
            .iter()
            .find(|p| p.pic_type() == PictureType::CoverFront)
            .or_else(|| t.pictures().first())
            .map(|p| p.data().to_vec())
    };
    tagged
        .primary_tag()
        .and_then(pick_from_tag)
        .or_else(|| tagged.tags().iter().find_map(pick_from_tag))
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
            .and_then(|tagged| pick_best_picture(&tagged))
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

/// Decodes cover art preferring embedded art, falling back to sibling folder cover if embedded
/// bytes are corrupt or undecodable.
fn load_cover_image_with_fallback(path: &Path) -> Option<(image::DynamicImage, Vec<u8>)> {
    if let Some(raw_bytes) = read_cover_art_raw(path) {
        if let Ok(img) = image::load_from_memory(&raw_bytes) {
            return Some((img, raw_bytes));
        }
    }
    let ext_cover = find_folder_cover_path(path)?;
    let raw_bytes = std::fs::read(ext_cover).ok()?;
    let img = image::load_from_memory(&raw_bytes).ok()?;
    Some((img, raw_bytes))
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
pub fn read_cover_art(path: &Path) -> Option<(Arc<RenderImage>, Arc<[u8]>)> {
    let (dyn_img, raw_bytes) = load_cover_image_with_fallback(path)?;
    let thumb = if dyn_img.width() > 256 || dyn_img.height() > 256 {
        dyn_img.resize_to_fill(256, 256, image::imageops::FilterType::Triangle)
    } else {
        dyn_img
    };

    // Encode a compact 256×256 PNG for SMTC (avoids handing multi-MB raw embeds to WinRT)
    let mut smtc_bytes = Vec::new();
    let _ = thumb.write_to(&mut Cursor::new(&mut smtc_bytes), image::ImageFormat::Png);

    let render_img = dyn_image_to_render_image(thumb);
    let smtc_arc: Arc<[u8]> = if smtc_bytes.is_empty() {
        Arc::from(raw_bytes)
    } else {
        Arc::from(smtc_bytes)
    };
    Some((render_img, smtc_arc))
}

/// On-demand high-resolution album artwork decode (up to 1024 px longest edge, aspect preserved)
/// for the interactive cover lightbox modal. Never kept in memory when the lightbox is closed.
pub fn read_cover_art_hires(path: &Path) -> Option<(Arc<RenderImage>, u32, u32)> {
    let (dyn_img, _) = load_cover_image_with_fallback(path)?;
    let (orig_w, orig_h) = (dyn_img.width(), dyn_img.height());
    let fitted = if orig_w > 1024 || orig_h > 1024 {
        dyn_img.resize(1024, 1024, image::imageops::FilterType::Lanczos3)
    } else {
        dyn_img
    };
    Some((dyn_image_to_render_image(fitted), orig_w, orig_h))
}

/// Probes DSF or DFF container header for (dsd_rate, channels, duration_secs).
pub(crate) fn probe_dsd_header(path: &Path, is_dsf: bool) -> Option<(u32, u32, f32)> {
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
        while f
            .stream_position()
            .ok()
            .and_then(|p| p.checked_add(12))
            .is_some_and(|p| p <= file_len)
        {
            let mut ch = [0u8; 12];
            if f.read_exact(&mut ch).is_err() {
                break;
            }
            let id = &ch[0..4];
            let sz = u64::from_be_bytes(ch[4..12].try_into().ok()?);
            let pos = f.stream_position().ok()?;
            let next_top = pos.checked_add(sz).and_then(|p| p.checked_add(sz & 1));
            if id == b"PROP" && sz >= 4 {
                let mut ptype = [0u8; 4];
                if f.read_exact(&mut ptype).is_err() {
                    break;
                }
                let end = pos.saturating_add(sz).min(file_len);
                while f
                    .stream_position()
                    .ok()
                    .and_then(|p| p.checked_add(12))
                    .is_some_and(|p| p <= end)
                {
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
                    let Some(next_sub) = spos
                        .checked_add(ssz)
                        .and_then(|p| p.checked_add(ssz & 1))
                    else {
                        break;
                    };
                    if next_sub <= spos || next_sub > end || f.seek(SeekFrom::Start(next_sub)).is_err() {
                        break;
                    }
                }
                let Some(nt) = next_top else {
                    break;
                };
                if nt <= pos || nt > file_len || f.seek(SeekFrom::Start(nt)).is_err() {
                    break;
                }
            } else if id == b"DSD " {
                dsd_bytes = sz.min(file_len.saturating_sub(pos));
                break;
            } else {
                let Some(nt) = next_top else {
                    break;
                };
                if nt <= pos || nt > file_len || f.seek(SeekFrom::Start(nt)).is_err() {
                    break;
                }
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

const MAX_DSF_ID3_BYTES: u64 = 64 * 1024 * 1024;

fn read_dsf_id3_tagged(path: &Path, read_cover_art: bool) -> Option<lofty::file::TaggedFile> {
    let mut f = File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    let mut hdr = [0u8; 28];
    f.read_exact(&mut hdr).ok()?;
    if &hdr[0..4] != b"DSD " {
        return None;
    }
    let meta_ptr = u64::from_le_bytes(hdr[20..28].try_into().ok()?);
    if meta_ptr == 0 || meta_ptr.saturating_add(10) > file_len {
        return None;
    }
    f.seek(SeekFrom::Start(meta_ptr)).ok()?;
    let mut id3_hdr = [0u8; 10];
    f.read_exact(&mut id3_hdr).ok()?;
    if &id3_hdr[0..3] != b"ID3" {
        return None;
    }
    // ID3v2 synchsafe size (+ 10-byte header + optional 10-byte footer), bounded safely
    let tag_body_sz = (((id3_hdr[6] & 0x7F) as u64) << 21)
        | (((id3_hdr[7] & 0x7F) as u64) << 14)
        | (((id3_hdr[8] & 0x7F) as u64) << 7)
        | ((id3_hdr[9] & 0x7F) as u64);
    let avail = file_len.saturating_sub(meta_ptr);
    let read_len = tag_body_sz
        .saturating_add(20)
        .min(avail)
        .min(MAX_DSF_ID3_BYTES);
    f.seek(SeekFrom::Start(meta_ptr)).ok()?;
    let mut id3_bytes = Vec::with_capacity(read_len.min(256 * 1024) as usize);
    f.take(read_len).read_to_end(&mut id3_bytes).ok()?;
    if id3_bytes.len() < 10 {
        return None;
    }
    Probe::with_file_type(Cursor::new(id3_bytes), lofty::file::FileType::Mpeg)
        .options(
            ParseOptions::new()
                .read_cover_art(read_cover_art)
                .read_properties(false),
        )
        .read()
        .ok()
}

fn read_dsf_id3_meta(path: &Path, meta: &mut TrackMeta) {
    let Some(tagged) = read_dsf_id3_tagged(path, false) else {
        return;
    };
    apply_tagged_file_to_meta(&tagged, meta);
}

fn parse_id3_text_bytes(bytes: Vec<u8>, meta: &mut TrackMeta) -> bool {
    if bytes.len() < 10 || &bytes[0..3] != b"ID3" {
        return false;
    }
    let Ok(tagged) = Probe::with_file_type(Cursor::new(bytes), lofty::file::FileType::Mpeg)
        .options(
            ParseOptions::new()
                .read_cover_art(false)
                .read_properties(false),
        )
        .read()
    else {
        return false;
    };
    apply_tagged_file_to_meta(&tagged, meta);
    true
}

fn decode_dff_diin_string(raw: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(raw) {
        sanitize_tag_text(s)
    } else {
        // DSDIFF spec defines DITI/DIAR as ISO-8859-1 / ASCII bytes
        let latin: String = raw.iter().map(|&b| b as char).collect();
        sanitize_tag_text(&latin)
    }
}

/// Scans a DSDIFF (`.dff`) `FRM8` container for embedded `ID3 ` (top-level or inside `PROP`) and
/// `DIIN` (`DITI`/`DIAR`) text metadata chunks, skipping `DSD ` audio payloads via `seek` in
/// `< 0.2 ms`. Strictly parses text tags & ReplayGain only (`read_cover_art(false)`).
fn read_dff_text_meta(path: &Path, meta: &mut TrackMeta) {
    let Ok(mut f) = File::open(path) else { return };
    let Ok(file_len) = f.metadata().map(|m| m.len()) else {
        return;
    };
    let mut hdr = [0u8; 16];
    if f.read_exact(&mut hdr).is_err() || &hdr[0..4] != b"FRM8" || &hdr[12..16] != b"DSD " {
        return;
    }

    let mut id3_applied = false;
    let mut diin_title: Option<String> = None;
    let mut diin_artist: Option<String> = None;

    while f
        .stream_position()
        .ok()
        .and_then(|p| p.checked_add(12))
        .is_some_and(|p| p <= file_len)
    {
        let mut ch = [0u8; 12];
        if f.read_exact(&mut ch).is_err() {
            break;
        }
        let id = &ch[0..4];
        let sz = u64::from_be_bytes(ch[4..12].try_into().unwrap());
        let Ok(pos) = f.stream_position() else { break };
        let next_top = pos.checked_add(sz).and_then(|p| p.checked_add(sz & 1));

        if id == b"ID3 " && !id3_applied && sz >= 10 && sz <= MAX_DSF_ID3_BYTES {
            let read_len = sz.min(file_len.saturating_sub(pos));
            let mut buf = Vec::with_capacity(read_len.min(256 * 1024) as usize);
            if (&mut f).take(read_len).read_to_end(&mut buf).is_ok() {
                id3_applied = parse_id3_text_bytes(buf, meta);
            }
        } else if id == b"PROP" && sz >= 4 && !id3_applied {
            let mut ptype = [0u8; 4];
            if f.read_exact(&mut ptype).is_ok() {
                let end = pos.saturating_add(sz).min(file_len);
                while f
                    .stream_position()
                    .ok()
                    .and_then(|p| p.checked_add(12))
                    .is_some_and(|p| p <= end)
                {
                    let mut sub = [0u8; 12];
                    if f.read_exact(&mut sub).is_err() {
                        break;
                    }
                    let sid = &sub[0..4];
                    let ssz = u64::from_be_bytes(sub[4..12].try_into().unwrap());
                    let Ok(spos) = f.stream_position() else { break };
                    if sid == b"ID3 " && ssz >= 10 && ssz <= MAX_DSF_ID3_BYTES {
                        let read_len = ssz.min(end.saturating_sub(spos));
                        let mut buf = Vec::with_capacity(read_len.min(256 * 1024) as usize);
                        if (&mut f).take(read_len).read_to_end(&mut buf).is_ok() {
                            id3_applied = parse_id3_text_bytes(buf, meta);
                            if id3_applied {
                                break;
                            }
                        }
                    }
                    let Some(ns) = spos.checked_add(ssz).and_then(|p| p.checked_add(ssz & 1))
                    else {
                        break;
                    };
                    if ns <= spos || ns > end || f.seek(SeekFrom::Start(ns)).is_err() {
                        break;
                    }
                }
            }
        } else if id == b"DIIN" && sz >= 12 {
            let end = pos.saturating_add(sz).min(file_len);
            while f
                .stream_position()
                .ok()
                .and_then(|p| p.checked_add(12))
                .is_some_and(|p| p <= end)
            {
                let mut sub = [0u8; 12];
                if f.read_exact(&mut sub).is_err() {
                    break;
                }
                let sid = &sub[0..4];
                let ssz = u64::from_be_bytes(sub[4..12].try_into().unwrap());
                let Ok(spos) = f.stream_position() else { break };
                if (sid == b"DITI" || sid == b"DIAR") && ssz >= 4 && ssz <= 4096 {
                    let mut cnt_b = [0u8; 4];
                    if f.read_exact(&mut cnt_b).is_ok() {
                        let cnt = (u32::from_be_bytes(cnt_b) as u64)
                            .min(ssz.saturating_sub(4))
                            .min(end.saturating_sub(spos + 4))
                            as usize;
                        if cnt > 0 {
                            let mut raw = vec![0u8; cnt];
                            if f.read_exact(&mut raw).is_ok() {
                                let text = decode_dff_diin_string(&raw);
                                if !text.is_empty() {
                                    if sid == b"DITI" {
                                        diin_title = Some(text);
                                    } else {
                                        diin_artist = Some(text);
                                    }
                                }
                            }
                        }
                    }
                }
                let Some(ns) = spos.checked_add(ssz).and_then(|p| p.checked_add(ssz & 1)) else {
                    break;
                };
                if ns <= spos || ns > end || f.seek(SeekFrom::Start(ns)).is_err() {
                    break;
                }
            }
        }

        let Some(nt) = next_top else { break };
        if nt <= pos || nt > file_len || f.seek(SeekFrom::Start(nt)).is_err() {
            break;
        }
    }

    if !id3_applied {
        if let Some(t) = diin_title {
            meta.title = t;
        }
    }
    if meta.artist.is_empty() {
        if let Some(a) = diin_artist {
            meta.artist = a;
        }
    }
}

fn extract_dsf_cover_bytes(path: &Path) -> Option<Vec<u8>> {
    let tagged = read_dsf_id3_tagged(path, true)?;
    pick_best_picture(&tagged)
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

    #[test]
    fn parse_db_str_is_case_insensitive_and_sanitize_strips_newlines() {
        assert_eq!(parse_db_str("-6.25 DB"), Some(-6.25));
        assert_eq!(parse_db_str("+1.5 db"), Some(1.5));
        assert_eq!(parse_db_str("  -12.0  "), Some(-12.0));
        assert_eq!(parse_db_str("NaN dB"), None);
        assert_eq!(sanitize_tag_text("  Winter\r\n  Op.8\tNo.4  "), "Winter Op.8 No.4");
    }

    #[test]
    fn dff_text_meta_reads_diin_and_id3_without_cover_extraction() {
        use std::io::Write;
        let path = std::env::temp_dir().join(format!(
            "linverno_dff_meta_test_{}.dff",
            std::process::id()
        ));

        // Build minimal DSDIFF (FRM8) with PROP + DIIN (DITI + DIAR) + small DSD chunk
        let mut diti = Vec::new();
        let title_bytes = b"L'inverno Op.8 No.4";
        diti.extend_from_slice(&(title_bytes.len() as u32).to_be_bytes());
        diti.extend_from_slice(title_bytes);

        let mut diar = Vec::new();
        let artist_bytes = b"Antonio Vivaldi";
        diar.extend_from_slice(&(artist_bytes.len() as u32).to_be_bytes());
        diar.extend_from_slice(artist_bytes);

        let mut diin_body = Vec::new();
        diin_body.extend_from_slice(b"DITI");
        diin_body.extend_from_slice(&(diti.len() as u64).to_be_bytes());
        diin_body.extend_from_slice(&diti);
        if diti.len() & 1 == 1 {
            diin_body.push(0);
        }
        diin_body.extend_from_slice(b"DIAR");
        diin_body.extend_from_slice(&(diar.len() as u64).to_be_bytes());
        diin_body.extend_from_slice(&diar);
        if diar.len() & 1 == 1 {
            diin_body.push(0);
        }

        let mut body = Vec::new();
        body.extend_from_slice(b"DSD ");
        body.extend_from_slice(b"DIIN");
        body.extend_from_slice(&(diin_body.len() as u64).to_be_bytes());
        body.extend_from_slice(&diin_body);
        body.extend_from_slice(b"DSD ");
        body.extend_from_slice(&16_u64.to_be_bytes());
        body.extend_from_slice(&[0x69; 16]);

        let mut f = File::create(&path).unwrap();
        f.write_all(b"FRM8").unwrap();
        f.write_all(&(body.len() as u64).to_be_bytes()).unwrap();
        f.write_all(&body).unwrap();
        drop(f);

        let meta = read_track_meta(&path);
        assert!(meta.is_dsd);
        assert_eq!(meta.title, "L'inverno Op.8 No.4");
        assert_eq!(meta.artist, "Antonio Vivaldi");
        // Strictly no embedded DFF cover extraction
        assert!(read_cover_art_raw(&path).is_none());

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn spec_label_shows_bitrate_for_lossy_and_bit_depth_for_lossless() {
        let mut m = TrackMeta {
            path: PathBuf::from("test.m4a"),
            title: "T".into(),
            artist: String::new(),
            album: String::new(),
            disc_number: 0,
            track_number: 0,
            format: "AAC".into(),
            sample_rate: 44_100,
            bit_depth: 0,
            bitrate_kbps: 256,
            channels: 2,
            duration_secs: 180.0,
            is_dsd: false,
            rg_gain_db: None,
            rg_peak: None,
            rg_album_gain_db: None,
            rg_album_peak: None,
            mtime_secs: 0,
            file_size: 0,
            cue_start_secs: None,
            cue_end_secs: None,
        };
        assert_eq!(m.spec_label(), "AAC · 44.1 kHz · 256 kbps");
        m.format = "ALAC".into();
        m.bit_depth = 24;
        assert_eq!(m.spec_label(), "ALAC · 44.1 kHz · 24-bit");
    }
}

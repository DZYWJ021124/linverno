use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::tags::{TrackMeta, is_audio_file, is_playlist_file, read_track_meta};

#[derive(Clone)]
pub struct TrackEntry {
    pub seq: usize,
    pub meta: TrackMeta,
    pub spec: String,
    pub path_key: String,
    pub offline: bool,
    // Pre-lowercased sort & search keys so filtering/sorting never reallocates per comparison.
    pub title_lc: String,
    pub artist_lc: String,
    pub album_lc: String,
    pub spec_lc: String,
}

impl TrackEntry {
    pub fn new(seq: usize, meta: TrackMeta) -> Self {
        let spec = meta.spec_label();
        let path_key = track_key(&meta);
        let title_lc = meta.title.to_lowercase();
        let artist_lc = meta.artist.to_lowercase();
        let album_lc = meta.album.to_lowercase();
        let spec_lc = spec.to_lowercase();
        Self {
            seq,
            meta,
            spec,
            path_key,
            offline: false,
            title_lc,
            artist_lc,
            album_lc,
            spec_lc,
        }
    }
}

pub fn canonical_key(path: &Path) -> String {
    path.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

/// Unique deduplication & session-restore key for a track (distinguishes virtual CUE slices
/// inside the same backing audio image by their `cue_start_secs` timestamp).
pub fn track_key(meta: &TrackMeta) -> String {
    let base = canonical_key(&meta.path);
    match meta.cue_start_secs {
        Some(s) => format!("{base}#cue:{s:.3}"),
        None => base,
    }
}

/// Collects `TrackMeta` entries from arbitrary dropped/picked inputs:
/// individual audio files, `.m3u` / `.m3u8` playlists, `.cue` cue sheets, and folders (recursively).
/// Skips entries already present in `seen` (updating `seen` in place) and returns `(added, skipped)`.
pub fn collect_track_metas(
    inputs: &[PathBuf],
    seen: &mut HashSet<String>,
) -> (Vec<TrackMeta>, usize) {
    let mut added = Vec::new();
    let mut skipped = 0_usize;

    let mut raw_files = Vec::new();
    for p in inputs {
        if p.is_file() {
            if is_audio_file(p) || is_playlist_file(p) {
                raw_files.push(p.clone());
            }
        } else if p.is_dir() {
            walk_dir_sorted(p, &mut raw_files);
        }
    }

    // Track which audio files are already expanded by a `.cue` in the same folder import so
    // dropping a folder containing `Album.flac` + `Album.cue` doesn't duplicate the whole image!
    let mut cue_referenced: HashSet<String> = HashSet::new();
    let mut cue_metas: Vec<TrackMeta> = Vec::new();
    let mut other_files: Vec<PathBuf> = Vec::new();

    for p in raw_files {
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext == "cue" {
            let parsed = parse_cue_file(&p);
            for m in &parsed {
                cue_referenced.insert(canonical_key(&m.path));
            }
            cue_metas.extend(parsed);
        } else {
            other_files.push(p);
        }
    }

    // 1. Add CUE virtual tracks first
    for m in cue_metas {
        let key = track_key(&m);
        if seen.insert(key) {
            added.push(m);
        } else {
            skipped += 1;
        }
    }

    // 2. Add `.m3u` / `.m3u8` playlist entries & regular audio files
    for p in other_files {
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext == "m3u" || ext == "m3u8" {
            for target in parse_m3u_file(&p) {
                if !target.exists() {
                    continue;
                }
                let t_ext = target
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if t_ext == "cue" {
                    for m in parse_cue_file(&target) {
                        let key = track_key(&m);
                        if seen.insert(key) {
                            added.push(m);
                        } else {
                            skipped += 1;
                        }
                    }
                } else if is_audio_file(&target) {
                    let key = canonical_key(&target);
                    if seen.insert(key) {
                        added.push(read_track_meta(&target));
                    } else {
                        skipped += 1;
                    }
                }
            }
        } else if is_audio_file(&p) {
            let key = canonical_key(&p);
            if cue_referenced.contains(&key) {
                continue;
            }
            if seen.insert(key) {
                added.push(read_track_meta(&p));
            } else {
                skipped += 1;
            }
        }
    }

    (added, skipped)
}

fn walk_dir_sorted(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            walk_dir_sorted(&p, out);
        } else if p.is_file() && (is_audio_file(&p) || is_playlist_file(&p)) {
            out.push(p);
        }
    }
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn MultiByteToWideChar(
        code_page: u32,
        dw_flags: u32,
        lp_multi_byte_str: *const u8,
        cb_multi_byte: i32,
        lp_wide_char_str: *mut u16,
        cch_wide_char: i32,
    ) -> i32;
}

#[cfg(windows)]
fn decode_windows_codepage(bytes: &[u8], code_page: u32) -> Option<String> {
    const MB_ERR_INVALID_CHARS: u32 = 0x0000_0008;
    if bytes.is_empty() {
        return Some(String::new());
    }
    let len = i32::try_from(bytes.len()).ok()?;
    let wide_len = unsafe {
        MultiByteToWideChar(
            code_page,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            len,
            std::ptr::null_mut(),
            0,
        )
    };
    if wide_len <= 0 {
        return None;
    }
    let mut wide = vec![0u16; wide_len as usize];
    let written = unsafe {
        MultiByteToWideChar(
            code_page,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            len,
            wide.as_mut_ptr(),
            wide_len,
        )
    };
    if written <= 0 {
        return None;
    }
    String::from_utf16(&wide[..written as usize]).ok()
}

/// Scores a decoded CJK/Latin candidate string to disambiguate Shift-JIS vs GB18030/GBK.
#[cfg(windows)]
fn score_decoded_text(s: &str, is_shift_jis: bool) -> i64 {
    let mut score = 0_i64;
    for ch in s.chars() {
        let cp = ch as u32;
        if ch.is_ascii() {
            if ch.is_ascii_control() && ch != '\n' && ch != '\r' && ch != '\t' {
                score -= 20;
            }
            continue;
        }
        if (0x3040..=0x309F).contains(&cp) || (0x30A0..=0x30FF).contains(&cp) {
            // Full-width Japanese Hiragana / Katakana strongly signals Shift-JIS
            score += if is_shift_jis { 8 } else { 3 };
        } else if (0xFF61..=0xFF9F).contains(&cp) {
            // Half-width Katakana (0xA1..0xDF) is the #1 signature of Chinese GBK mis-decoded as Shift-JIS!
            score -= 6;
        } else if (0x4E00..=0x9FFF).contains(&cp) {
            // CJK Unified Ideographs
            score += 3;
        } else if matches!(
            ch,
            '・' | 'ー' | '「' | '」' | '『' | '』' | '（' | '）' | '《' | '》' | '【' | '】'
                | '、' | '。' | '：' | '！' | '？' | '～' | '♪' | '☆' | '★' | '†'
        ) {
            score += 4;
        } else if (0x00A0..=0x024F).contains(&cp) {
            // Latin accented (European classical titles)
            score += 2;
        } else if (0xE000..=0xF8FF).contains(&cp) || ch == '\u{FFFD}' {
            score -= 25;
        } else {
            // Box drawing, Greek/Cyrillic noise from wrong CJK codepage decode
            score -= 5;
        }
    }
    score
}

/// Decodes playlist / CUE sheet bytes with automatic encoding detection:
/// UTF-8 BOM → UTF-16 LE/BE BOM → strict UTF-8 → Shift-JIS (CP932) / GB18030 (CP54936) /
/// GBK (CP936) / Windows-1252 → lossy UTF-8 fallback.
pub fn decode_text_bytes(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return utf8.to_string();
    }

    #[cfg(windows)]
    {
        let sjis = decode_windows_codepage(bytes, 932);
        let gb = decode_windows_codepage(bytes, 54936)
            .or_else(|| decode_windows_codepage(bytes, 936));
        match (sjis, gb) {
            (Some(j), Some(g)) => {
                if score_decoded_text(&j, true) >= score_decoded_text(&g, false) {
                    return j;
                } else {
                    return g;
                }
            }
            (Some(j), None) => return j,
            (None, Some(g)) => return g,
            (None, None) => {
                if let Some(lat) = decode_windows_codepage(bytes, 1252) {
                    return lat;
                }
            }
        }
    }

    String::from_utf8_lossy(bytes).into_owned()
}

/// Parses an `.m3u` or `.m3u8` playlist file into resolved local `PathBuf`s.
pub fn parse_m3u_file(path: &Path) -> Vec<PathBuf> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let text = decode_text_bytes(&bytes);
    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
    parse_m3u_str(&text, base_dir)
}

fn parse_m3u_str(text: &str, base_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let mut line = raw_line.trim();
        if idx == 0 {
            line = line.trim_start_matches('\u{FEFF}');
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Skip HTTP/HTTPS streaming URLs
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            continue;
        }
        let cleaned = if let Some(rest) = line.strip_prefix("file:///") {
            rest.replace("%20", " ")
        } else {
            line.to_string()
        };
        let cand = PathBuf::from(&cleaned);
        let resolved = if cand.is_absolute() {
            cand
        } else {
            base_dir.join(cand)
        };
        out.push(resolved);
    }
    out
}

/// Parses a `.cue` sheet (single-image FLAC/WAV + CUE or multi-file CUE) into `TrackMeta` entries.
pub fn parse_cue_file(cue_path: &Path) -> Vec<TrackMeta> {
    let Ok(bytes) = fs::read(cue_path) else {
        return Vec::new();
    };
    let text = decode_text_bytes(&bytes);
    let base_dir = cue_path.parent().unwrap_or_else(|| Path::new("."));
    parse_cue_str(&text, base_dir)
}

#[derive(Clone, Debug)]
struct RawCueTrack {
    file: PathBuf,
    track_no: u32,
    title: String,
    performer: String,
    index00: Option<f64>,
    index01: Option<f64>,
}

fn parse_cue_timestamp(ts: &str) -> Option<f64> {
    let parts: Vec<&str> = ts.trim().split(':').collect();
    if parts.len() != 3 {
        return None;
    }
    let mins: f64 = parts[0].parse().ok()?;
    let secs: f64 = parts[1].parse().ok()?;
    let frames: f64 = parts[2].parse().ok()?; // 75 CD frames per second
    Some(mins * 60.0 + secs + frames / 75.0)
}

fn extract_cue_arg(rest: &str) -> String {
    let r = rest.trim();
    if let Some(after_q) = r.strip_prefix('"') {
        if let Some(end_q) = after_q.find('"') {
            return after_q[..end_q].trim().to_string();
        }
    }
    r.trim_matches('"').trim().to_string()
}

fn parse_cue_str(text: &str, base_dir: &Path) -> Vec<TrackMeta> {
    let mut album_title = String::new();
    let mut album_performer = String::new();
    let mut disc_number: u32 = 0;
    let mut cur_file: Option<PathBuf> = None;
    let mut raw_tracks: Vec<RawCueTrack> = Vec::new();
    let mut in_track = false;

    for (idx, raw_line) in text.lines().enumerate() {
        let mut line = raw_line.trim();
        if idx == 0 {
            line = line.trim_start_matches('\u{FEFF}');
        }
        if line.is_empty() {
            continue;
        }
        let upper = line.to_ascii_uppercase();
        if upper.starts_with("REM ") {
            if let Some(rest) = upper.strip_prefix("REM DISCNUMBER ") {
                if let Ok(d) = rest.trim().trim_matches('"').parse::<u32>() {
                    disc_number = d;
                }
            }
            continue;
        } else if upper.starts_with("FILE ") {
            let fname = extract_cue_arg(&line[5..]);
            if !fname.is_empty() {
                let p = PathBuf::from(&fname);
                let resolved = if p.is_absolute() {
                    p
                } else {
                    base_dir.join(&p)
                };
                // Fallback: if CUE says `Album.wav` but folder actually has `Album.flac`, match stem!
                let resolved = if resolved.exists() {
                    resolved
                } else if let Some(stem) = resolved.file_stem() {
                    let mut alt = resolved.clone();
                    for ext in ["flac", "wav", "m4a", "mp3", "dsf"] {
                        let cand = base_dir.join(format!("{}.{ext}", stem.to_string_lossy()));
                        if cand.exists() {
                            alt = cand;
                            break;
                        }
                    }
                    alt
                } else {
                    resolved
                };
                cur_file = Some(resolved);
            }
            in_track = false;
        } else if upper.starts_with("TRACK ") {
            let toks: Vec<&str> = line.split_whitespace().collect();
            let tr_no = toks.get(1).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
            let is_audio = toks
                .get(2)
                .map(|s| s.eq_ignore_ascii_case("AUDIO"))
                .unwrap_or(true);
            if is_audio {
                if let Some(ref f) = cur_file {
                    raw_tracks.push(RawCueTrack {
                        file: f.clone(),
                        track_no: tr_no,
                        title: String::new(),
                        performer: String::new(),
                        index00: None,
                        index01: None,
                    });
                    in_track = true;
                }
            } else {
                in_track = false;
            }
        } else if upper.starts_with("TITLE ") {
            let val = extract_cue_arg(&line[6..]);
            if in_track {
                if let Some(tr) = raw_tracks.last_mut() {
                    tr.title = val;
                }
            } else if album_title.is_empty() {
                album_title = val;
            }
        } else if upper.starts_with("PERFORMER ") {
            let val = extract_cue_arg(&line[10..]);
            if in_track {
                if let Some(tr) = raw_tracks.last_mut() {
                    tr.performer = val;
                }
            } else if album_performer.is_empty() {
                album_performer = val;
            }
        } else if upper.starts_with("INDEX ") && in_track {
            let toks: Vec<&str> = line.split_whitespace().collect();
            if toks.len() >= 3 {
                if let Some(secs) = parse_cue_timestamp(toks[2]) {
                    if let Some(tr) = raw_tracks.last_mut() {
                        match toks[1] {
                            "00" => tr.index00 = Some(secs),
                            "01" => tr.index01 = Some(secs),
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    // Cache backing-file audio properties (sample rate, bit depth, total duration) once per FILE
    let mut base_cache: std::collections::HashMap<String, TrackMeta> =
        std::collections::HashMap::new();
    let mut result = Vec::new();

    for i in 0..raw_tracks.len() {
        let tr = &raw_tracks[i];
        if !tr.file.exists() {
            continue;
        }
        let file_key = canonical_key(&tr.file);
        let base_meta = base_cache
            .entry(file_key.clone())
            .or_insert_with(|| read_track_meta(&tr.file))
            .clone();

        let start_secs = tr.index01.or(tr.index00).unwrap_or(0.0);
        // End boundary is next track's INDEX 00 / INDEX 01 if it references the SAME backing file
        let end_secs = raw_tracks.get(i + 1).and_then(|next| {
            if canonical_key(&next.file) == file_key {
                next.index00.or(next.index01)
            } else {
                None
            }
        });

        let seg_dur = match end_secs {
            Some(e) if e > start_secs => (e - start_secs) as f32,
            _ => (base_meta.duration_secs as f64 - start_secs).max(0.0) as f32,
        };

        let mut meta = base_meta;
        if !tr.title.is_empty() {
            meta.title = tr.title.clone();
        } else if tr.track_no > 0 {
            meta.title = format!("Track {:02}", tr.track_no);
        }
        if !tr.performer.is_empty() {
            meta.artist = tr.performer.clone();
        } else if !album_performer.is_empty() {
            meta.artist = album_performer.clone();
        }
        if !album_title.is_empty() {
            meta.album = album_title.clone();
        }
        if disc_number > 0 {
            meta.disc_number = disc_number;
        }
        if tr.track_no > 0 {
            meta.track_number = tr.track_no;
        }
        meta.duration_secs = seg_dur;
        // Mark as CUE virtual track slice whenever the sheet splits a file or has non-zero offset
        let same_file_count = raw_tracks
            .iter()
            .filter(|t| canonical_key(&t.file) == file_key)
            .count();
        if same_file_count > 1 || start_secs > 0.0 || end_secs.is_some() {
            meta.cue_start_secs = Some(start_secs);
            meta.cue_end_secs = end_secs;
        }
        result.push(meta);
    }

    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortMode {
    Import,
    TitleAsc,
    TitleDesc,
    ArtistAsc,
    ArtistDesc,
    AlbumAsc,
    AlbumDesc,
    DurationAsc,
    DurationDesc,
}

impl SortMode {
    pub fn from_idx(i: u8) -> Self {
        match i {
            1 => Self::TitleAsc,
            2 => Self::TitleDesc,
            3 => Self::ArtistAsc,
            4 => Self::ArtistDesc,
            5 => Self::AlbumAsc,
            6 => Self::AlbumDesc,
            7 => Self::DurationAsc,
            8 => Self::DurationDesc,
            _ => Self::Import,
        }
    }

    pub fn to_idx(self) -> u8 {
        match self {
            Self::Import => 0,
            Self::TitleAsc => 1,
            Self::TitleDesc => 2,
            Self::ArtistAsc => 3,
            Self::ArtistDesc => 4,
            Self::AlbumAsc => 5,
            Self::AlbumDesc => 6,
            Self::DurationAsc => 7,
            Self::DurationDesc => 8,
        }
    }

    pub fn cycle_title(self) -> Self {
        match self {
            Self::TitleAsc => Self::TitleDesc,
            Self::TitleDesc => Self::Import,
            _ => Self::TitleAsc,
        }
    }

    pub fn cycle_artist(self) -> Self {
        match self {
            Self::ArtistAsc => Self::ArtistDesc,
            Self::ArtistDesc => Self::Import,
            _ => Self::ArtistAsc,
        }
    }

    pub fn cycle_album(self) -> Self {
        match self {
            Self::AlbumAsc => Self::AlbumDesc,
            Self::AlbumDesc => Self::Import,
            _ => Self::AlbumAsc,
        }
    }

    pub fn cycle_duration(self) -> Self {
        match self {
            Self::DurationAsc => Self::DurationDesc,
            Self::DurationDesc => Self::Import,
            _ => Self::DurationAsc,
        }
    }
}

pub fn fmt_time(sec: f32) -> String {
    if !sec.is_finite() || sec < 0.0 {
        return "0:00".to_string();
    }
    let s = sec as u32;
    format!("{}:{:02}", s / 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m3u8_parser_resolves_relative_and_skips_comments_and_urls() {
        let sample = "\u{FEFF}#EXTM3U\n#EXTINF:210,Vivaldi - Winter\nsub/01_winter.flac\nhttps://example.com/stream.mp3\n\nC:\\Music\\02_summer.wav\n";
        let base = Path::new("D:\\Audio");
        let parsed = parse_m3u_str(sample, base);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0], PathBuf::from("D:\\Audio\\sub\\01_winter.flac"));
        assert_eq!(parsed[1], PathBuf::from("C:\\Music\\02_summer.wav"));
    }

    #[test]
    fn cue_timestamp_and_sheet_parser_splits_virtual_tracks() {
        assert!((parse_cue_timestamp("03:45:37").unwrap() - (225.0 + 37.0 / 75.0)).abs() < 1e-6);

        let dir = std::env::temp_dir().join("linverno_cue_test");
        let _ = fs::create_dir_all(&dir);
        let dummy_audio = dir.join("FourSeasons.wav");
        // Minimal empty file just so `.exists()` passes during CUE parsing test
        let _ = fs::write(&dummy_audio, b"RIFF\x24\0\0\0WAVEfmt ");

        let cue = r#"
REM GENRE Classical
PERFORMER "Antonio Vivaldi"
TITLE "The Four Seasons"
FILE "FourSeasons.wav" WAVE
  TRACK 01 AUDIO
    TITLE "Allegro non molto"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Largo"
    PERFORMER "Solo Violin"
    INDEX 00 03:20:00
    INDEX 01 03:22:00
  TRACK 03 AUDIO
    TITLE "Allegro"
    INDEX 01 05:40:37
"#;
        let tracks = parse_cue_str(cue, &dir);
        let _ = fs::remove_file(&dummy_audio);
        let _ = fs::remove_dir(&dir);

        assert_eq!(tracks.len(), 3);
        assert_eq!(tracks[0].title, "Allegro non molto");
        assert_eq!(tracks[0].artist, "Antonio Vivaldi");
        assert_eq!(tracks[0].album, "The Four Seasons");
        assert_eq!(tracks[0].cue_start_secs, Some(0.0));
        assert_eq!(tracks[0].cue_end_secs, Some(200.0));

        assert_eq!(tracks[1].title, "Largo");
        assert_eq!(tracks[1].artist, "Solo Violin");
        assert_eq!(tracks[1].cue_start_secs, Some(202.0));
        assert!((tracks[1].cue_end_secs.unwrap() - (340.0 + 37.0 / 75.0)).abs() < 1e-5);

        assert_eq!(tracks[2].title, "Allegro");
        assert_eq!(tracks[2].cue_end_secs, None);
        assert_ne!(track_key(&tracks[0]), track_key(&tracks[1]));
    }

    #[test]
    fn text_encoding_autodetects_utf8_utf16_shift_jis_and_gbk() {
        // 1. UTF-8
        assert_eq!(decode_text_bytes("四季・冬".as_bytes()), "四季・冬");

        // 2. UTF-16 LE with BOM
        let mut utf16le = vec![0xFF, 0xFE];
        for u in "ヴィヴァルディ".encode_utf16() {
            utf16le.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode_text_bytes(&utf16le), "ヴィヴァルディ");

        // 3. UTF-16 BE with BOM
        let mut utf16be = vec![0xFE, 0xFF];
        for u in "四季".encode_utf16() {
            utf16be.extend_from_slice(&u.to_be_bytes());
        }
        assert_eq!(decode_text_bytes(&utf16be), "四季");

        // 4. Japanese Shift-JIS: `TITLE "冬の協奏曲・アリア"` (contains Katakana アリア -> Shift-JIS)
        // 冬=0x93,0x7E  の=0x82,0xCC  ア=0x83,0x41  リ=0x83,0x8A  ア=0x83,0x41
        let sjis_bytes: &[u8] = &[
            b'T', b'I', b'T', b'L', b'E', b' ', b'"',
            0x93, 0x7E, 0x82, 0xCC, 0x83, 0x41, 0x83, 0x8A, 0x83, 0x41,
            b'"',
        ];
        assert_eq!(decode_text_bytes(sjis_bytes), "TITLE \"冬のアリア\"");

        // 5. Chinese GBK: `TITLE "维瓦尔第四季"`
        // 维=0xCE,0xAC  瓦=0xCD,0xDF  尔=0xB6,0xFB  第=0xB5,0xDA  四=0xCB,0xC4  季=0xBC,0xBE
        let gbk_bytes: &[u8] = &[
            b'T', b'I', b'T', b'L', b'E', b' ', b'"',
            0xCE, 0xAC, 0xCD, 0xDF, 0xB6, 0xFB, 0xB5, 0xDA, 0xCB, 0xC4, 0xBC, 0xBE,
            b'"',
        ];
        assert_eq!(decode_text_bytes(gbk_bytes), "TITLE \"维瓦尔第四季\"");
    }

    #[test]
    fn sort_mode_duration_roundtrip_and_preserves_legacy_indices() {
        for idx in 0..=8_u8 {
            let mode = SortMode::from_idx(idx);
            assert_eq!(mode.to_idx(), idx);
        }
        assert_eq!(SortMode::Import.cycle_duration(), SortMode::DurationAsc);
        assert_eq!(SortMode::DurationAsc.cycle_duration(), SortMode::DurationDesc);
        assert_eq!(SortMode::DurationDesc.cycle_duration(), SortMode::Import);
    }
}

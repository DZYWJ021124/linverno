use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::storage::atomic_write;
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

/// Reads `TrackMeta` for `paths` in parallel using scoped standard-library worker threads
/// whenever `paths.len() >= 8`, preserving exact deterministic input ordering (zero extra crates).
fn read_track_metas_parallel(paths: &[PathBuf]) -> Vec<TrackMeta> {
    let n = paths.len();
    if n < 8 {
        return paths.iter().map(|p| read_track_meta(p)).collect();
    }
    let workers = std::thread::available_parallelism()
        .map(|c| c.get())
        .unwrap_or(4)
        .clamp(2, 8)
        .min(n);
    let chunk_size = n.div_ceil(workers);
    let mut results: Vec<Option<TrackMeta>> = (0..n).map(|_| None).collect();

    std::thread::scope(|scope| {
        for (chunk_idx, out_chunk) in results.chunks_mut(chunk_size).enumerate() {
            let start = chunk_idx * chunk_size;
            let in_chunk = &paths[start..start + out_chunk.len()];
            scope.spawn(move || {
                for (slot, path) in out_chunk.iter_mut().zip(in_chunk.iter()) {
                    *slot = Some(read_track_meta(path));
                }
            });
        }
    });

    results.into_iter().flatten().collect()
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

    // 2. Collect deduplicated regular audio paths & embedded playlist CUE slices in exact order,
    //    then batch-parse regular audio tags in parallel.
    enum PendingItem {
        CueTrack(TrackMeta),
        Audio,
    }
    let mut pending: Vec<PendingItem> = Vec::new();
    let mut audio_paths: Vec<PathBuf> = Vec::new();

    for p in other_files {
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext == "m3u" || ext == "m3u8" || ext == "pls" {
            let entries = if ext == "pls" {
                parse_pls_file(&p)
            } else {
                parse_m3u_file(&p)
            };
            for target in entries {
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
                            pending.push(PendingItem::CueTrack(m));
                        } else {
                            skipped += 1;
                        }
                    }
                } else if is_audio_file(&target) {
                    let key = canonical_key(&target);
                    if cue_referenced.contains(&key) {
                        continue;
                    }
                    if seen.insert(key) {
                        audio_paths.push(target);
                        pending.push(PendingItem::Audio);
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
                audio_paths.push(p);
                pending.push(PendingItem::Audio);
            } else {
                skipped += 1;
            }
        }
    }

    let mut parsed_audio = read_track_metas_parallel(&audio_paths).into_iter();
    for item in pending {
        match item {
            PendingItem::CueTrack(m) => added.push(m),
            PendingItem::Audio => {
                if let Some(m) = parsed_audio.next() {
                    added.push(m);
                }
            }
        }
    }

    (added, skipped)
}

#[derive(Clone, Debug, Default)]
pub struct PlaylistLoadResult {
    pub metas: Vec<TrackMeta>,
    pub missing_count: usize,
}

/// Loads a single standard playlist file (`.m3u8`, `.m3u`, `.pls`, or `.cue`) in exact playlist
/// order, returning loaded tracks plus missing count for creating a fresh Library.
pub fn load_playlist_tracks(path: &Path) -> PlaylistLoadResult {
    let mut res = PlaylistLoadResult::default();
    let mut seen = HashSet::new();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if ext == "cue" {
        for m in parse_cue_file(path) {
            if seen.insert(track_key(&m)) {
                res.metas.push(m);
            }
        }
        return res;
    }

    let targets = if ext == "pls" {
        parse_pls_file(path)
    } else if ext == "m3u" || ext == "m3u8" {
        parse_m3u_file(path)
    } else {
        return res;
    };

    enum PlPending {
        Cue(TrackMeta),
        Audio,
    }
    let mut order = Vec::new();
    let mut audio_paths = Vec::new();

    for target in targets {
        if !target.exists() {
            res.missing_count += 1;
            continue;
        }
        let t_ext = target
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if t_ext == "cue" {
            let cue_tracks = parse_cue_file(&target);
            if cue_tracks.is_empty() {
                res.missing_count += 1;
                continue;
            }
            for m in cue_tracks {
                if seen.insert(track_key(&m)) {
                    order.push(PlPending::Cue(m));
                }
            }
        } else if is_audio_file(&target) {
            let key = canonical_key(&target);
            if seen.insert(key) {
                audio_paths.push(target);
                order.push(PlPending::Audio);
            }
        } else {
            res.missing_count += 1;
        }
    }

    let mut parsed_audio = read_track_metas_parallel(&audio_paths).into_iter();
    for item in order {
        match item {
            PlPending::Cue(m) => res.metas.push(m),
            PlPending::Audio => {
                if let Some(m) = parsed_audio.next() {
                    res.metas.push(m);
                }
            }
        }
    }
    res
}

const MAX_DIR_WALK_DEPTH: usize = 64;

fn walk_dir_sorted(dir: &Path, out: &mut Vec<PathBuf>) {
    walk_dir_sorted_inner(dir, out, 0);
}

fn walk_dir_sorted_inner(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth >= MAX_DIR_WALK_DEPTH {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            walk_dir_sorted_inner(&p, out, depth + 1);
        } else if meta.is_file() && (is_audio_file(&p) || is_playlist_file(&p)) {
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
        // Detect isolated Western European CP1252 diacritics/punctuation (e.g. "Für Elise", "Étude")
        // where high bytes never appear in consecutive pairs (`>= 0x80` followed by `>= 0x80`),
        // preventing Shift-JIS/GBK from swallowing the following ASCII letter into CJK mojibake.
        let has_high_pair = bytes.windows(2).any(|w| w[0] >= 0x80 && w[1] >= 0x80);
        let all_plausible_cp1252 = !has_high_pair
            && bytes
                .iter()
                .filter(|&&b| b >= 0x80)
                .all(|&b| b >= 0xA0 || matches!(b, 0x85 | 0x91..=0x97));
        if all_plausible_cp1252 {
            if let Some(lat) = decode_windows_codepage(bytes, 1252) {
                return lat;
            }
        }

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

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Lexically resolves `.` and `..` components without requiring filesystem access.
fn normalize_path_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {
                    // Never climb above filesystem root (`D:\..` -> `D:\`)
                }
                _ => {
                    // Preserve leading `..` chains (`../../foo` -> `../../foo`)
                    out.push(comp.as_os_str());
                }
            },
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn resolve_playlist_entry_path(raw: &str, base_dir: &Path) -> Option<PathBuf> {
    let line = raw.trim().trim_matches('"');
    if line.is_empty() {
        return None;
    }
    let lower = line.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("rtsp://")
        || lower.starts_with("mms://")
    {
        return None;
    }
    let cleaned = if lower.starts_with("file://") {
        let rest = &line[7..];
        let rest_lc = rest.to_ascii_lowercase();
        let rest = if rest_lc.starts_with("localhost/") || rest_lc.starts_with("localhost\\") {
            &rest[9..]
        } else {
            rest
        };
        let decoded = percent_decode_utf8(rest);
        let bytes = decoded.as_bytes();
        // `file:///C:/Music/...` -> `C:/Music/...`; `file://server/share/...` -> `\\server\share\...`
        if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
            decoded[1..].to_string()
        } else if !decoded.starts_with('/') && !decoded.starts_with('\\') && decoded.contains('/') {
            format!("\\\\{}", decoded.replace('/', "\\"))
        } else {
            decoded
        }
    } else {
        line.to_string()
    };
    let cand = PathBuf::from(&cleaned);
    let joined = if cand.is_absolute() {
        cand
    } else {
        base_dir.join(cand)
    };
    Some(normalize_path_lexical(&joined))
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
        if let Some(resolved) = resolve_playlist_entry_path(line, base_dir) {
            out.push(resolved);
        }
    }
    out
}

/// Parses a standard `.pls` playlist file (`[playlist]` / `File1=...`) into resolved local `PathBuf`s
/// ordered strictly by entry index.
pub fn parse_pls_file(path: &Path) -> Vec<PathBuf> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let text = decode_text_bytes(&bytes);
    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
    parse_pls_str(&text, base_dir)
}

fn parse_pls_str(text: &str, base_dir: &Path) -> Vec<PathBuf> {
    let mut indexed: Vec<(usize, PathBuf)> = Vec::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let mut line = raw_line.trim();
        if idx == 0 {
            line = line.trim_start_matches('\u{FEFF}');
        }
        if line.is_empty() || line.starts_with('[') || line.starts_with(';') || line.starts_with('#')
        {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if key.len() > 4 && key[..4].eq_ignore_ascii_case("file") {
            if let Ok(num) = key[4..].parse::<usize>() {
                if let Some(resolved) = resolve_playlist_entry_path(v, base_dir) {
                    indexed.push((num, resolved));
                }
            }
        }
    }
    indexed.sort_by_key(|(num, _)| *num);
    indexed.into_iter().map(|(_, p)| p).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaylistExportScope {
    /// All tracks in the Library, ordered by the active sort mode (ignoring any search filter).
    FullLibrary,
    /// Only the tracks currently matching the active search filter, in visible order.
    VisibleFiltered,
    /// Selected tracks in visible order (or explicit sequence IDs from a context menu).
    Selected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaylistFormat {
    M3u8,
    M3u,
    Pls,
}

impl PlaylistFormat {
    pub fn from_path(path: &Path) -> Self {
        match path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref()
        {
            Some("pls") => Self::Pls,
            Some("m3u") => Self::M3u,
            _ => Self::M3u8,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlaylistExportStats {
    pub written: usize,
    pub cue_collapsed: usize,
}

/// Formats a track path for playlist output: uses a clean portable relative path when the track
/// resides inside `playlist_dir`, and keeps the absolute path otherwise so moving the playlist
/// file elsewhere on the system does not break links.
pub fn format_playlist_path(track_path: &Path, playlist_dir: &Path) -> String {
    let norm_track = normalize_path_lexical(track_path);
    let norm_dir = normalize_path_lexical(playlist_dir);
    let track_key_str = canonical_key(&norm_track);
    let dir_key_str = canonical_key(&norm_dir);

    if !dir_key_str.is_empty() && track_key_str.starts_with(&dir_key_str) {
        let rest_start = dir_key_str.len();
        let norm_track_str = norm_track.to_string_lossy().replace('/', "\\");
        if norm_track_str.len() > rest_start
            && norm_track_str.as_bytes()[rest_start] == b'\\'
        {
            let rel = &norm_track_str[rest_start + 1..];
            if !rel.is_empty() {
                return rel.replace('\\', "/");
            }
        }
    }
    norm_track.to_string_lossy().into_owned()
}

fn sanitize_playlist_text(s: &str) -> String {
    s.replace(['\r', '\n'], " ").trim().to_string()
}

fn playlist_display_title(meta: &TrackMeta) -> String {
    let title = sanitize_playlist_text(&meta.title);
    let title = if title.is_empty() {
        TrackMeta::fallback_title(&meta.path)
    } else {
        title
    };
    let artist = sanitize_playlist_text(&meta.artist);
    if !artist.is_empty() && !artist.eq_ignore_ascii_case("Unknown Artist") {
        format!("{artist} - {title}")
    } else {
        title
    }
}

/// Serializes tracks to a standard Extended M3U8, M3U, or PLS playlist string.
/// Automatically deduplicates backing file paths (e.g., multiple virtual CUE slices pointing to
/// the same single-image FLAC) so external players never receive duplicate file entries.
pub fn serialize_playlist(
    tracks: &[&TrackMeta],
    playlist_dir: &Path,
    fmt: PlaylistFormat,
) -> (String, PlaylistExportStats) {
    let mut stats = PlaylistExportStats::default();
    let mut seen_files: HashSet<String> = HashSet::new();
    let mut entries: Vec<(&TrackMeta, String)> = Vec::with_capacity(tracks.len());

    for &meta in tracks {
        let file_key = canonical_key(&meta.path);
        if !seen_files.insert(file_key) {
            if meta.cue_start_secs.is_some() {
                stats.cue_collapsed += 1;
            }
            continue;
        }
        let path_str = format_playlist_path(&meta.path, playlist_dir);
        entries.push((meta, path_str));
    }
    stats.written = entries.len();

    let entry_dur = |meta: &TrackMeta| -> i64 {
        if meta.duration_secs > 0.0 && meta.duration_secs.is_finite() {
            meta.duration_secs.round() as i64
        } else {
            -1
        }
    };

    let mut out = String::new();
    match fmt {
        PlaylistFormat::M3u8 => {
            out.push_str("#EXTM3U\n");
            for (meta, path_str) in &entries {
                let dur = entry_dur(meta);
                let label = playlist_display_title(meta);
                out.push_str(&format!("#EXTINF:{dur},{label}\n{path_str}\n"));
            }
        }
        PlaylistFormat::M3u => {
            // UTF-8 BOM + CRLF ensures legacy Windows media players decode CJK/Unicode titles properly.
            out.push_str("\u{FEFF}#EXTM3U\r\n");
            for (meta, path_str) in &entries {
                let dur = entry_dur(meta);
                let label = playlist_display_title(meta);
                out.push_str(&format!("#EXTINF:{dur},{label}\r\n{path_str}\r\n"));
            }
        }
        PlaylistFormat::Pls => {
            out.push_str("[playlist]\n");
            for (i, (meta, path_str)) in entries.iter().enumerate() {
                let n = i + 1;
                let dur = entry_dur(meta);
                let label = playlist_display_title(meta);
                out.push_str(&format!(
                    "File{n}={path_str}\nTitle{n}={label}\nLength{n}={dur}\n"
                ));
            }
            out.push_str(&format!("NumberOfEntries={}\nVersion=2\n", entries.len()));
        }
    }

    (out, stats)
}

/// Atomically writes a standard playlist file (`.m3u8`, `.m3u`, or `.pls`, selected by extension).
pub fn write_playlist_file(
    path: &Path,
    tracks: &[&TrackMeta],
) -> Result<PlaylistExportStats, String> {
    let fmt = PlaylistFormat::from_path(path);
    let playlist_dir = path.parent().unwrap_or_else(|| Path::new("."));
    let (content, stats) = serialize_playlist(tracks, playlist_dir, fmt);
    atomic_write(path, content.as_bytes()).map_err(|e| e.to_string())?;
    Ok(stats)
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
    explicit_end: Option<f64>,
}

fn parse_cue_timestamp(ts: &str) -> Option<f64> {
    let parts: Vec<&str> = ts.trim().split(':').collect();
    if parts.len() != 3 {
        return None;
    }
    let mins: u32 = parts[0].parse().ok()?;
    let secs: u32 = parts[1].parse().ok()?;
    let frames: u32 = parts[2].parse().ok()?; // 75 CD frames per second
    if secs >= 60 || frames >= 75 {
        return None;
    }
    Some(mins as f64 * 60.0 + secs as f64 + frames as f64 / 75.0)
}

fn split_cue_keyword(line: &str) -> (&str, &str) {
    match line.find(char::is_whitespace) {
        Some(idx) => (&line[..idx], line[idx..].trim_start()),
        None => (line, ""),
    }
}

fn extract_cue_arg(rest: &str) -> String {
    let r = rest.trim();
    if let Some(after_q) = r.strip_prefix('"') {
        if let Some(end_q) = after_q.find('"') {
            return crate::tags::sanitize_tag_text(&after_q[..end_q]);
        }
    }
    crate::tags::sanitize_tag_text(r.trim_matches('"'))
}

fn extract_cue_file_arg(rest: &str) -> String {
    let r = rest.trim();
    if let Some(after_q) = r.strip_prefix('"') {
        if let Some(end_q) = after_q.find('"') {
            return after_q[..end_q].trim().to_string();
        }
    }
    // Unquoted `FILE Album.flac WAVE` -> strip trailing CUE media-type token
    if let Some((head, tail)) = r.rsplit_once(char::is_whitespace) {
        if matches!(
            tail.to_ascii_uppercase().as_str(),
            "WAVE" | "MP3" | "AIFF" | "BINARY" | "MOTOROLA"
        ) {
            return head.trim().trim_matches('"').to_string();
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
        let (kw, rest) = split_cue_keyword(line);
        let kw_up = kw.to_ascii_uppercase();
        if kw_up == "REM" {
            let (sub_kw, sub_rest) = split_cue_keyword(rest);
            if sub_kw.eq_ignore_ascii_case("DISCNUMBER") {
                if let Ok(d) = sub_rest.trim().trim_matches('"').parse::<u32>() {
                    disc_number = d;
                }
            }
            continue;
        } else if kw_up == "FILE" {
            let fname = extract_cue_file_arg(rest);
            if !fname.is_empty() {
                let p = PathBuf::from(&fname);
                let resolved = if p.is_absolute() {
                    p
                } else {
                    base_dir.join(&p)
                };
                // Fallback: if CUE says `CD1/Album.wav` but folder actually has `CD1/Album.flac`, match stem!
                let resolved = if resolved.exists() {
                    resolved
                } else if let Some(stem) = resolved.file_stem() {
                    let parent = resolved.parent().unwrap_or(base_dir);
                    let mut alt = resolved.clone();
                    for ext in crate::tags::AUDIO_EXTS {
                        let cand = parent.join(format!("{}.{ext}", stem.to_string_lossy()));
                        if cand.exists() {
                            alt = cand;
                            break;
                        }
                    }
                    alt
                } else {
                    resolved
                };
                cur_file = Some(resolved.clone());
                // EAC non-compliant multi-file CUE places `FILE "02.flac" WAVE` between Track 02's
                // `INDEX 00` (pregap on File 1) and `INDEX 01 00:00:00` (main track on File 2).
                let eac_mid_track = in_track
                    && raw_tracks
                        .last()
                        .is_some_and(|t| t.index01.is_none());
                if eac_mid_track {
                    // Carry Track N's INDEX 00 pregap (located at the tail of Track N-1's file)
                    // over as Track N-1's explicit end boundary before switching Track N to File 2.
                    if let Some(pregap) = raw_tracks.last().and_then(|t| t.index00) {
                        if raw_tracks.len() >= 2 {
                            let prev_idx = raw_tracks.len() - 2;
                            if canonical_key(&raw_tracks[prev_idx].file)
                                == canonical_key(&raw_tracks[prev_idx + 1].file)
                            {
                                raw_tracks[prev_idx].explicit_end = Some(pregap);
                            }
                        }
                    }
                    if let Some(tr) = raw_tracks.last_mut() {
                        tr.file = resolved;
                        tr.index00 = None;
                    }
                } else {
                    in_track = false;
                }
            } else {
                in_track = false;
            }
        } else if kw_up == "TRACK" {
            let toks: Vec<&str> = rest.split_whitespace().collect();
            let tr_no = toks.first().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
            let is_audio = toks
                .get(1)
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
                        explicit_end: None,
                    });
                    in_track = true;
                }
            } else {
                in_track = false;
            }
        } else if kw_up == "TITLE" {
            let val = extract_cue_arg(rest);
            if in_track {
                if let Some(tr) = raw_tracks.last_mut() {
                    tr.title = val;
                }
            } else if album_title.is_empty() {
                album_title = val;
            }
        } else if kw_up == "PERFORMER" {
            let val = extract_cue_arg(rest);
            if in_track {
                if let Some(tr) = raw_tracks.last_mut() {
                    tr.performer = val;
                }
            } else if album_performer.is_empty() {
                album_performer = val;
            }
        } else if kw_up == "INDEX" && in_track {
            let toks: Vec<&str> = rest.split_whitespace().collect();
            if toks.len() >= 2 {
                if let Some(secs) = parse_cue_timestamp(toks[1]) {
                    if let Some(tr) = raw_tracks.last_mut() {
                        match toks[0] {
                            "00" => tr.index00 = Some(secs),
                            "01" => tr.index01 = Some(secs),
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    // Cache backing-file audio properties & per-file track counts once in O(T)
    let mut file_counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let track_keys: Vec<String> = raw_tracks
        .iter()
        .map(|t| {
            let k = canonical_key(&t.file);
            *file_counts.entry(k.clone()).or_insert(0) += 1;
            k
        })
        .collect();

    let mut base_cache: std::collections::HashMap<String, TrackMeta> =
        std::collections::HashMap::new();
    let mut result = Vec::new();

    for i in 0..raw_tracks.len() {
        let tr = &raw_tracks[i];
        if !tr.file.exists() {
            continue;
        }
        let file_key = &track_keys[i];
        let base_meta = base_cache
            .entry(file_key.clone())
            .or_insert_with(|| read_track_meta(&tr.file))
            .clone();

        let start_secs = tr.index01.or(tr.index00).unwrap_or(0.0);
        // End boundary is explicit EAC pregap boundary or next track's INDEX 00 / INDEX 01 on the SAME file
        let end_secs = tr.explicit_end.or_else(|| {
            raw_tracks.get(i + 1).and_then(|next| {
                if &track_keys[i + 1] == file_key {
                    next.index00.or(next.index01)
                } else {
                    None
                }
            })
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
        let same_file_count = file_counts.get(file_key).copied().unwrap_or(0);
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

    fn dummy_meta(path: &str, title: &str, artist: &str, dur: f32) -> TrackMeta {
        TrackMeta {
            path: PathBuf::from(path),
            title: title.to_string(),
            artist: artist.to_string(),
            album: String::new(),
            disc_number: 0,
            track_number: 0,
            format: "FLAC".to_string(),
            sample_rate: 48_000,
            bit_depth: 24,
            bitrate_kbps: 0,
            channels: 2,
            duration_secs: dur,
            is_dsd: false,
            rg_gain_db: None,
            rg_peak: None,
            rg_album_gain_db: None,
            rg_album_peak: None,
            mtime_secs: 0,
            file_size: 0,
            cue_start_secs: None,
            cue_end_secs: None,
        }
    }

    #[test]
    fn m3u_percent_decodes_utf8_file_uri_and_normalizes_dot_segments() {
        // `%E5%8C%97%E9%A2%A8` = "北風"
        let sample = "#EXTM3U\nfile:///D:/Music/%E5%8C%97%E9%A2%A8/First%20Breeze.flac\n./sub/../02.wav\n";
        let base = Path::new("D:\\Playlists");
        let parsed = parse_m3u_str(sample, base);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0], PathBuf::from("D:\\Music\\北風\\First Breeze.flac"));
        assert_eq!(parsed[1], PathBuf::from("D:\\Playlists\\02.wav"));
    }

    #[test]
    fn m3u8_export_and_reimport_roundtrip_handles_relative_and_absolute_paths() {
        let t1 = dummy_meta("D:\\Music\\Winter\\01 First Breeze.flac", "First Breeze", "L'inverno", 107.4);
        let t2 = dummy_meta("E:\\Archive\\02 Nocturne.wav", "Nocturne", "Unknown Artist", 240.0);
        let playlist_dir = Path::new("D:\\Music");

        let (text, stats) = serialize_playlist(&[&t1, &t2], playlist_dir, PlaylistFormat::M3u8);
        assert_eq!(stats.written, 2);
        assert_eq!(stats.cue_collapsed, 0);
        assert!(text.starts_with("#EXTM3U\n"));
        assert!(text.contains("#EXTINF:107,L'inverno - First Breeze\nWinter/01 First Breeze.flac\n"));
        assert!(text.contains("#EXTINF:240,Nocturne\nE:\\Archive\\02 Nocturne.wav\n"));

        let parsed = parse_m3u_str(&text, playlist_dir);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0], PathBuf::from("D:\\Music\\Winter\\01 First Breeze.flac"));
        assert_eq!(parsed[1], PathBuf::from("E:\\Archive\\02 Nocturne.wav"));
    }

    #[test]
    fn pls_export_and_parse_preserves_numeric_order_and_skips_urls() {
        let sample = "[playlist]\nFile10=C:\\Music\\ten.flac\nFile2=sub/two.flac\nFile1=https://example.com/live\nFile3=one.wav\nNumberOfEntries=4\nVersion=2\n";
        let base = Path::new("D:\\Audio");
        let parsed = parse_pls_str(sample, base);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0], PathBuf::from("D:\\Audio\\sub\\two.flac"));
        assert_eq!(parsed[1], PathBuf::from("D:\\Audio\\one.wav"));
        assert_eq!(parsed[2], PathBuf::from("C:\\Music\\ten.flac"));

        let t1 = dummy_meta("D:\\Audio\\sub\\two.flac", "Two", "Artist", 95.0);
        let t2 = dummy_meta("C:\\Music\\ten.flac", "Ten", "", 180.0);
        let (pls_out, stats) = serialize_playlist(&[&t1, &t2], base, PlaylistFormat::Pls);
        assert_eq!(stats.written, 2);
        assert!(pls_out.contains("File1=sub/two.flac\nTitle1=Artist - Two\nLength1=95\n"));
        assert!(pls_out.contains("File2=C:\\Music\\ten.flac\nTitle2=Ten\nLength2=180\n"));
        assert!(pls_out.contains("NumberOfEntries=2\nVersion=2\n"));
        let reparsed = parse_pls_str(&pls_out, base);
        assert_eq!(reparsed, vec![t1.path, t2.path]);
    }

    #[test]
    fn export_collapses_duplicate_cue_backing_images() {
        let mut c1 = dummy_meta("D:\\Albums\\Seasons.flac", "Track 1", "Vivaldi", 180.0);
        c1.cue_start_secs = Some(0.0);
        let mut c2 = dummy_meta("D:\\Albums\\Seasons.flac", "Track 2", "Vivaldi", 200.0);
        c2.cue_start_secs = Some(180.0);
        let (text, stats) = serialize_playlist(&[&c1, &c2], Path::new("D:\\Albums"), PlaylistFormat::M3u8);
        assert_eq!(stats.written, 1);
        assert_eq!(stats.cue_collapsed, 1);
        assert_eq!(parse_m3u_str(&text, Path::new("D:\\Albums")).len(), 1);
    }

    #[test]
    fn decode_text_bytes_preserves_windows_1252_latin_diacritics() {
        // "Für Elise — Étude" in Windows-1252 (ü=0xFC, —=0x97, É=0xC9)
        let cp1252: &[u8] = &[
            b'F', 0xFC, b'r', b' ', b'E', b'l', b'i', b's', b'e', b' ', 0x97, b' ', 0xC9, b't',
            b'u', b'd', b'e',
        ];
        assert_eq!(decode_text_bytes(cp1252), "Für Elise — Étude");
    }

    #[test]
    fn normalize_path_lexical_handles_parent_traversal_and_drive_roots() {
        assert_eq!(
            normalize_path_lexical(Path::new("..\\..\\Music\\a.flac")),
            PathBuf::from("..\\..\\Music\\a.flac")
        );
        assert_eq!(
            normalize_path_lexical(Path::new("D:\\..\\..\\Music\\a.flac")),
            PathBuf::from("D:\\Music\\a.flac")
        );
        assert_eq!(
            parse_m3u_str("file://server/share/Album/01.flac\n", Path::new("C:\\")),
            vec![PathBuf::from("\\\\server\\share\\Album\\01.flac")]
        );
    }

    #[test]
    fn parse_cue_handles_tab_keywords_unquoted_file_and_eac_mid_track_file() {
        let dir = std::env::temp_dir().join(format!("linverno_cue_eac_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let f1 = dir.join("01.flac");
        let f2 = dir.join("02.flac");
        fs::write(&f1, b"fLaC").unwrap();
        fs::write(&f2, b"fLaC").unwrap();

        let cue = "PERFORMER\t\"Vivaldi\"\nTITLE\t\"Winter\"\nFILE 01.flac WAVE\n  TRACK 01 AUDIO\n    TITLE \"First\"\n    INDEX 01 00:00:00\n  TRACK 02 AUDIO\n    TITLE \"Second\"\n    INDEX 00 02:58:00\nFILE \"02.flac\" WAVE\n    INDEX 01 00:00:00\n";
        let tracks = parse_cue_str(cue, &dir);
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].path, f1);
        assert_eq!(tracks[0].cue_start_secs, Some(0.0));
        assert_eq!(tracks[0].cue_end_secs, Some(178.0));
        assert_eq!(tracks[1].path, f2);
        assert_eq!(tracks[1].cue_start_secs, None);
        assert_eq!(tracks[1].cue_end_secs, None);
    }
}

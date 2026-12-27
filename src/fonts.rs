use std::borrow::Cow;
use std::io::Read;

use flate2::read::DeflateDecoder;
use gpui_kit::{App, Font, FontFallbacks, FontWeight, Window};

/// App brand wordmark ("L'inverno"): Cormorant Garamond Bold Italic.
pub const FONT_BRAND: &str = "Cormorant Garamond";
/// Track title display (Analyzer & Now Playing): Pa1 Serif SC (Noto Serif SC ExtraBold, CJK + Kana + Hangul).
pub const FONT_TITLE: &str = "Pa1 Serif SC";
/// Primary UI & Track Library typography: Noto Sans SC (Regular + Bold — matching C# UiFonts.cs, saving ~6.1 MB).
pub const FONT_UI: &str = "Noto Sans SC";
/// Crisp tabular monospace telemetry (dB volume, timecodes, NORM gain badge, SPEC column): Roboto Mono.
pub const FONT_MONO: &str = "Roboto Mono";

/// Sans-serif CJK fallback chain for `FONT_MONO` (`Roboto Mono` is an ASCII/Latin subset) so any
/// mixed telemetry/canvas string containing Chinese characters renders in bundled `Noto Sans SC`
/// instead of falling back to Windows system `SimSun` / `Microsoft YaHei`.
pub fn mono_font_fallbacks() -> FontFallbacks {
    static FALLBACKS: std::sync::OnceLock<FontFallbacks> = std::sync::OnceLock::new();
    FALLBACKS
        .get_or_init(|| FontFallbacks::from_fonts(vec![FONT_UI.to_string()]))
        .clone()
}

/// Builds a `FONT_MONO` (`Roboto Mono`) canvas `Font` pre-configured with `mono_font_fallbacks()`
/// (`Noto Sans SC`) so ASCII digits/units remain tabular monospace while CJK glyphs stay crisp.
pub fn mono_canvas_font(window: &Window, weight: FontWeight) -> Font {
    let mut font = window.text_style().font();
    font.family = FONT_MONO.into();
    font.weight = weight;
    font.fallbacks = Some(mono_font_fallbacks());
    font
}

/// Serif fallback chain for `FONT_TITLE` (`Pa1 Serif SC`) so characters outside the CJK/ASCII
/// subset (e.g. Greek `Λ Ω Δ Σ`, Cyrillic, Extended Latin, math symbols `∧`) stay in matching
/// high-contrast bold serif instead of falling back to Windows sans-serif `Segoe UI`.
pub fn title_font_fallbacks() -> FontFallbacks {
    static FALLBACKS: std::sync::OnceLock<FontFallbacks> = std::sync::OnceLock::new();
    FALLBACKS
        .get_or_init(|| {
            FontFallbacks::from_fonts(vec![
                "Georgia".to_string(),
                "Times New Roman".to_string(),
                "Cambria".to_string(),
                "Palatino Linotype".to_string(),
            ])
        })
        .clone()
}

static BRAND_BOLD_ITALIC_Z: &[u8] =
    include_bytes!("../assets/fonts/CormorantGaramond-BoldItalic.ttf.deflate");
static MONO_REGULAR_Z: &[u8] = include_bytes!("../assets/fonts/RobotoMono-Regular.ttf.deflate");
static MONO_BOLD_Z: &[u8] = include_bytes!("../assets/fonts/RobotoMono-Bold.ttf.deflate");
static TITLE_SERIF_Z: &[u8] = include_bytes!("../assets/fonts/Pa1SerifSC.ttf.deflate");
static UI_REGULAR_Z: &[u8] = include_bytes!("../assets/fonts/NotoSansSC-Regular.ttf.deflate");
static UI_BOLD_Z: &[u8] = include_bytes!("../assets/fonts/NotoSansSC-Bold.ttf.deflate");

fn inflate(compressed: &[u8], est_cap: usize) -> Option<Vec<u8>> {
    let mut dec = DeflateDecoder::new(compressed);
    let mut out = Vec::with_capacity(est_cap);
    dec.read_to_end(&mut out).ok()?;
    Some(out)
}

/// Decompresses all bundled fonts in parallel and registers them into GPUI's DirectWrite
/// in-memory font collection. Runs once at startup (~28 ms across cores; zero disk temp files).
pub fn register_bundled_fonts(cx: &App) {
    let specs: [(&[u8], usize); 6] = [
        (BRAND_BOLD_ITALIC_Z, 460_000),
        (MONO_REGULAR_Z, 20_000),
        (MONO_BOLD_Z, 20_000),
        (TITLE_SERIF_Z, 23_500_000),
        (UI_REGULAR_Z, 10_300_000),
        (UI_BOLD_Z, 10_300_000),
    ];

    let fonts: Vec<Cow<'static, [u8]>> = std::thread::scope(|s| {
        let handles: Vec<_> = specs
            .iter()
            .map(|&(bytes, cap)| s.spawn(move || inflate(bytes, cap)))
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().ok().flatten().map(Cow::Owned))
            .collect()
    });

    if !fonts.is_empty() {
        let _ = cx.text_system().add_fonts(fonts);
    }
}

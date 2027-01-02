use std::borrow::Cow;
use std::io::Read;

use flate2::read::DeflateDecoder;
use gpui_kit::{
    App, Font, FontFallbacks, FontWeight, Hsla, ShapedLine, SharedString, TextRun, Window, px,
};

/// App brand wordmark ("L'inverno"): Cormorant Garamond Bold Italic.
pub const FONT_BRAND: &str = "Cormorant Garamond";
/// Track title display (Analyzer & Now Playing): Pa1 Serif SC (Noto Serif SC ExtraBold, CJK + Kana + Hangul).
pub const FONT_TITLE: &str = "Pa1 Serif SC";
/// Primary UI & Track Library typography: Noto Sans SC (Regular + Bold — matching C# UiFonts.cs, saving ~6.1 MB).
pub const FONT_UI: &str = "Noto Sans SC";
/// Crisp tabular monospace telemetry (dB volume, timecodes, NORM gain badge, SPEC column): Roboto Mono.
pub const FONT_MONO: &str = "Roboto Mono";

/// Returns `true` if `c` is directly covered by our bundled `Roboto Mono` subset
/// (ASCII + `NBSP ° × – — − ∞`).
#[inline]
pub fn is_in_bundled_mono(c: char) -> bool {
    c.is_ascii() || matches!(c, '\u{00A0}' | '°' | '×' | '–' | '—' | '−' | '∞')
}

/// Returns `true` if every character in `s` is covered by the bundled `Roboto Mono` subset.
#[inline]
pub fn all_in_bundled_mono(s: &str) -> bool {
    !s.is_empty() && s.chars().all(is_in_bundled_mono)
}

#[inline]
fn has_cjk(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c as u32, 0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF))
}

/// Builds a `FONT_MONO` (`Roboto Mono`) canvas `Font` with `fallbacks: None`.
///
/// NOTE: Do NOT attach a DirectWrite `FontFallbacks` entry pointing to `"Noto Sans SC"`:
/// `gpui-pre-windows`'s `generate_font_fallbacks` only resolves fallback faces from the Windows
/// *system* font collection, whereas `DrawGlyphRun` maps the family name `"Noto Sans SC"` back
/// to our *bundled* in-memory `Noto Sans SC` `FontId`, causing glyph-ID table collisions if a
/// different version of `Noto Sans SC` is installed on the host OS. Use `shape_canvas_line`
/// instead so CJK / non-mono runs explicitly target our bundled `FONT_UI` face directly.
pub fn mono_canvas_font(window: &Window, weight: FontWeight) -> Font {
    let mut font = window.text_style().font();
    font.family = FONT_MONO.into();
    font.weight = weight;
    font.fallbacks = None;
    font
}

fn build_canvas_text_runs(text: &str, mono_font: &Font, color: Hsla) -> Vec<TextRun> {
    let make_ui_font = || {
        let mut f = mono_font.clone();
        f.family = FONT_UI.into();
        f.fallbacks = None;
        f
    };
    let make_run = |len: usize, font: Font| TextRun {
        len,
        font,
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };

    if text.is_empty() {
        return Vec::new();
    }
    if has_cjk(text) {
        return vec![make_run(text.len(), make_ui_font())];
    }
    if text.chars().all(is_in_bundled_mono) {
        return vec![make_run(text.len(), mono_font.clone())];
    }

    // Split non-CJK telemetry lines containing symbols absent from Roboto Mono (e.g. `·`, `→`, `Φ`, `…`)
    // into contiguous `FONT_MONO` / `FONT_UI` runs so every glyph comes directly from bundled fonts.
    let ui_font = make_ui_font();
    let mut runs = Vec::with_capacity(4);
    let mut run_start = 0_usize;
    let mut cur_is_mono: Option<bool> = None;

    for (idx, ch) in text.char_indices() {
        let is_mono = is_in_bundled_mono(ch);
        if let Some(prev) = cur_is_mono {
            if prev != is_mono {
                runs.push(make_run(
                    idx - run_start,
                    if prev { mono_font.clone() } else { ui_font.clone() },
                ));
                run_start = idx;
                cur_is_mono = Some(is_mono);
            }
        } else {
            cur_is_mono = Some(is_mono);
        }
    }
    if let Some(prev) = cur_is_mono {
        let tail = text.len() - run_start;
        if tail > 0 {
            runs.push(make_run(
                tail,
                if prev { mono_font.clone() } else { ui_font },
            ));
        }
    }
    runs
}

/// Shapes a canvas label cleanly using bundled `FONT_MONO` (`Roboto Mono`) for pure numeric/ASCII
/// telemetry and bundled `FONT_UI` (`Noto Sans SC`) for CJK labels and non-mono symbols (`·`, `→`,
/// `Φ`, `…`) with zero DirectWrite fallback collision. Uses a zero-heap stack `[TextRun; 1]` fast
/// path for the common single-run case (~95% of 60–240 FPS canvas labels).
pub fn shape_canvas_line(
    window: &Window,
    text: impl Into<SharedString>,
    size_px: f32,
    mono_font: &Font,
    color: Hsla,
) -> ShapedLine {
    let s: SharedString = text.into();
    let raw = s.as_ref();
    if raw.is_empty() {
        return window.text_system().shape_line(s, px(size_px), &[], None);
    }
    if has_cjk(raw) {
        let mut f = mono_font.clone();
        f.family = FONT_UI.into();
        f.fallbacks = None;
        let run = [TextRun {
            len: raw.len(),
            font: f,
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        }];
        return window
            .text_system()
            .shape_line(s, px(size_px), &run, None);
    }
    if raw.chars().all(is_in_bundled_mono) {
        let run = [TextRun {
            len: raw.len(),
            font: mono_font.clone(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        }];
        return window
            .text_system()
            .shape_line(s, px(size_px), &run, None);
    }
    let runs = build_canvas_text_runs(raw, mono_font, color);
    window
        .text_system()
        .shape_line(s, px(size_px), &runs, None)
}

/// Safe system sans-serif fallback chain for bundled `FONT_UI` (`Noto Sans SC`), covering
/// Korean Hangul (`Malgun Gothic`), Japanese extensions (`Yu Gothic UI`), Extended Latin/Greek/
/// Cyrillic (`Segoe UI`), Traditional Chinese (`Microsoft JhengHei UI`), and musical/technical
/// symbols (`Segoe UI Symbol`) without ever referencing a bundled font family name (preventing
/// DirectWrite system-vs-bundled glyph-ID collisions).
pub fn ui_font_fallbacks() -> FontFallbacks {
    static FALLBACKS: std::sync::OnceLock<FontFallbacks> = std::sync::OnceLock::new();
    FALLBACKS
        .get_or_init(|| {
            FontFallbacks::from_fonts(vec![
                "Malgun Gothic".to_string(),
                "Yu Gothic UI".to_string(),
                "Segoe UI".to_string(),
                "Microsoft JhengHei UI".to_string(),
                "Segoe UI Symbol".to_string(),
            ])
        })
        .clone()
}

/// Primary UI `Font` (`Noto Sans SC` + safe system script/symbol fallbacks).
pub fn ui_font() -> Font {
    Font {
        family: FONT_UI.into(),
        fallbacks: Some(ui_font_fallbacks()),
        ..Default::default()
    }
}

/// Serif fallback chain for `FONT_TITLE` (`Pa1 Serif SC`) so characters outside the CJK/ASCII
/// subset (e.g. Greek `Λ Ω Δ Σ`, Cyrillic, Extended Latin, Hangul variants, musical/math symbols
/// `♯ ♭ ∧`) stay in matching high-contrast serif / clean script fallback instead of tofu.
pub fn title_font_fallbacks() -> FontFallbacks {
    static FALLBACKS: std::sync::OnceLock<FontFallbacks> = std::sync::OnceLock::new();
    FALLBACKS
        .get_or_init(|| {
            FontFallbacks::from_fonts(vec![
                "Georgia".to_string(),
                "Times New Roman".to_string(),
                "Cambria".to_string(),
                "Palatino Linotype".to_string(),
                "Batang".to_string(),
                "Malgun Gothic".to_string(),
                "Segoe UI Symbol".to_string(),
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

/// Decompresses all bundled fonts and registers them into GPUI's DirectWrite in-memory font
/// collection. Large CJK fonts inflate in parallel across worker threads while tiny Latin/mono
/// subsets inflate inline on the main thread (~25 ms startup; zero disk temp files).
pub fn register_bundled_fonts(cx: &App) {
    let large_specs: [(&[u8], usize); 3] = [
        (TITLE_SERIF_Z, 23_500_000),
        (UI_REGULAR_Z, 10_300_000),
        (UI_BOLD_Z, 10_300_000),
    ];
    let small_specs: [(&[u8], usize); 3] = [
        (BRAND_BOLD_ITALIC_Z, 460_000),
        (MONO_REGULAR_Z, 20_000),
        (MONO_BOLD_Z, 20_000),
    ];

    let fonts: Vec<Cow<'static, [u8]>> = std::thread::scope(|s| {
        let handles: Vec<_> = large_specs
            .iter()
            .map(|&(bytes, cap)| s.spawn(move || inflate(bytes, cap)))
            .collect();
        let mut out: Vec<Cow<'static, [u8]>> = small_specs
            .iter()
            .filter_map(|&(bytes, cap)| inflate(bytes, cap).map(Cow::Owned))
            .collect();
        for h in handles {
            if let Ok(Some(buf)) = h.join() {
                out.push(Cow::Owned(buf));
            }
        }
        out
    });

    if !fonts.is_empty() {
        let _ = cx.text_system().add_fonts(fonts);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FONT_BRAND, FONT_MONO, FONT_TITLE, FONT_UI, build_canvas_text_runs, title_font_fallbacks,
        ui_font, ui_font_fallbacks,
    };
    use gpui_kit::{Font, Hsla};

    #[test]
    fn system_font_fallbacks_cover_hangul_and_never_collide_with_bundled_families() {
        let bundled = [FONT_BRAND, FONT_TITLE, FONT_UI, FONT_MONO];
        let ui_fb = ui_font_fallbacks();
        let ui_list = ui_fb.fallback_list();
        assert!(ui_list.iter().any(|f| f == "Malgun Gothic"));
        assert!(ui_list.iter().any(|f| f == "Segoe UI"));
        for fam in ui_list {
            assert!(
                !bundled.contains(&fam.as_str()),
                "UI fallback must never reference bundled family `{fam}`"
            );
        }
        let title_fb = title_font_fallbacks();
        for fam in title_fb.fallback_list() {
            assert!(
                !bundled.contains(&fam.as_str()),
                "Title fallback must never reference bundled family `{fam}`"
            );
        }
        let f = ui_font();
        assert_eq!(f.family.as_ref(), FONT_UI);
        assert!(f.fallbacks.is_some());
    }

    fn test_mono_font() -> Font {
        Font {
            family: FONT_MONO.into(),
            ..Default::default()
        }
    }

    #[test]
    fn canvas_text_runs_route_cjk_and_missing_symbols_to_bundled_ui_font_without_fallbacks() {
        let mono = test_mono_font();
        let col = Hsla::white();

        // Pure numeric / bundled-mono symbols stay single FONT_MONO run
        for s in ["-56.6 LUFS", "-00dB", "L 14°", "—", "20–250 Hz"] {
            let runs = build_canvas_text_runs(s, &mono, col);
            assert_eq!(runs.len(), 1, "{s}");
            assert_eq!(runs[0].len, s.len());
            assert_eq!(runs[0].font.family.as_ref(), FONT_MONO);
            assert!(runs[0].font.fallbacks.is_none());
        }

        // Chinese strings stay single bundled FONT_UI run (zero DirectWrite system fallback!)
        for s in ["短期响度 (3s)", "当前 →", "过去 (-12s)", "0.1 LU 偏紧", "目标 -18 LUFS"] {
            let runs = build_canvas_text_runs(s, &mono, col);
            assert_eq!(runs.len(), 1, "{s}");
            assert_eq!(runs[0].len, s.len());
            assert_eq!(runs[0].font.family.as_ref(), FONT_UI);
            assert!(runs[0].font.fallbacks.is_none());
        }

        // Mixed ASCII + non-mono symbols split cleanly while summing to exact UTF-8 byte length
        for s in ["NOW →", "Φ +0.85", "1.00 kHz  ·  -12.3 dB"] {
            let runs = build_canvas_text_runs(s, &mono, col);
            assert!(runs.len() >= 2, "{s}");
            assert_eq!(runs.iter().map(|r| r.len).sum::<usize>(), s.len());
            for r in &runs {
                assert!(r.font.fallbacks.is_none());
            }
        }
    }
}

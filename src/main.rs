#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod audio;
mod fonts;
mod i18n;
mod library;
mod loudness_view;
mod shuffle;
mod spectrogram;
mod spectrum;
mod stereo;
mod storage;
mod tags;
mod theme;
mod transition;
mod ui;
mod waveform;
mod win_integration;

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::component::TitleBar;
use gpui_kit::*;

pub(crate) use app::{CoverLightbox, LinvernoApp, Page, PlayOrder};

use crate::fonts::register_bundled_fonts;
use crate::storage::{AppSettings, load_settings};
use crate::theme::apply_gpui_theme;
use crate::win_integration::try_acquire_single_instance;

fn resolve_cli_path(raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    std::path::absolute(&p).unwrap_or(p)
}

fn saved_rect_visible_on_displays(x: f32, y: f32, w: f32, h: f32, cx: &App) -> bool {
    if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() || w < 400.0 || h < 300.0
    {
        return false;
    }
    let probes = [
        (x + 40.0, y + 20.0),
        (x + w - 40.0, y + 20.0),
        (x + w * 0.5, y + h * 0.5),
    ];
    let displays = cx.displays();
    if displays.is_empty() {
        return true;
    }
    displays.iter().any(|d| {
        let b = d.bounds();
        let bx: f32 = b.origin.x.into();
        let by: f32 = b.origin.y.into();
        let bw: f32 = b.size.width.into();
        let bh: f32 = b.size.height.into();
        probes
            .iter()
            .any(|&(px_x, px_y)| px_x >= bx && px_x <= bx + bw && px_y >= by && px_y <= by + bh)
    })
}

fn main() {
    let mut cli_add: Vec<PathBuf> = Vec::new();
    let mut cli_play = false;
    let mut cli_light = false;
    let mut cli_norm = false;
    let mut cli_fps: Option<u32> = None;
    let mut cli_vol: Option<f32> = None;
    let mut cli_lang: Option<String> = None;
    let mut no_save = false;
    let mut allow_multi = false;
    let mut auto_exit_secs: Option<u64> = None;

    for arg in std::env::args().skip(1) {
        if arg == "--play" {
            cli_play = true;
        } else if arg == "--light" {
            cli_light = true;
        } else if arg == "--norm" {
            cli_norm = true;
        } else if arg == "--no-save" {
            no_save = true;
        } else if arg == "--multi" {
            allow_multi = true;
        } else if let Some(p) = arg.strip_prefix("--add=") {
            cli_add.push(resolve_cli_path(p));
        } else if let Some(v) = arg.strip_prefix("--fps=") {
            if v.eq_ignore_ascii_case("max") {
                cli_fps = Some(0);
            } else if let Ok(n) = v.parse::<u32>() {
                cli_fps = Some(n);
            }
        } else if let Some(v) = arg.strip_prefix("--vol=") {
            if let Ok(n) = v.parse::<f32>() {
                if n.is_finite() {
                    cli_vol = Some(n);
                }
            }
        } else if let Some(v) = arg.strip_prefix("--lang=") {
            cli_lang = Some(v.to_string());
        } else if let Some(v) = arg.strip_prefix("--exit-after=") {
            if let Ok(s) = v.parse::<u64>() {
                auto_exit_secs = Some(s);
            }
        } else if !arg.starts_with('-') {
            let p = resolve_cli_path(&arg);
            if p.exists() {
                cli_add.push(p);
                cli_play = true;
            }
        }
    }

    // Single Instance guard + Named Pipe file forwarding (skipped for automated test flags)
    let bypass_single_instance = no_save || allow_multi || auto_exit_secs.is_some();
    let ipc_guard = if bypass_single_instance {
        None
    } else {
        match try_acquire_single_instance(&cli_add) {
            Ok(Some(guard)) => Some(guard),
            Ok(None) => return, // Successfully forwarded paths & activated existing primary window
            Err(()) => None,
        }
    };

    let mut init_settings = if no_save {
        AppSettings::default()
    } else {
        load_settings()
    };
    if cli_light {
        init_settings.dark = false;
    }
    if cli_norm {
        init_settings.norm_on = true;
    }
    if let Some(f) = cli_fps {
        init_settings.fps_cap = f;
    }
    if let Some(v) = cli_vol {
        if v.is_finite() {
            init_settings.volume_pct = v.clamp(0.0, 100.0);
        }
    }
    if let Some(l) = cli_lang {
        init_settings.language = l;
    }
    let init_dark = init_settings.dark;
    let saved_rect = if !no_save {
        match (
            init_settings.win_x,
            init_settings.win_y,
            init_settings.win_w,
            init_settings.win_h,
        ) {
            (Some(x), Some(y), Some(w), Some(h)) => Some((x, y, w, h, init_settings.win_maximized)),
            _ => None,
        }
    } else {
        None
    };

    let mut ipc_slot = Some(ipc_guard);
    let mut settings_slot = Some(init_settings);

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            register_bundled_fonts(cx);
            gpui_kit::init(cx);
            apply_gpui_theme(init_dark, None, cx);

            let saved_bounds = saved_rect.and_then(|(x, y, w, h, maximized)| {
                if saved_rect_visible_on_displays(x, y, w, h, cx) {
                    let rect = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
                    Some(if maximized {
                        WindowBounds::Maximized(rect)
                    } else {
                        WindowBounds::Windowed(rect)
                    })
                } else {
                    None
                }
            });

            let mut options = TitleBar::window_options();
            options.window_bounds = Some(saved_bounds.unwrap_or_else(|| {
                WindowBounds::Windowed(Bounds::centered(None, size(px(1100.0), px(740.0)), cx))
            }));
            options.window_min_size = Some(size(px(900.0), px(620.0)));

            let guard = ipc_slot.take().flatten();
            let initial_settings = settings_slot.take().unwrap_or_default();
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| {
                    LinvernoApp::new(
                        initial_settings, cli_add, cli_play, no_save, guard, window, cx,
                    )
                })
            })
            .detach_and_log_err(cx);

            if let Some(secs) = auto_exit_secs {
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(Duration::from_secs(secs))
                        .await;
                    let _ = cx.update(|cx| cx.quit());
                })
                .detach();
            }
        });
}

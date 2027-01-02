<div align="center">

<img src="docs/images/logo.png" alt="L'inverno Logo" width="96" />

# L'inverno

**Native Windows Hi-Res Audio Player & Real-Time Acoustic Analyzer**

Built with Rust 2024, GPUI (Direct3D 11), WASAPI, and Symphonia — distributed as a single portable executable with zero external runtime dependencies.

[English](README.md) · [简体中文](README_CN.md) · [Latest Release](https://github.com/DZYWJ021124/linverno/releases/latest)

</div>

---

![L'inverno SPLIT View — 155-Bar Spectrum & 3-Band Polar Stereo Field](docs/images/analyzer-split-dark.png)

## Official Promo Video

https://github.com/user-attachments/assets/dcdf6c98-4555-486e-a1ca-52563d72e86d

> Full **1080p 60fps** master version available in [Releases (`Linverno_Official_Promo_1080p60.mp4`)](https://github.com/DZYWJ021124/linverno/releases/download/Op.1-No.1/Linverno_Official_Promo_1080p60.mp4) — captured live from `Linverno.exe` and driven in real time by Chopin's *Étude Op. 25, No. 11 "Winter Wind"*.

## Overview

**L'inverno** (*Op. 8 No. 4*) is a native Windows desktop audio player designed for transparent lossless playback and real-time acoustic metering. Audio DSP (FFT, polar stereo analysis, and EBU R128 loudness) runs in Rust on the CPU, while the UI and meters are drawn with Direct3D 11 at your display's refresh rate (`60–240+ FPS`). Playback uses WASAPI directly with zero Electron, WebView, or external codec dependencies.

## Interface Showcase

| SPEC — Vertical Log FFT & Glacial Spectrogram | LUFS — Broadcast EBU R128 Loudness Monitor |
| :---: | :---: |
| ![SPEC Waterfall View](docs/images/analyzer-spec-dark.png) | ![LUFS Broadcast Meter](docs/images/analyzer-lufs-dark.png) |

| Glacier Mist (Light Theme) — Instant Library & Persistent Mini-Transport |
| :---: |
| ![Glacier Mist Light Theme Library](docs/images/library-light.png) |

## Key Features

### Hi-Res & Bit-Perfect Audio Engine
- **WASAPI Shared & Exclusive (Event-Driven)**: Automatic `1:1` native sample-rate bypass in Exclusive mode, with a live **Signal Path Diagnostics** popover inspecting source format, driver mode, buffer period, resampler state, loudness gain, and clipping events.
- **DSD Playback (`.dsf` / `.dff`) & Gapless**: Supports **Native DSD** (`DSD_U32_LE` / `DSD_U16_LE`), **DoP v1.1** (`24-bit` and `24-in-32`), and real-time two-stage `CIC4` + droop-compensating FIR DSD-to-PCM (`88.2 kHz`) software decoding — with seamless gapless preloading for both DSD→PCM and same-spec Bit-Perfect DoP / Native DSD albums.
- **Format Support**: `FLAC`, `WAV`, `ALAC`, `MP3` / `MP2` / `MP1`, `AAC` / `M4A`, `OGG` / `Vorbis`, `Opus`, `MKA` / `WebM`, `CAF`, `AIFF`, `ADPCM`, `PCM`, `DSF`, `DFF` (pure-Rust decoding via Symphonia with `opt-simd`, `symphonia-opus`, and native `.dsf`/`.dff` parsing).
- **Loudness Normalization**: EBU R128 / ReplayGain track gain normalization (`-18 LUFS` target) with `4×` oversampled true-peak (`dBTP`) protection and a `-1.0 dBTP` boost ceiling.

### Real-Time Acoustic Analyzers
- **SPLIT View**:
  - **155-Bar Logarithmic Spectrum** with gravity peak-hold physics and configurable noise floor (`-60` / `-72` / `-96 dB`).
  - **620-Point Hi-Res FFT Curve**: Smooth animated switch (`BARS` ↔ `FFT`) for resolving individual fundamentals and harmonic peaks.
  - **65-Sector 3-Band Polar Stereo Field**: Real-time `LOW` / `MID` / `HIGH` directional radar with phase correlation (`Φ`), stereo width, and L/R balance readouts.
- **SPEC View**: Vertical logarithmic FFT seam-fused directly into a 680-row scrolling 2D glacial spectrogram waterfall.
- **LUFS View**: VSync-matched 36-second rolling EBU R128 trace with live **Short-Term (3s)**, **Momentary (400ms)**, **Integrated**, **LRA**, **Dynamics (PSR)**, and **True Peak (`dBTP`)** meters.

### Library, Playlists & Desktop Integration
- **Built-in Multi-Playlist Quick Switcher**: Maintain multiple local playlists as top-bar tabs with one-click switching, inline rename, duplicate, export, and uninterrupted playback while browsing other playlists.
- **Fast Local Library**: Instant search (`Ctrl+F`), multi-column sorting, embedded cover art lightbox, full tag inspection via `lofty`, and safe system font fallbacks for Korean Hangul and international track scripts.
- **Standard Playlists & CUE Sheets**: Import `.m3u`, `.m3u8`, `.pls`, and `.cue` (with virtual track splitting and automatic folder deduplication); open playlists as new tabs, append to the active list, or export back to standard playlist formats.
- **Dual Themes & Live Bilingual UI**: Switch smoothly between **Midnight Deep Blue** (Dark) and **Glacier Mist** (Light), and toggle **English / 简体中文** at runtime.
- **Native Windows Polish**: Sculpted 3D icon-only transport deck, interactive waveform scrubbing, frosted drag-and-drop hover overlay, L/R peak LED meters, Windows SMTC media key integration, Taskbar progress & hover playback buttons (`ITaskbarList3`), optional Close to System Tray, and single-instance Named Pipe file forwarding.

## Download & Requirements

- **OS**: Windows 11 (64-bit) with a Direct3D 11 capable GPU.
- **Portable Binary**: Download `Linverno.exe` from the [Releases](https://github.com/DZYWJ021124/linverno/releases) page and run it directly — static CRT linked, fonts embedded in memory, no installer or external runtime required.

## Command-Line Options

```powershell
Linverno.exe [file_or_playlist] [--add=<path>] [--play] [--light] [--norm] `
             [--fps=<60|120|max>] [--vol=<0-100>] [--lang=<en|zh>] [--no-save] [--multi]
```

## Building from Source

Requires the **Rust 2024** toolchain (`x86_64-pc-windows-msvc`, Rust `1.85+`) and Windows SDK / MSVC Build Tools.

```powershell
git clone https://github.com/DZYWJ021124/linverno.git
cd linverno
cargo build --release
```

The standalone executable is emitted to `target\release\Linverno.exe` (statically linking the Windows CRT via `.cargo/config.toml`).

## Credits & Third-Party Licenses

- **Core Crates**: `gpui-kit` / `gpui-pre` (`Apache-2.0`), `symphonia` & `symphonia-opus` (`MPL-2.0`), `wasapi` (`MIT`), `rustfft` & `lofty` (`MIT OR Apache-2.0`), `rfd` (`MIT`), `windows-rs` (`MIT OR Apache-2.0`).
- **Bundled Fonts** (compressed in `assets/fonts/` and inflated in memory on startup):
  - **Cormorant Garamond** — SIL Open Font License 1.1
  - **Noto Sans SC** — SIL Open Font License 1.1
  - **Noto Serif SC (`Pa1 Serif SC`)** — SIL Open Font License 1.1
  - **Roboto Mono** — Apache License 2.0

## License

Licensed under the **[MIT + No Capture License (MITNC-1.1)](LICENSE)** (`SPDX-License-Identifier: LicenseRef-MITNC-1.1`, upstream: [the-shop/mitnc](https://github.com/the-shop/mitnc)).

Free to use, modify, distribute, and sell under MIT-style terms for all non-excluded individuals and organizations; excludes AI labs and controlled groups engaging in asymmetric research restriction or VIP gating as defined in Section 2 of [LICENSE](LICENSE).

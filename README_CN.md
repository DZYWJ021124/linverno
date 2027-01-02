<div align="center">

<img src="docs/images/logo.png" alt="L'inverno Logo" width="96" />

# L'inverno

**原生 Windows 高解析音频播放器与实时声学分析仪**

基于 Rust 2024、GPUI（Direct3D 11）、WASAPI 与 Symphonia 构建 —— 单文件绿色便携，零外部运行库依赖。

[English](README.md) · [简体中文](README_CN.md) · [下载最新版 Release](https://github.com/DZYWJ021124/linverno/releases/latest)

</div>

---

![L'inverno SPLIT 视图 — 155 柱对数频谱与三频段极坐标声场](docs/images/analyzer-split-dark.png)

## 宣传演示视频

https://github.com/user-attachments/assets/dcdf6c98-4555-486e-a1ca-52563d72e86d

> 完整 **1080p 60fps** 高码率母版可在 [Releases（`Linverno_Official_Promo_1080p60.mp4`）](https://github.com/DZYWJ021124/linverno/releases/download/Op.1-No.1/Linverno_Official_Promo_1080p60.mp4) 下载观看，全片由肖邦《冬风练习曲》实时驱动实机录制。

## 简介

**L'inverno**（*Op. 8 No. 4*）是一款面向 Windows 的原生高解析桌面音频播放器与实时声学分析工具。音频解码与声学分析（FFT、极坐标声场与 EBU R128 响度）在 CPU 上由 Rust 实时计算，界面与仪表通过 Direct3D 11 按显示器原生刷新率（`60–240+ FPS`）绘制；音频引擎原生接入 WASAPI，不依赖 Electron、WebView 或外部解码包。

## 界面一览

| SPEC — 垂直对数频谱与冰川瀑布声谱图 | LUFS — EBU R128 广播级响度仪 |
| :---: | :---: |
| ![SPEC 瀑布图视图](docs/images/analyzer-spec-dark.png) | ![LUFS 响度计量视图](docs/images/analyzer-lufs-dark.png) |

| 冰川雾蓝（日间模式）— 极速曲库与常驻迷你播控 |
| :---: |
| ![冰川雾蓝日间曲库](docs/images/library-light.png) |

## 核心特性

### 高解析与独占直通音频引擎
- **WASAPI 共享 / 独占（事件驱动）**：独占模式下自动 `1:1` 原生采样率零重采样直通；内置**信号链诊断（Signal Path Diagnostics）**浮窗，实时透明呈现源格式、驱动模式、缓冲周期、重采样状态、响度增益与零削波监测。
- **DSD 播放（`.dsf` / `.dff`）与无缝衔接**：支持 **Native DSD**（`DSD_U32_LE` / `DSD_U16_LE`）、**DoP v1.1**（`24-bit` / `24-in-32`）以及两级 `CIC4` + 衰减补偿 FIR 实时 DSD → PCM（`88.2 kHz`）软解，并支持 DSD→PCM 与同规格 Bit-Perfect DoP / Native DSD 整轨无缝预加载衔接。
- **格式支持**：支持 `FLAC`、`WAV`、`ALAC`、`MP3` / `MP2` / `MP1`、`AAC` / `M4A`、`OGG` / `Vorbis`、`Opus`、`MKA` / `WebM`、`CAF`、`AIFF`、`ADPCM`、`PCM`（纯 Rust `Symphonia opt-simd` + `symphonia-opus`）以及 `DSF` / `DFF`。
- **响度归一化**：支持 EBU R128 / ReplayGain 曲目响度归一化（`-18 LUFS` 目标），内置 4× 超采样真峰值（`dBTP`）检测与 `-1.0 dBTP` 正增益安全上限。

### 实时声学分析仪表
- **SPLIT 视图**：
  - **155 柱对数频谱**：带重力峰值保持物理效果，支持 `-60` / `-72` / `-96 dB` 噪底量程切换。
  - **620 点高精度 FFT 连续曲线**：与柱状频谱之间一键丝滑动画切换（`BARS` ↔ `FFT`），精细刻画基频与泛音峰。
  - **65 扇区三频段极坐标声场**：实时分离显示 `LOW` / `MID` / `HIGH` 声场分布，并同步呈现相位相关性（`Φ`）、声场宽度与左右平衡。
- **SPEC 视图**：左侧垂直对数 FFT 频谱紧贴右侧 680 行冰川瀑布 2D 声谱图，直观呈现时间-频率织体。
- **LUFS 视图**：匹配屏幕刷新率的 36 秒滚动 EBU R128 响度曲线，实时监测 **短期（3s）**、**瞬时（400ms）**、**整合响度**、**响度范围（LRA）**、**动态余量（PSR）** 与 **真峰值（`dBTP`）**。

### 曲库、播放列表与桌面体验
- **内置多歌单快速切换**：曲库顶部支持多本地歌单标签页一键切换、双击原位重命名、复制、导出，浏览其他歌单时不会打断当前播放。
- **极速本地曲库**：即时检索（`Ctrl+F`）、多列排序、高分辨率封面灯箱浏览、基于 `lofty` 的完整元数据检查，以及韩文/多语种曲名安全系统字体回退。
- **标准播放列表与 CUE 分轨**：支持导入 `.m3u`、`.m3u8`、`.pls` 与 `.cue`（自动识别 CUE 虚拟分轨并去重），支持从播放列表直接新建歌单标签页、追加导入或导出为标准播放列表文件。
- **双主题与实时双语**：支持**冬夜深蓝（Dark）**与**冰川雾蓝（Glacier Mist）**双主题丝滑切换，以及 **English / 简体中文**界面实时切换。
- **Windows 原生细节**：3D 雕刻无字硬件风格播控键帽、交互式波形进度拖拽定位、拖入文件冰川磨砂悬停提示、双通道峰值电平表、Windows SMTC 系统媒体控制、任务栏进度条与缩略图悬停播控按钮（`ITaskbarList3`）、可选关闭时最小化到系统托盘，以及单实例命名管道传参唤起。

## 下载与运行环境

- **系统要求**：Windows 11（64 位），支持 Direct3D 11 的显卡。
- **绿色单文件**：直接前往 [Releases](https://github.com/DZYWJ021124/linverno/releases) 下载 `Linverno.exe` 双击即可运行（静态链接 CRT，内置字体在启动时并行解压至内存，无需安装运行库）。

## 命令行参数

```powershell
Linverno.exe [音频或播放列表路径] [--add=<路径>] [--play] [--light] [--norm] `
             [--fps=<60|120|max>] [--vol=<0-100>] [--lang=<en|zh>] [--no-save] [--multi]
```

## 从源码编译

需要 **Rust 2024** 工具链（`x86_64-pc-windows-msvc`，Rust `1.85+`）以及 Windows SDK / MSVC 生成工具。

```powershell
git clone https://github.com/DZYWJ021124/linverno.git
cd linverno
cargo build --release
```

编译产物位于 `target\release\Linverno.exe`（已通过 `.cargo/config.toml` 配置静态链接 Windows CRT）。

## 致谢与第三方开源许可

- **核心依赖**：`gpui-kit` / `gpui-pre`（`Apache-2.0`）、`symphonia` 与 `symphonia-opus`（`MPL-2.0`）、`wasapi`（`MIT`）、`rustfft` 与 `lofty`（`MIT OR Apache-2.0`）、`rfd`（`MIT`）、`windows-rs`（`MIT OR Apache-2.0`）。
- **内置字体**（压缩存放于 `assets/fonts/`，启动时内存解压加载）：
  - **Cormorant Garamond** — SIL Open Font License 1.1
  - **Noto Sans SC** — SIL Open Font License 1.1
  - **Noto Serif SC（`Pa1 Serif SC`）** — SIL Open Font License 1.1
  - **Roboto Mono** — Apache License 2.0

## 许可协议

本项目采用 **[MIT + No Capture License (MITNC-1.1)](LICENSE)**（`SPDX-License-Identifier: LicenseRef-MITNC-1.1`，上游协议仓库：[the-shop/mitnc](https://github.com/the-shop/mitnc)）。

对所有非排除主体（个人与企业）均授予等同 MIT 的自由使用、修改、分发与商用权限；依据 [LICENSE](LICENSE) 第 2 条，明确排除实施非对称研究限制或 VIP 封锁的 AI 实验室及其受控集团使用或抓取本作品。

# L'inverno（Linverno）功能增删与工程优化建议

> 基于对 `D:\workplace\linverno` 全仓代码的逐模块审计，并结合 Windows WASAPI Exclusive + UAC2 USB DAC（`usbaudio2.sys`）实测经验整理。

---

## 0. 项目现状简评

L'inverno 当前已经是一个完成度很高的原生 Rust + GPUI Hi-Res 音频播放器，很多底层设计明显优于同类桌面播放器：

- **音频与 DSD 链路扎实**：支持 WASAPI Exclusive / Shared、Native DSD（`U32_LE` / `U16_LE`）、DoP 1.1、`dsd.rs` 纯 Rust CIC3 实时软件解码、以及 64-tap Kaiser 窗 polyphase `SincResampler`。
- **视听同步设计克制且精准**：通过 `LOOKAHEAD_SECS`（115 ms）前瞻解码队列实现零相位对称 8192/16384 点 FFT，并配合作者自研的 `av_sync_offset_ms` 偏移校准与按需 RAF 渲染。
- **体验细节完善**：已具备 Gapless 无缝切歌、EBU R128 响度归一化与 5 ms 平滑斜坡增益、单实例 Named Pipe IPC、Windows SMTC 媒体键集成、CUE 整轨分轨与 M3U8 导入。

因此，后续演进建议聚焦在：**补齐专业音频播放器的核心缺失能力、消除实时音频线程的隐性卡顿/失真风险、精简高维护成本但低收益的视觉冗余代码**。

---

## 一、推荐增加（Add）

### 1.1 【P1】音频链路诊断弹层（Signal Path Popover）+ 容器位深策略开关

- **现状**：状态栏当前只展示单行 `chain_label`（如 `EXCL · NATIVE · 48 kHz / 24p · MOONDROP MOONRIVER 3`）。遇到 DAC 协商回退、DoP/Native DSD 失败或缓冲异常时，用户只能看到简短提示，难以排查根因。
- **建议增加**：
  - 点击状态栏的链路标签弹出 **Signal Path 诊断卡片**，展示：
    - 源文件参数（编码、采样率、位深、声道）
    - 实际协商的 WASAPI 输出格式（`WaveFormat` 容器位深 / 有效位深 / 采样率 / `WAVEFORMATEXTENSIBLE` 或 `WAVEFORMATEX`）
    - 实际分配的 `buffer_frames` 与周期毫秒数（如 `448 frames · 9.33 ms`）
    - 是否启用软件重采样（`SincResampler`）、响度增益（dB）、音量衰减系数、是否处于严格 Bit-Exact 状态
    - 最近一次 `Exclusive fallback` / `DoP fallback` 的原始原因与设备枚举结果
  - 增加可选设置项 **Exclusive 位深策略**：`Auto（推荐：24/32 → 24p → 32i → 32f → 16i）` / `Prefer 32-bit` / `Prefer 24-bit` / `Match Source`。
- **涉及文件**：[`src/audio/engine.rs`](file:///D:/workplace/linverno/src/audio/engine.rs)、[`src/ui/titlebar.rs`](file:///D:/workplace/linverno/src/ui/titlebar.rs)、[`src/storage.rs`](file:///D:/workplace/linverno/src/storage.rs)

---

### 1.2 【P1】PCM 严格 Bit-Exact 直通锁定开关

- **现状**：目前仅在 DSD Bitstream（Native DSD / DoP）模式下 `last_bit_perfect = true` 会自动绕过软件音量与响度归一化；普通 PCM 模式下若用户误开响度归一化或误碰音量条（哪怕 99%），PCM 数据仍会经过浮点乘法缩放。
- **建议增加**：
  - 增加 **PCM Direct / Bit-Exact** 开关（或当 `Exclusive && src_rate == out_rate && volume == 100% && !norm_on` 时在 UI 明确点亮 `BIT-EXACT` 徽章）。
  - 开启 Direct 模式时自动锁定软件增益 `g = 1.0`、跳过响度归一化与浮点增益乘法，让用户把音量控制完全交给外置耳放/DAC。
- **涉及文件**：[`src/audio/engine.rs`](file:///D:/workplace/linverno/src/audio/engine.rs#L1321-L1383)、[`src/ui/titlebar.rs`](file:///D:/workplace/linverno/src/ui/titlebar.rs)

---

### 1.3 【P1】ReplayGain Album 模式 + CUE / M3U 非 UTF-8 编码自动识别

- **现状**：
  - 响度归一化目前只有单曲 Track 级别（[`src/tags.rs`](file:///D:/workplace/linverno/src/tags.rs) 未区分 `REPLAYGAIN_ALBUM_GAIN` / `REPLAYGAIN_ALBUM_PEAK`），听古典、OST、Live 或概念专辑时，强行把轻柔间奏推到与高潮曲目相同响度，会破坏专辑原本的动态落差。
  - [`src/library.rs:164-171`](file:///D:/workplace/linverno/src/library.rs#L164-L171)（`parse_m3u_file`）和 [`src/library.rs:205-212`](file:///D:/workplace/linverno/src/library.rs#L205-L212)（`parse_cue_file`）直接用 `String::from_utf8_lossy` 解码。日音 / 同人 / 中文 CD 抓轨的 `.cue` 与 `.m3u` 大量采用 **Shift-JIS / GBK / UTF-16 LE**，会导致歌名乱码甚至 `FILE "..."` 路径解析失败无法导入。
- **建议增加**：
  - 引入轻量编码探测/解码（如 `encoding_rs` + BOM 检查：UTF-8 → UTF-16 LE/BE → GB18030 / Shift-JIS 回退）。
  - 在 `tags.rs` 读取 `REPLAYGAIN_ALBUM_GAIN` / `REPLAYGAIN_ALBUM_PEAK`，提供归一化模式切换：`Off` / `Track` / `Album`（智能模式：按专辑顺序播放时优先 Album Gain，随机播放时切 Track Gain）。
- **涉及文件**：[`src/library.rs`](file:///D:/workplace/linverno/src/library.rs#L164-L212)、[`src/tags.rs`](file:///D:/workplace/linverno/src/tags.rs)、[`src/audio/loudness.rs`](file:///D:/workplace/linverno/src/audio/loudness.rs)

---

### 1.4 【P1】播放队列（Up Next）+ 曲目右键菜单 + 常用快捷键补齐

- **现状**：
  - 曲库只有全局列表 + 排序/随机，缺少临时插播队列（“下一首播放 / 加入队列”）。
  - 曲目列表缺少右键菜单（定位到资源管理器、查看音频标签详情、重新扫描响度、仅移除选中项等）。
  - [`src/main.rs:1754-1805`](file:///D:/workplace/linverno/src/main.rs#L1754-L1805) 快捷键已有 `Space`、`Left/Right`、`1/2`、`T`、`R`，但缺少桌面播放器高频肌肉记忆键。
- **建议增加**：
  - 轻量 **Up Next 队列**（优先于当前顺序/随机队列出队，并同步触发 `PreloadNext` 保持 Gapless）。
  - 曲目右键上下文菜单：`Play Next`、`Reveal in Explorer`、`Track Info / Tags`、`Remove from Library`。
  - 补齐快捷键：`Ctrl+F`（聚焦搜索框）、`Up/Down` 或 `Ctrl+Up/Down`（音量 ±5%）、`M`（静音/恢复）、`Ctrl+Left/Right` 或 `N/P`（上/下一首）、`Esc`（清空搜索框或取消多选）。
- **涉及文件**：[`src/main.rs`](file:///D:/workplace/linverno/src/main.rs#L1750-L1810)、[`src/ui/library.rs`](file:///D:/workplace/linverno/src/ui/library.rs)

---

### 1.5 【P2】可选 10 段参量均衡器（PEQ）+ AutoEQ 导入

- **现状**：面向耳机/Hi-Res 发烧友场景时，很多用户会针对特定耳机/耳塞加载 Harman / AutoEQ 曲线。
- **建议增加**：
  - 在 `fill_and_write` 的 PCM 浮点管线里增加**完全可旁路（Bypass 时零计算、零 Bit-Exact 破坏）**的 `f64` biquad 级联 PEQ（含前置衰减 Preamp 防削波）。
  - 支持直接导入标准 EqualizerAPO / AutoEQ `.txt` 配置文件，并在非 Direct 模式下生效（Bit-Exact / DSD Bitstream 时自动旁路）。
- **涉及文件**：新增 `src/audio/eq.rs`，接入 [`src/audio/engine.rs`](file:///D:/workplace/linverno/src/audio/engine.rs)

---

## 二、推荐优化（Optimize）

### 2.1 【P0】实时音频线程去阻塞 + 提升 MMCSS `"Pro Audio"` 线程优先级

- **现状问题**：当前 `audio_thread_main`（[`src/audio/engine.rs`](file:///D:/workplace/linverno/src/audio/engine.rs)）在音频输出同一条线程里同步执行了多个可能耗时的操作：
  1. `Cmd::PreloadNext`（[`engine.rs:2089-2116`](file:///D:/workplace/linverno/src/audio/engine.rs#L2089-L2116)）：同步在音频线程内 `AudioSource::open(&path)` + `seek()`，在机械硬盘 / NAS / 超大 FLAC 或 DSF 上容易超过 9 ms Exclusive 周期导致爆音断流。
  2. `loudness::cache_get`（被 `resolve_norm` 在切歌/Gapless 切换时调用）：涉及文件 `metadata()` 与全局 `Mutex` / 磁盘读写。
  3. `fft.compute(...)`（[`engine.rs:2753-2777`](file:///D:/workplace/linverno/src/audio/engine.rs#L2753-L2777)）：在音频线程里直接做 8192/16384 点 FFT（虽然 Release 模式很快，但在高采样率 192kHz / Debug 构建或 CPU 抢占时仍有挤占音频周期的风险）。
  4. 音频线程目前以普通线程优先级运行，未注册 Windows MMCSS（`AvSetMmThreadCharacteristicsW("Pro Audio")`）。
- **优化建议**：
  - 在 `audio_thread_main` 入口调用 `AvSetMmThreadCharacteristicsW("Pro Audio")` 并在退出时 `AvRevertMmThreadCharacteristics`（显著降低切窗/后台编译/浏览器负载下的独占模式爆音概率）。
  - 将 `PreloadNext` 的文件打开与 `seek` 移到后台 worker 线程，完成后通过 channel 把准备好的 `PreloadedTrack` 交回音频线程。
  - 将 `FftAnalyzer` 的环缓冲改为无锁单生产者单消费者（或短锁拷贝最新帧），把 FFT 计算移出实时写缓冲循环（放到专用分析线程或 UI 渲染前按需计算）。
- **涉及文件**：[`src/audio/engine.rs`](file:///D:/workplace/linverno/src/audio/engine.rs)、[`Cargo.toml`](file:///D:/workplace/linverno/Cargo.toml)（新增 `Win32_System_Threading` / `Win32_Media_Audio` MMCSS feature）

---

### 2.2 【P1】修复 DSD `refill_block` 潜在短读问题

- **现状问题**：[`src/audio/dsd.rs:400-417`](file:///D:/workplace/linverno/src/audio/dsd.rs#L400-L417) 中 `refill_block` 直接调用 `self.file.read(&mut self.raw_block[..want])`，未循环读满 `want` 字节（DSF 要求完整读取 `block_size_per_channel * channels` 才对齐左右声道块）。如果底层 `File::read` 在网络共享/SMB/慢速介质上发生部分返回（short read），会导致左右声道交错错位、输出刺耳噪声。
- **优化建议**：改为循环读取直到读满 `want` 字节或真正返回 `Ok(0)`（EOF），并在未凑齐一整块时按协议零填充/静音码（`0x69`）补齐。
- **涉及文件**：[`src/audio/dsd.rs`](file:///D:/workplace/linverno/src/audio/dsd.rs#L400-L420)

---

### 2.3 【P1】`track_number` 真正接入专辑排序与列表展示

- **现状问题**：`TrackMeta` 已在 [`src/tags.rs`](file:///D:/workplace/linverno/src/tags.rs) 和 [`src/library.rs:393`](file:///D:/workplace/linverno/src/library.rs#L393) 完整解析并持久化了 `track_number`，但 [`src/main.rs:685-697`](file:///D:/workplace/linverno/src/main.rs#L685-L697) 的 `SortMode::AlbumAsc` / `AlbumDesc` 排序仅按 `album` 名字排序，同一张专辑内部曲目仍按导入顺序排列，未按 `track_number`（及 `disc_number`）次级排序。
- **优化建议**：
  - `AlbumAsc` / `AlbumDesc` 改为 `(album.to_lowercase(), disc_number, track_number, title.to_lowercase())` 复合排序；
  - 可在 `tags.rs` 顺手补充 `disc_number` 解析，并在专辑视图/曲库列中展示曲号。
- **涉及文件**：[`src/main.rs`](file:///D:/workplace/linverno/src/main.rs#L680-L705)、[`src/library.rs`](file:///D:/workplace/linverno/src/library.rs#L411-L470)、[`src/tags.rs`](file:///D:/workplace/linverno/src/tags.rs)

---

### 2.4 【P1】冷启动 `path.exists()` 异步化 + 波形包络磁盘缓存

- **现状问题**：
  - [`src/storage.rs:92-101`](file:///D:/workplace/linverno/src/storage.rs#L92-L101) 的 `load_library()` 在主线程启动时对曲库里每一首曲目同步执行 `t.path.exists()`。当曲库扩大到数千首或包含移动硬盘/NAS 路径时，会直接拖慢冷启动甚至在离线时误删曲库记录。
  - 每次切歌都会全文件重解码扫描生成 160-bin 波形包络（`spawn_waveform_scan`），大体积 24-bit/192kHz FLAC 或 DSD256 会带来反复的 CPU/磁盘开销。
- **优化建议**：
  - 启动先无条件加载 `library.json` 立即渲染界面，后台异步校验文件可用性；失联文件标记为“灰色不可用/离线”而不是直接静默丢弃。
  - 与 `loudness.json` 类似，将 `WAVE_BINS`（160 × 2 字节量化为 `u8` 仅 ~320 B/曲）缓存到 `waveforms.bin` 或 `waveforms.json`（按 `key + mtime + size` 校验），二次播放瞬间出波形、零全曲重解码。
- **涉及文件**：[`src/storage.rs`](file:///D:/workplace/linverno/src/storage.rs#L92-L102)、[`src/audio/engine.rs`](file:///D:/workplace/linverno/src/audio/engine.rs)

---

### 2.5 【P2】Shared 模式统一优先走自研 `SincResampler`

- **现状问题**：[`src/audio/engine.rs:799-875`](file:///D:/workplace/linverno/src/audio/engine.rs#L799-L875) 中 `try_open_shared` 先用源文件采样率打开 Shared 流并开启 `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | SRC_DEFAULT_QUALITY`，把重采样交给 Windows 默认 SRC，只有在初始化失败时才回退到 `mix_rate` 走项目自研的 64-tap Kaiser `SincResampler`。
- **优化建议**：Shared 模式下直接以 `mix_rate`（`autoconvert: false`）打开，让所有跨采样率转换统一经过你已经写好的高精度 64-tap Kaiser `SincResampler`，避免 Windows 默认 SRC 劣化高频与相位响应。
- **涉及文件**：[`src/audio/engine.rs`](file:///D:/workplace/linverno/src/audio/engine.rs#L799-L911)

---

### 2.6 【P2】曲库 `Clear` 按钮防误触确认 + 建立 Git 仓库

- **现状问题**：
  - [`src/ui/library.rs:397-409`](file:///D:/workplace/linverno/src/ui/library.rs#L397-L409) 的 `Clear` 按钮点击一次就直接调用 `this.clear_library(win, cx)` 清空全部曲库并覆盖写入 `library.json`，没有任何确认或撤销机制。
  - `D:\workplace\linverno` 当前未初始化 Git 仓库，迭代或重构时无法便捷 diff / 回滚。
- **优化建议**：
  - 给 `Clear` 按钮增加二次点击确认（例如首次点击变为 `Confirm Clear?` 并 3 秒后自动复原，或弹出确认框）。
  - 在 `D:\workplace\linverno` 初始化 Git（配置 `.gitignore` 忽略 `/target`），后续每次功能迭代都能清晰追踪与一键回退。
- **涉及文件**：[`src/ui/library.rs`](file:///D:/workplace/linverno/src/ui/library.rs#L395-L412)

---

## 三、推荐删除 / 精简（Remove / Trim）

### 3.1 【P1】移除解码器实际不支持的“死扩展名”

- **现状问题**：
  - [`src/tags.rs:14`](file:///D:/workplace/linverno/src/tags.rs#L14) 的 `AUDIO_EXTENSIONS` 列出了 `"opus"` 和 `"wma"`，但 [`Cargo.toml:14-31`](file:///D:/workplace/linverno/Cargo.toml#L14-L31) 的 Symphonia 依赖未启用 Opus 解码支持且 Symphonia 不支持 WMA。
  - [`src/library.rs:277`](file:///D:/workplace/linverno/src/library.rs#L277) 的 CUE 镜像回退列表包含 `"ape"` 和 `"wv"`（WavPack），Symphonia 未启用 WavPack 且 `"ape"` 仅在 Symphonia 里是 APE 标签而非 Monkey's Audio 编解码器。
  - 结果是这些文件能成功导入曲库，却在点击播放时报错失败，体验割裂。
- **建议处理**：
  - 从 `AUDIO_EXTENSIONS` 移除 `"wma"`（及未启用编码器时的 `"opus"`），从 CUE 回退列表移除 `"ape"`、`"wv"`；或者如果确实需要播放 `.opus`，在 `Cargo.toml` 正式补上对应的 Opus 解码支持后再开放扩展名。
- **涉及文件**：[`src/tags.rs`](file:///D:/workplace/linverno/src/tags.rs#L13-L16)、[`src/library.rs`](file:///D:/workplace/linverno/src/library.rs#L277)

---

### 3.2 【P2】评估删除/简化“桌面 BitBlt 截图 + 径向水波纹”主题切换双管线

- **现状问题**：为了实现切换明暗主题时的径向波纹扩散动画，项目维护了一整套跨多个核心文件的并行渲染与截屏基础设施：
  - [`src/transition.rs`](file:///D:/workplace/linverno/src/transition.rs)：整套波纹帧同步与缓存状态机
  - [`src/capture.rs`](file:///D:/workplace/linverno/src/capture.rs)：通过 Win32 `BitBlt` 抓取窗口快照（同时混杂了真正有价值的 DWM 暗色标题栏同步与 SwapChain resync）
  - [`src/theme.rs`](file:///D:/workplace/linverno/src/theme.rs)：`WaveField` 逻辑
  - [`src/spectrum.rs:545`](file:///D:/workplace/linverno/src/spectrum.rs#L545)（`paint_spectrum_with_waves`）与 [`src/waveform.rs:311,473`](file:///D:/workplace/linverno/src/waveform.rs#L311)（`paint_waveform_with_waves` / `paint_level_meter_with_waves`）：频谱、波形、电平表全部维护了常规版 + 波纹版**两套几乎重复的绘制代码**。
- **建议处理**：
  - **保留** `capture.rs` 中真正修复 GPUI/Windows 问题的 DWM 暗色标题栏同步与 SwapChain resync 逻辑；
  - 如果你不是特别执着于“波纹扩散”这一项主题切换动效，建议删除 `transition.rs`、`BitBlt` 截屏以及 `*_with_waves` 双份绘制函数，改为简洁的纯色板切换或 120 ms 颜色插值。后续改频谱/波形 UI 时维护成本直接减半。

---

### 3.3 【P2】按需评估内嵌全量 CJK 字体的体积减负

- **现状问题**：[`assets/fonts/`](file:///D:/workplace/linverno/assets/fonts) 内嵌了 3 个全量中文字体（压缩后合计 **~23.8 MB**：`Pa1SerifSC.ttf.deflate` 11.25 MB、`NotoSansSC-Bold.ttf.deflate` 6.24 MB、`NotoSansSC-Regular.ttf.deflate` 6.17 MB），导致 Release 单文件体积达到 **56.3 MB**，且冷启动需要在内存中全量 inflate ~44 MB 字体数据。
- **建议处理**：
  - 如果追求“单文件绿色分发且跨机器字体完全一致”，可以保留当前方案，或将 CJK 字体按常用字符集做子集化（`pyftsubset`）；
  - 如果主要自用/桌面安装，可仅内嵌小体积的英文字体/等宽字体（`CormorantGaramond` + `RobotoMono` 合计仅 ~150 KB），CJK 回退到 Windows 自带的 `Microsoft YaHei UI` / `Yu Gothic UI`（或外置可选字体目录），Release 体积可直接从 56 MB 降到 ~32 MB，冷启动内存和耗时也会明显下降。
- **涉及文件**：[`src/fonts.rs`](file:///D:/workplace/linverno/src/fonts.rs)、[`assets/fonts/`](file:///D:/workplace/linverno/assets/fonts)

---

## 四、当前基线状态与后续排查备注

> 根据要求，[`src/audio/engine.rs`](file:///D:/workplace/linverno/src/audio/engine.rs) 已完整回退到修改前的原始基线版本（2865 行），[`target/release/Linverno.exe`](file:///D:/workplace/linverno/target/release/Linverno.exe) 亦已按原始源码重新构建。

后续如果要再动 WASAPI 独占链路的“深度改造”，建议按以下顺序单独隔离验证，避免多点改动叠加引入回归：
1. **先建 Git 基线再单点提交**：每次只改一个变量（例如只改周期对齐、或只改事件循环、或只改 `24/32` 打包），改完立刻用 44.1k/16b、48k/24b、192k/24b 三档曲目做 A/B 实听对照。
2. **重点验证 `usbaudio2.sys` 下的 Event-Driven vs Polling-Driven**：`wasapi` crate 官方文档明确指出 Windows 标准 USB 驱动在 `EventsExclusive` 下对非整毫秒周期/回调抖动更敏感；如需提升稳定性，可重点对比 `def_period`（`100_000 hns` = 10 ms）与 `PollingExclusive` 两种模式，并先将 `fft.compute` / `PreloadNext` 移出实时音频线程、注册 MMCSS `"Pro Audio"` 线程优先级。

---

## 五、推荐实施路线图

| 阶段 | 优先事项 | 预期收益 | 改动风险 |
| :--- | :--- | :--- | :--- |
| **Phase 1（稳健与防错）** | 初始化 Git；修复 DSD `refill_block` 短读；清除死扩展名；`Clear` 二次确认；`track_number` 接入专辑排序 | 零破坏性，立刻消除多处边界坑与误操作风险 | 极低 |
| **Phase 2（音频架构升级）** | 音频线程注册 MMCSS `"Pro Audio"`；`PreloadNext` / 波形缓存 / FFT 计算移出实时音频线程；Shared 统一走 `SincResampler` | 极端高负载 & 高采样率下稳定性大幅提升，切歌与冷启动更快 | 中 |
| **Phase 3（发烧与日常体验）** | Signal Path 诊断弹层 + 容器位深策略；PCM Bit-Exact 直通锁定；CUE/M3U 多编码探测 + ReplayGain Album；Up Next 队列、右键菜单与快捷键 | 从“极客原型”升级为日常主力 Hi-Res 播放器 | 低～中 |
| **Phase 4（可选减负/扩展）** | 评估精简 `BitBlt` 波纹双管线与内嵌字体体积；按需加入可旁路 10 段 PEQ / AutoEQ 导入 | 长期可维护性翻倍、安装包瘦身，或扩展耳机调音玩法 | 中 |

# L'inverno 应用图标设计需求 — 方案 D1：结构共边 · 负空间一体（`L` + `▶`）

## 应用简介
- **名称**：L'inverno（维瓦尔第《四季·冬》Op. 8 No. 4）
- **品类**：Windows 原生 Hi-Res 无损音频播放器 & 实时频谱分析仪
- **核心思路**：把高冷优雅的巴洛克斜体衬线 `L`（参考 *Cormorant Garamond* 字体气质）与播放三角 `▶` 做成**负空间一体切割的单一精密徽章**——不再是“白字贴在青三角上”，而是两者共边咬合、浑然一体。

## 必须规避的上一版问题
1. **严禁**花哨笨重的左下角大圆环打结（不要婚礼手写体，不要圆滚滚的 `L`）。
2. **严禁**两个图形硬叠产生“贴纸投影”和左下角尴尬露出的小尖角（Tangent Clash）。
3. **严禁**重心偏左下，整体必须视觉居中且略微向右自然舒展。

## Light & Dark 双模式自适应规范
- **底座**：采用略有通透层次的**深冬夜蓝圆角矩形（Squircle）**（`#102033` → `#18304B`，刻意避开纯黑，防止在 Windows 深色任务栏里“融化消失”）。
- **双模式关键轮廓**：底座外缘必须有一圈**克制、锐利的 1px–2px 冰银/冰蓝细金属倒角边框（`#4A89A3` → `#74C6DC`）**：
  - 在 **Dark 模式任务栏/桌面**下，靠这道极细冷光轮廓与纯黑背景利落分离；
  - 在 **Light 模式任务栏/桌面**下，深冬夜蓝底座自带宝石般的高对比度。
- **背景**：纯白干净背景，**不要画任何底座外部的投影或光晕**，便于后续精确扣成透明 `.ico`。

## 画面描述（直接发给 Nano Banana 执行）
```text
Luxury minimalist Windows 11 desktop app icon for a Hi-Res audio player named L'inverno, engineered to look razor-sharp on BOTH Windows Dark Mode and Light Mode taskbars. One centered sleek rounded-square squircle tile in rich matte deep winter navy (#102033 to #18304B — never pure black) framed by a refined, crisp thin brushed glacial-steel outer rim (#4E93AD catching subtle frost highlight #BCECF5 at the top edge) so the tile separates cleanly from both dark and bright backgrounds. Inside the tile is a single unified precision geometric monogram fusing a refined classical italic serif letter "L" (inspired by Cormorant Garamond Bold Italic — tall, slender, sharp high-contrast strokes, pointed serifs, NO curly bottom-left loop, NO bubbly script) with a crisp right-pointing play triangle (▶) through clean negative-space integration: the tall angled stem and sweeping base of the satin frost-silver "L" (#E8F0F8) form the left structural spine and lower cradle, separated by a razor-clean uniform navy negative-space gap from the right-pointing faceted glacial-cyan play triangle body (#5CE1E6 to #3496A8), so both shapes lock together into one balanced, indivisible emblem with zero overlapping shadows and zero awkward corner clashes. Add one tiny, ultra-subtle warm concert amber highlight sliver (#F5A623) along the inner apex bevel of the cyan play triangle. Optically centered, matte satin anodized metal finish, NO sticker drop shadows, NO translucent jelly glass, NO neon bloom, NO outer drop shadow behind the tile, NO extra text, crisp and instantly recognizable as a music player at 16x16 and 24x24 taskbar sizes, isolated cleanly on a pure flat solid white background (#FFFFFF).
```

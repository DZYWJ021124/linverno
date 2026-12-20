# L'inverno 应用图标设计需求 — VS Code 风格 1：折叠冰蓝播放丝带

## 风格锚点
- **直接对标 Visual Studio Code 图标的 Microsoft Fluent Design 折叠丝带美学**：
  - **绝对不要外层圆角方框（NO squircle / NO tile / NO border）**，图标本身就是悬浮在透明背景上的独立几何主体！
  - **三阶同色系冰蓝折叠层次**：通过深海冬蓝 `#0F5C78`（暗部底层）、冰川蓝 `#1F93B0`（中层折面）、亮冰青 `#5CE1E6`（表层高光折面）三层丝带交叉折叠，仅在丝带交叠处产生极克制的柔和折影。
  - **天然适配 Windows Light & Dark 双模式**：无方框束缚；深冬蓝面在浅色任务栏上稳重清晰，亮冰青面在深色任务栏上通透醒目。

## 核心意象
- 一条连续弯折的宽幅冰蓝几何丝带，利落折出一枚立体交错的**播放三角（`▶`）**轮廓——如同 VS Code 用丝带折出 `< >`，L'inverno 用丝带折出音频播放标志，圆角恰到好处、极度现代、缩小到 `16×16` 一眼认出是播放器。

## 严格画面约束
- `1:1` 正方形（1024×1024），纯平纯白背景（`#FFFFFF`），主体居中并留 `15%` 边距。
- **严禁外框/底座/圆形底板、严禁金属拉丝/玻璃果冻/3D 凸边、严禁主体外部投影、严禁任何文字或字母**。

## 画面描述（直接发给 Nano Banana 执行）
```text
Modern Microsoft Fluent Design desktop app icon in the exact minimalist folded-ribbon visual style of the Visual Studio Code logo, for a Hi-Res audio player named L'inverno. A single standalone floating geometric folded ribbon emblem — strictly NO enclosing square box, NO rounded tile, NO circular badge, NO border frame. A continuous, bold, smoothly rounded geometric ribbon folds crisply in 3 overlapping angled segments to form an unmistakable, dynamic right-pointing play triangle (▶) silhouette with clean origami-like ribbon overlap (echoing how the VS Code icon folds a blue ribbon into a bracket). Rendered exclusively in three harmonious matte-smooth shades of glacial winter cyan and deep arctic blue: deep winter teal (#0F5C78) for the rear under-fold, rich glacier blue (#1F93B0) for the middle fold, and luminous ice cyan (#5CE1E6) for the front top ribbon layer, with soft subtle cast shadows ONLY where one ribbon segment overlaps another. Engineered for crisp contrast on BOTH dark and light Windows 11 taskbars. Flat-to-subtle-gradient vector precision, clean rounded ribbon corners, NO metallic texture, NO glossy glass, NO bevels, NO neon glow, NO drop shadow onto the background, NO text, NO letters, ultra-legible at 16x16 taskbar size, centered with clean padding on a pure flat solid white background (#FFFFFF).
```

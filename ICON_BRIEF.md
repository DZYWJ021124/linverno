# L'inverno — 应用图标设计简报 & Nano Banana 提示词

> **项目定位**：L'inverno（维瓦尔第《四季·冬》Op. 8 No. 4）是一款原生 Windows Hi-Res 无损音频播放器与实时频谱分析仪（支持 WASAPI 独占、DSD Native/DoP、多分辨率零相位频谱）。
>
> **核心原则**：**一眼能认出是专业音频播放器 / 频谱工具**，同时以“冬夜冰蓝 + 音乐厅暖琥珀”配色与材质传递《冬》的克制高级感——避免泛化的“纯雪花”符号。

---

## 一、品牌色板（与当前界面完全一致）

| 角色 | 名称 | HEX | 用途建议 |
| --- | --- | --- | --- |
| 底色 | 冬夜深蓝 Midnight Winter | `#0D1826` → `#132236` | 图标圆角底板（Squircle）主渐变 |
| 边框/高光 | 冰雾蓝 Frost Edge | `#284161` / `#E8F0F8` | 极细玻璃边缘反光与冷色高光 |
| 主色 | 冰川青 Glacial Cyan | `#5CE1E6` / `#3496A8` | 核心音频主体（频谱柱 / 播放键 / 声波） |
| 点缀色 | 琥珀金 Concert Amber | `#F5A623` | 峰值点、正在播放能量核心、极克制的暖色点睛 |

---

## 二、通用技术规范（发给 Nano Banana 时附带）

- **画幅与构图**：`1:1` 正方形（1024×1024），主体居中，四周保留约 `12%–15%` 呼吸边距，方便打包 Windows `.ico`。
- **外形风格**：现代 Windows 11 Fluent / macOS 精密音频仪表美学；深海冬夜蓝圆角矩形底座（Squircle）搭配清透磨砂玻璃与金属拉丝微质感。
- **小尺寸可读性**：必须在任务栏 `16×16` / `24×24` / `32×32` 下依然轮廓清晰、不糊成一团——**不要放任何文字、字母或琐碎装饰线**。
- **背景要求**：纯色干净背景（深色或纯白均可，避免复杂场景/水印/多余阴影截断）。

---

## 三、四套备选创意方案与 Nano Banana 提示词

以下 4 组提示词可直接整段复制给 Nano Banana 生成对比（英文提示词通常控制力更稳，后面附中文说明方便挑选）：

### 方案 A｜冰晶频谱柱 × 播放三角（最贴合“播放器 + 实时频谱仪”）

- **视觉意象**：5–7 根由冰川青折射玻璃构成的垂直频谱柱，柱群轮廓自然围合/衬托出一个锐利的播放三角，最高柱顶端以一粒细微琥珀金峰值点（Peak Hold）收尾——直击 L'inverno 界面最核心的视觉语言。
- **Prompt（直接复制）**：
```text
Modern Windows 11 desktop app icon for a Hi-Res audio player and real-time spectrum analyzer named L'inverno. Centered sleek rounded square (squircle) icon tile in deep midnight winter navy (#0D1826 to #132236) with subtle frosted glass bevel. Inside the tile, a crisp minimalist geometric fusion of an equalizer spectrum bar graph and a play triangle symbol: 5 vertical crystalline audio frequency bars sculpted from translucent glacial cyan glass (#5CE1E6 and #3496A8) arranged so their silhouette forms a clean right-pointing play icon, with a single tiny glowing warm concert amber peak-hold cap (#F5A623) atop the tallest bar. Clean vector-like precision, studio audio hardware aesthetic, subtle internal specular frost reflection, sharp silhouette legible at 16x16 taskbar size, centered with generous safe margin, plain solid neutral background, no text, no letters, no watermark.
```

---

### 方案 B｜极简冰霜黑胶唱片 × 播放核心（最经典的 Hi-Fi 播放器辨识度）

- **视觉意象**：深蓝金属微槽 Hi-Res 唱片碟片，高光沿冰川青斜向扫过，中心轴并非普通圆孔，而是一枚锐利的冰蓝/琥珀微光播放三角，外圈隐约环绕一圈精细的频谱刻度弧线。
- **Prompt（直接复制）**：
```text
Minimalist luxury Windows 11 app icon for an audiophile Hi-Res music player. Centered rounded-square squircle tile in deep midnight blue (#0D1826) containing a precision-machined dark navy vinyl / high-res audio disc with delicate concentric metallic micro-grooves catching glacial frost cyan light (#5CE1E6). In the center label of the disc sits a crisp, unmistakable right-pointing play triangle crafted in luminous frosted ice cyan with a refined warm amber accent edge (#F5A623). Subtle audio analyzer tick arc along the outer rim. Clean modern industrial Hi-Fi DAC aesthetic, ultra-crisp geometry, strong contrast readable at small 24px icon size, centered with clean padding on a plain solid background, no text, no numbers, no clutter.
```

---

### 方案 C｜冰雕棱面播放键 × 声波涟漪（极简通用、缩到 16px 最犀利）

- **视觉意象**：摒弃复杂元素，用一块精密几何切割的冰川蓝棱面播放三角作为绝对主角，右侧带出两道极克制的声波弧线，底部透出一点点冬夜音乐厅壁炉般的暖琥珀折射光。
- **Prompt（直接复制）**：
```text
Ultra-clean modern Windows 11 Fluent app icon for a Hi-Res audio player. Centered rounded square tile with deep midnight winter blue gradient (#0D1826 to #162942) and crisp frosted glass edge. The hero symbol is a bold, faceted crystalline play button triangle sculpted from luminous glacial cyan glass (#5CE1E6 to #3496A8) with clean geometric prism facets and a subtle warm amber refraction glow (#F5A623) along one inner bevel, accompanied by two delicate minimalist soundwave arcs radiating to the right. High-end Apple/Windows native app icon polish, balanced negative space, instantly recognizable as a music player even at 16x16 pixels, plain solid background, zero text, no letters.
```

---

### 方案 D｜巴洛克小提琴曲线 × 频谱声波（最有《四季·冬》艺术签名感）

- **视觉意象**：致敬维瓦尔第 Op. 8 No. 4《冬》小提琴协奏曲：深蓝圆角底座上，一道极简抽象的小提琴琴身/f 孔流线与冰川青音频波形交织，中间自然留白构成清晰播放键轮廓，琴弦处点亮一抹琥珀微光。
- **Prompt（直接复制）**：
```text
Refined modern desktop app icon for a classical Hi-Res music player inspired by Vivaldi's Winter. Centered rounded-square squircle tile in deep midnight winter blue (#0D1826 to #132236). Inside, a sleek minimalist emblem blending a stylized geometric play triangle with an elegant flowing violin f-hole curve and crisp audio waveform bars, rendered in frosted glacial cyan (#5CE1E6) and brushed silver-ice (#E8F0F8) with a single delicate warm concert amber accent highlight (#F5A623). Luxury studio audio instrument aesthetic, minimal clean strokes without tiny noisy details so it remains crisp at small taskbar sizes, centered on a plain solid background, no text, no letters, no watermark.
```

---

## 四、选图建议 & 后续接入方式

1. **怎么挑图**：把生成图缩到屏幕上一个普通桌面图标那么大看一眼——**如果缩小后依然一眼看出是音乐播放器，且蓝/琥珀层次清楚、没有杂乱小碎点**，就是最适合打成 `.ico` 的底图。
2. **发回给我**：选定满意的图后直接把 PNG 发给我，我会负责：
   - 精修透明背景与居中安全边距；
   - 生成包含 `16 / 24 / 32 / 48 / 64 / 128 / 256 px` 的多分辨率 `assets/app.ico`；
   - 通过 `build.rs` 写入 Windows PE 图标资源与窗口任务栏图标，重新编译单文件 `Linverno.exe` 并实机验证桌面/任务栏/标题栏效果。

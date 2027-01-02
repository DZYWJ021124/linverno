/// Application UI localization (`English` / `简体中文`) with professional audio engineering
/// terminology preserved verbatim (`WASAPI`, `DSD`, `DoP`, `PCM`, `FFT`, `LUFS`, `LRA`, `PSR`,
/// `dBTP`, `EBU R128`, `ReplayGain`, `SPLIT / SPEC / LUFS`, `BARS / FFT`, `SIG / CLIP`, `L/C/R`,
/// `MID / SIDE`, `LOW / MID / HIGH`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Lang {
    #[default]
    En,
    Zh,
}

impl Lang {
    pub const ALL: [Self; 2] = [Self::En, Self::Zh];

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "zh" | "zh-cn" | "zh_cn" | "cn" | "chinese" => Self::Zh,
            _ => Self::En,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Zh => "zh",
        }
    }

    /// Native display name shown in the Language submenu regardless of active UI language so
    /// users can always recognize and switch back effortlessly.
    pub fn native_name(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::Zh => "简体中文",
        }
    }

    /// Selects between an English and Simplified Chinese value.
    #[inline]
    pub const fn pick<T: Copy>(self, en: T, zh: T) -> T {
        match self {
            Self::En => en,
            Self::Zh => zh,
        }
    }

    // ── Common / Header / Settings ──

    pub const fn settings(self) -> &'static str {
        self.pick("Settings", "设置")
    }

    pub const fn theme_label(self, dark: bool) -> &'static str {
        match (self, dark) {
            (Self::En, true) => "Dark",
            (Self::En, false) => "Light",
            (Self::Zh, true) => "深色",
            (Self::Zh, false) => "浅色",
        }
    }

    pub const fn tab_analyzer(self) -> &'static str {
        self.pick("ANALYZER", "分析仪")
    }

    pub const fn tab_library(self) -> &'static str {
        self.pick("LIBRARY", "曲库")
    }

    pub const fn output_gain(self) -> &'static str {
        self.pick("OUTPUT GAIN", "输出增益")
    }

    pub const fn dsd_bit_perfect_dac_hint(self) -> &'static str {
        self.pick(
            "DSD Bit-Perfect · Use DAC volume",
            "DSD Bit-Perfect · 请使用 DAC 音量调节",
        )
    }

    pub const fn search_placeholder(self) -> &'static str {
        self.pick("Search tracks...", "搜索曲目…")
    }

    pub const fn no_disc(self) -> &'static str {
        self.pick("— NO DISC —", "— 未载入曲目 —")
    }

    pub const fn drop_or_add_subtitle(self) -> &'static str {
        self.pick(
            "L'inverno  ·  DROP AUDIO FILES OR OPEN LIBRARY",
            "L'inverno  ·  拖入音频文件或前往曲库添加",
        )
    }

    pub const fn awaiting_signal_watermark(self) -> &'static str {
        self.pick(
            "AWAITING SIGNAL  ·  DROP AUDIO FILES OR OPEN LIBRARY",
            "等待音频信号  ·  拖入音频文件或打开曲库",
        )
    }

    pub const fn measuring_r128_watermark(self) -> &'static str {
        self.pick(
            "MEASURING EBU R128 LOUDNESS & DYNAMICS…",
            "正在测量 EBU R128 响度与动态…",
        )
    }

    // ── Library & Playlist Status / Dialogs ──

    pub fn format_track_count(self, visible: usize, total: usize, filtered: bool) -> String {
        match self {
            Self::En => {
                let noun = if total == 1 { "TRACK" } else { "TRACKS" };
                if filtered {
                    format!("{visible} / {total} {noun}")
                } else {
                    format!("{total} {noun}")
                }
            }
            Self::Zh => {
                if filtered {
                    format!("{visible} / {total} 首曲目")
                } else {
                    format!("{total} 首曲目")
                }
            }
        }
    }

    pub fn format_selected_count(self, count: usize) -> String {
        match self {
            Self::En => format!("{count} SELECTED"),
            Self::Zh => format!("已选 {count} 首"),
        }
    }

    pub fn format_remove_btn(self, sel_count: usize) -> String {
        match self {
            Self::En if sel_count > 1 => format!("Remove ({sel_count})"),
            Self::En => "Remove".to_string(),
            Self::Zh if sel_count > 1 => format!("移除 ({sel_count})"),
            Self::Zh => "移除".to_string(),
        }
    }

    pub fn format_clean_offline_btn(self, count: usize) -> String {
        match self {
            Self::En => format!("Clean {count} Offline"),
            Self::Zh => format!("清理 {count} 首离线"),
        }
    }

    pub fn format_clean_offline_menu(self, count: usize) -> String {
        match self {
            Self::En => format!("Clean All Offline ({count})"),
            Self::Zh => format!("清理所有离线曲目 ({count})"),
        }
    }

    pub fn format_added_hint(self, added: usize, skipped: usize) -> String {
        match self {
            Self::En if skipped > 0 => format!("+{added} added · {skipped} skipped"),
            Self::En => format!("+{added} added"),
            Self::Zh if skipped > 0 => format!("已添加 {added} 首 · 跳过 {skipped} 首"),
            Self::Zh => format!("已添加 {added} 首"),
        }
    }

    pub fn format_loading_file(self, file_label: &str) -> String {
        match self {
            Self::En => format!("Loading {file_label}…"),
            Self::Zh => format!("正在载入 {file_label}…"),
        }
    }

    pub fn format_playlist_empty(self, file_label: &str, missing: usize) -> String {
        match self {
            Self::En if missing > 0 => {
                format!("No reachable files in {file_label} ({missing} missing)")
            }
            Self::En => format!("No playable tracks found in {file_label}"),
            Self::Zh if missing > 0 => {
                format!("{file_label} 中无可用文件（{missing} 个缺失）")
            }
            Self::Zh => format!("{file_label} 中未找到可播放曲目"),
        }
    }

    pub fn format_playlist_loaded(self, loaded: usize, missing: usize, file_label: &str) -> String {
        match self {
            Self::En if missing > 0 => format!("Loaded {loaded} tracks · {missing} missing"),
            Self::En => format!("Loaded {loaded} tracks · {file_label}"),
            Self::Zh if missing > 0 => format!("已载入 {loaded} 首 · {missing} 首缺失"),
            Self::Zh => format!("已载入 {loaded} 首 · {file_label}"),
        }
    }

    pub fn format_export_done(self, written: usize, cue_collapsed: usize, file_label: &str) -> String {
        match self {
            Self::En if cue_collapsed > 0 => format!(
                "Exported {written} files → {file_label} ({cue_collapsed} CUE slices merged)"
            ),
            Self::En => format!("Exported {written} tracks → {file_label}"),
            Self::Zh if cue_collapsed > 0 => format!(
                "已导出 {written} 个文件 → {file_label}（合并 {cue_collapsed} 段 CUE）"
            ),
            Self::Zh => format!("已导出 {written} 首 → {file_label}"),
        }
    }

    pub fn format_export_failed(self, err: &dyn std::fmt::Display) -> String {
        match self {
            Self::En => format!("Export failed: {err}"),
            Self::Zh => format!("导出失败：{err}"),
        }
    }

    pub fn format_removed_hint(self, count: usize) -> String {
        match self {
            Self::En => format!("-{count} removed"),
            Self::Zh => format!("已移除 {count} 首"),
        }
    }

    pub fn format_offline_cleaned_hint(self, count: usize) -> String {
        match self {
            Self::En => format!("-{count} offline cleaned"),
            Self::Zh => format!("已清理 {count} 首离线曲目"),
        }
    }

    pub fn format_play_next_one(self, title: &str) -> String {
        match self {
            Self::En => format!("Play next: {title}"),
            Self::Zh => format!("下一首播放：{title}"),
        }
    }

    pub fn format_play_next_many(self, count: usize) -> String {
        match self {
            Self::En => format!("Play next: {count} tracks"),
            Self::Zh => format!("下一首播放：{count} 首曲目"),
        }
    }

    pub fn format_up_next_queued(self, count: usize) -> String {
        match self {
            Self::En => format!("Up Next: {count} queued"),
            Self::Zh => format!("待播队列：{count} 首"),
        }
    }

    pub fn format_disc_track(self, disc: u32, track: u32) -> String {
        match (self, disc, track) {
            (Self::En, d, t) if d > 0 && t > 0 => format!("Disc {d} · Track {t:02}"),
            (Self::En, d, 0) if d > 0 => format!("Disc {d}"),
            (Self::En, 0, t) if t > 0 => format!("Track {t:02}"),
            (Self::Zh, d, t) if d > 0 && t > 0 => format!("第 {d} 碟 · 第 {t:02} 轨"),
            (Self::Zh, d, 0) if d > 0 => format!("第 {d} 碟"),
            (Self::Zh, 0, t) if t > 0 => format!("第 {t:02} 轨"),
            _ => "—".to_string(),
        }
    }

    pub fn format_rg_value(self, gain: Option<f32>, peak: Option<f32>) -> String {
        match (gain, peak) {
            (Some(g), Some(p)) => format!("{g:+.2} dB (Peak {p:.4})"),
            (Some(g), None) => format!("{g:+.2} dB"),
            _ => self.pick("None", "无").to_string(),
        }
    }

    pub fn format_playlist_created(self, name: &str, loaded: usize, missing: usize) -> String {
        match self {
            Self::En if missing > 0 => format!("Playlist \"{name}\" · {loaded} tracks ({missing} missing)"),
            Self::En => format!("Playlist \"{name}\" · {loaded} tracks"),
            Self::Zh if missing > 0 => format!("已新建歌单「{name}」· {loaded} 首（{missing} 首缺失）"),
            Self::Zh => format!("已新建歌单「{name}」· {loaded} 首"),
        }
    }

    pub fn format_footer_status(self, is_playing: bool, fps_cap: u32, settled: bool) -> String {
        if is_playing {
            let active = self.pick("ACTIVE", "运行中");
            if fps_cap == 0 {
                format!("{active} · MAX FPS")
            } else {
                format!("{active} · {fps_cap} FPS")
            }
        } else if settled {
            format!("{} · 0 FPS", self.pick("IDLE", "空闲"))
        } else {
            self.pick("DECAYING", "衰减中").to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Lang;

    #[test]
    fn lang_roundtrips_and_defaults_safely() {
        assert_eq!(Lang::default(), Lang::En);
        assert_eq!(Lang::from_str("en"), Lang::En);
        assert_eq!(Lang::from_str("zh"), Lang::Zh);
        assert_eq!(Lang::from_str("zh-CN"), Lang::Zh);
        assert_eq!(Lang::from_str("ZH_CN"), Lang::Zh);
        assert_eq!(Lang::from_str("unknown"), Lang::En);
        for &lang in &Lang::ALL {
            assert_eq!(Lang::from_str(lang.as_str()), lang);
            assert!(!lang.native_name().is_empty());
            assert!(!lang.settings().is_empty());
            assert!(!lang.tab_analyzer().is_empty());
            assert!(!lang.tab_library().is_empty());
        }
    }
}

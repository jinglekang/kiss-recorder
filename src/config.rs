use anyhow::Context;
use chrono::Local;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// 录制范围类型
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureScope {
    FullScreen,
    Window,
    Region,
}

impl CaptureScope {
    pub fn label(self) -> &'static str {
        match self {
            Self::FullScreen => "全屏",
            Self::Window => "窗口",
            Self::Region => "自选矩形",
        }
    }
}

/// 极简用户偏好配置（默认全部跟随系统，仅在展开高级设置改动时覆盖）
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct UserPreferences {
    pub scope: CaptureScope,
    pub selected_display_index: usize,
    pub record_system_audio: bool,
    pub record_mic: bool,
    /// `None` 表示始终使用系统默认输出设备内录
    pub system_audio_device_id: Option<String>,
    /// `None` 表示始终使用系统默认麦克风输入设备
    pub mic_device_id: Option<String>,
    pub fps: u32,
    pub output_dir: PathBuf,
}

impl Default for UserPreferences {
    fn default() -> Self {
        Self {
            scope: CaptureScope::FullScreen,
            selected_display_index: 0,
            record_system_audio: true,
            record_mic: false,
            system_audio_device_id: None,
            mic_device_id: None,
            fps: 60,
            output_dir: default_output_dir(),
        }
    }
}

impl UserPreferences {
    pub fn config_file_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("kiss-recorder")
            .join("config.toml")
    }

    pub fn load() -> Self {
        let path = Self::config_file_path();
        let Ok(raw) = fs::read_to_string(&path) else {
            return Self::default();
        };
        let mut prefs: Self = toml::from_str(&raw).unwrap_or_default();
        if prefs.fps != 30 && prefs.fps != 60 {
            prefs.fps = 60;
        }
        prefs
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::config_file_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create config dir {}", parent.display()))?;
        }
        let encoded = toml::to_string_pretty(self).context("failed to serialize preferences")?;
        fs::write(&path, encoded)
            .with_context(|| format!("failed to write config {}", path.display()))?;
        Ok(())
    }

    pub fn ensure_output_dir(&self) -> anyhow::Result<PathBuf> {
        fs::create_dir_all(&self.output_dir).with_context(|| {
            format!(
                "failed to create output directory {}",
                self.output_dir.display()
            )
        })?;
        Ok(self.output_dir.clone())
    }
}

pub fn default_output_dir() -> PathBuf {
    dirs::video_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join("Videos")))
        .unwrap_or_else(|| PathBuf::from("Captures"))
        .join("KissRecorder")
}

/// 生成标准输出文件名 `Rec_YYYY-MM-DD_HH-MM-SS.mp4`
pub fn generate_output_filepath(dir: &Path) -> PathBuf {
    let stamp = Local::now().format("%Y-%m-%d_%H-%M-%S");
    let candidate = dir.join(format!("Rec_{stamp}.mp4"));
    if !candidate.exists() {
        return candidate;
    }
    for suffix in 1..1000 {
        let alt = dir.join(format!("Rec_{stamp}_{suffix}.mp4"));
        if !alt.exists() {
            return alt;
        }
    }
    candidate
}

/// H.264 / NV12 硬编要求画面宽高必须为 2 的倍数（偶数）且不小于最小尺寸
#[inline]
pub const fn align_even_dimension(value: u32, min_even: u32) -> u32 {
    let min_aligned = if min_even < 2 { 2 } else { min_even & !1 };
    let aligned = value & !1;
    if aligned < min_aligned {
        min_aligned
    } else {
        aligned
    }
}

/// 计算窗口动态拉伸（Resize）时等比居中贴入固定偶数画布的目标矩形（Letterbox / Pillarbox）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LetterboxRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

pub fn compute_letterbox_rect(
    src_w: u32,
    src_h: u32,
    canvas_w: u32,
    canvas_h: u32,
) -> LetterboxRect {
    let canvas_w = align_even_dimension(canvas_w, 2);
    let canvas_h = align_even_dimension(canvas_h, 2);
    if src_w == 0 || src_h == 0 {
        return LetterboxRect {
            x: 0,
            y: 0,
            width: canvas_w,
            height: canvas_h,
        };
    }

    let scale_w = canvas_w as f64 / src_w as f64;
    let scale_h = canvas_h as f64 / src_h as f64;
    let scale = scale_w.min(scale_h);

    let fit_w = align_even_dimension((src_w as f64 * scale).round() as u32, 2).min(canvas_w);
    let fit_h = align_even_dimension((src_h as f64 * scale).round() as u32, 2).min(canvas_h);
    let offset_x = ((canvas_w - fit_w) / 2) & !1;
    let offset_y = ((canvas_h - fit_h) / 2) & !1;

    LetterboxRect {
        x: offset_x,
        y: offset_y,
        width: fit_w,
        height: fit_h,
    }
}

/// 根据画布分辨率与帧率自动决定硬编码率（bps），无需暴露复杂编码参数给用户
pub fn recommended_video_bitrate(width: u32, height: u32, fps: u32) -> u32 {
    let pixels = (width as u64) * (height as u64);
    let base_60fps: u32 = if pixels >= 3840 * 2160 {
        35_000_000 // 4K: 35 Mbps
    } else if pixels >= 2560 * 1440 {
        20_000_000 // 2K: 20 Mbps
    } else if pixels >= 1920 * 1080 {
        12_000_000 // 1080p: 12 Mbps
    } else {
        8_000_000 // 720p 及以下: 8 Mbps
    };
    if fps <= 30 {
        (base_60fps as u64 * 65 / 100) as u32
    } else {
        base_60fps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_even_dimension_alignment() {
        assert_eq!(align_even_dimension(1920, 64), 1920);
        assert_eq!(align_even_dimension(1919, 64), 1918);
        assert_eq!(align_even_dimension(15, 64), 64);
    }

    #[test]
    fn test_letterbox_aspect_ratio_preservation() {
        // 1920x1080 画布中，窗口被拉成竖向 500x1000 (1:2)
        let rect = compute_letterbox_rect(500, 1000, 1920, 1080);
        assert_eq!(rect.height, 1080);
        assert_eq!(rect.width, 540);
        assert_eq!(rect.x, (1920 - 540) / 2);
        assert_eq!(rect.y, 0);
        assert_eq!(rect.width % 2, 0);
        assert_eq!(rect.height % 2, 0);
    }
}

use crate::state::{CaptureTarget, DesktopWindowInfo, DisplayInfo};
use gpui::Window;
use std::path::Path;
use std::process::Command;

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(target_os = "macos")]
pub(crate) use macos::RegionBorder;
#[cfg(target_os = "windows")]
pub(crate) use windows::RegionBorder;
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub(crate) type RegionBorder = ();

// Use the encoder's aligned physical rectangle. Keep the line outside the
// recording where possible, and on the correct display at screen edges.
#[cfg(any(target_os = "windows", target_os = "macos", test))]
fn border_span(start: i32, length: u32, limit: u32, line: i32) -> (i32, i32) {
    let end = (start + length as i32 + line).min(limit as i32);
    ((start - line).max(0), end)
}

pub(crate) fn show_region_border(
    target: &CaptureTarget,
    display: &DisplayInfo,
) -> Option<RegionBorder> {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    if let CaptureTarget::Region {
        display_id,
        x,
        y,
        width,
        height,
    } = *target
        && display_id == display.id
    {
        let line = (2. * display.scale_factor).round().max(1.) as i32;
        let (left, right) = border_span(x, width, display.width, line);
        let (top, bottom) = border_span(y, height, display.height, line);
        if right - left > line * 2 && bottom - top > line * 2 {
            let bounds = gpui::Bounds {
                origin: gpui::point(left, top),
                size: gpui::size(right - left, bottom - top),
            };
            return match RegionBorder::show(display, bounds, line) {
                Ok(border) => Some(border),
                Err(err) => {
                    log::warn!("Failed to show recording border: {err:#}");
                    None
                }
            };
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let _ = (target, display);
    None
}

#[cfg(test)]
#[test]
fn region_border_follows_aligned_pixels_and_stays_on_screen() {
    assert_eq!(border_span(30, 640, 1920, 3), (27, 673));
    assert_eq!(border_span(0, 1920, 1920, 2), (0, 1920));
    assert_eq!(border_span(1900, 64, 1920, 2), (1898, 1920));
}

/// 对右上角悬浮计时胶囊窗口应用系统级强化：
/// 1. 防录屏穿透隐身（Windows `WDA_EXCLUDEFROMCAPTURE` / macOS `NSWindowSharingNone` + `CGWindowID`）
/// 2. 全局置顶 + 点击暂停/停止不抢占用户当前工作窗口焦点
/// 3. 去除系统透明弹窗默认细边框/残余阴影
/// 返回底层原生窗口标识（Windows `HWND` / macOS `CGWindowID`），供采集过滤器二次排除。
pub fn configure_hud_window(window: &Window) -> Option<u64> {
    #[cfg(target_os = "windows")]
    {
        return windows::configure_hud_window(window);
    }
    #[cfg(target_os = "macos")]
    {
        return macos::configure_hud_window(window);
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = window;
        Some(0)
    }
}

/// 对全屏选窗 / 矩形框选透明遮罩窗口应用无阴影置顶属性
pub fn configure_picker_overlay_window(window: &Window) {
    #[cfg(target_os = "windows")]
    windows::configure_picker_overlay_window(window);

    #[cfg(target_os = "macos")]
    macos::configure_picker_overlay_window(window);

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let _ = window;
}

/// 更新任务栏（Windows `ITaskbarList3` 叠加角标）或 Dock（macOS `NSDockTile` 徽标）的录制图标状态
pub fn update_taskbar_recording_indicator(
    launcher_window: Option<&Window>,
    is_recording: bool,
    is_paused: bool,
) {
    #[cfg(target_os = "windows")]
    windows::update_taskbar_recording_indicator(launcher_window, is_recording, is_paused);

    #[cfg(target_os = "macos")]
    macos::update_taskbar_recording_indicator(launcher_window, is_recording, is_paused);

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let _ = (launcher_window, is_recording, is_paused);
}

/// 枚举当前所有连接显示器的物理分辨率与缩放比例
pub fn enumerate_displays(cx: &gpui::App) -> Vec<DisplayInfo> {
    let mut out = Vec::new();
    let primary = cx.primary_display().map(|d| d.id());
    let mut displays = cx.displays();
    displays.sort_by_key(|d| Some(d.id()) != primary);
    for (idx, disp) in displays.iter().enumerate() {
        let bounds = disp.bounds();
        // GPUI bounds 为逻辑像素；结合平台原生 API 获取精确物理像素与原生 Display ID
        let logical_w = f32::from(bounds.size.width).round().max(1.0) as u32;
        let logical_h = f32::from(bounds.size.height).round().max(1.0) as u32;
        let raw_id = u64::from(disp.id());

        #[cfg(target_os = "macos")]
        let (phys_w, phys_h, scale) =
            macos::query_display_physical_metrics(raw_id as u32, logical_w, logical_h);

        #[cfg(target_os = "windows")]
        let (phys_w, phys_h, scale) = windows::query_display_physical_metrics(
            raw_id,
            logical_w,
            logical_h,
        );

        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let (phys_w, phys_h, scale) = (logical_w, logical_h, 1.0f32);

        out.push(DisplayInfo {
            id: raw_id,
            name: if idx == 0 {
                format!("主屏幕 ({phys_w}×{phys_h})")
            } else {
                format!("屏幕 {} ({phys_w}×{phys_h})", idx + 1)
            },
            x: f32::from(bounds.origin.x).round() as i32,
            y: f32::from(bounds.origin.y).round() as i32,
            width: phys_w,
            height: phys_h,
            scale_factor: scale,
            is_primary: idx == 0,
        });
    }

    if out.is_empty() {
        out.push(DisplayInfo {
            id: 0,
            name: "默认显示器 (1920×1080)".into(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
            is_primary: true,
        });
    }
    out
}

/// 按从前到后的 Z 序枚举桌面所有可录制的普通应用窗口（自动排除自身进程窗口、最小化窗口与后台幽灵窗）
pub fn enumerate_desktop_windows() -> Vec<DesktopWindowInfo> {
    #[cfg(target_os = "windows")]
    {
        return windows::enumerate_desktop_windows();
    }
    #[cfg(target_os = "macos")]
    {
        return macos::enumerate_desktop_windows();
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Vec::new()
    }
}

/// 在系统文件管理器（Finder / Explorer）中定位刚保存的视频文件或输出目录
pub fn reveal_in_file_manager(path: &Path) {
    #[cfg(target_os = "macos")]
    {
        if path.is_file() {
            let _ = Command::new("open").arg("-R").arg(path).spawn();
        } else {
            let _ = Command::new("open").arg(path).spawn();
        }
    }
    #[cfg(target_os = "windows")]
    {
        if path.is_file() {
            let _ = Command::new("explorer.exe")
                .arg(format!("/select,{}", path.display()))
                .spawn();
        } else {
            let _ = Command::new("explorer.exe").arg(path).spawn();
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let dir = if path.is_file() {
            path.parent().unwrap_or(path)
        } else {
            path
        };
        let _ = Command::new("xdg-open").arg(dir).spawn();
    }
}

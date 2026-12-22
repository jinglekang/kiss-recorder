use crate::state::DesktopWindowInfo;
use gpui::Window;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSApplication, NSColor, NSStatusWindowLevel, NSView, NSWindow, NSWindowCollectionBehavior,
    NSWindowSharingType,
};
use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFString, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayMode,
    CGWindowListCopyWindowInfo, CGWindowListOption, kCGNullWindowID,
};
use objc2_foundation::NSString;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

fn extract_ns_window(window: &Window) -> Option<Retained<NSWindow>> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::AppKit(appkit) => unsafe {
            let ns_view = appkit.ns_view.as_ptr() as *const NSView;
            if ns_view.is_null() {
                return None;
            }
            (*ns_view).window()
        },
        _ => None,
    }
}

pub(crate) fn configure_launcher_titlebar(window: &Window, background: u32) {
    use objc2_app_kit::{NSAppearance, NSAppearanceCustomization, NSAppearanceNameDarkAqua};

    let Some(ns_window) = extract_ns_window(window) else {
        return;
    };
    let dark = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua });
    ns_window.setAppearance(dark.as_deref());
    let color = gpui::rgb(background);
    ns_window.setBackgroundColor(Some(&NSColor::colorWithSRGBRed_green_blue_alpha(
        color.r.into(),
        color.g.into(),
        color.b.into(),
        1.0,
    )));
    ns_window.setTitlebarAppearsTransparent(true);
}

/// 将右上角悬浮胶囊设为：
/// - `NSWindowSharingType::None` + 返回 `windowNumber`（`CGWindowID`）供 `ScreenCaptureKit` 从采集流彻底剔除
/// - `NSStatusWindowLevel` 全局置顶 + `setHasShadow(false)` 消除透明弹窗默认轮廓阴影
/// - `CanJoinAllSpaces | FullScreenAuxiliary` 跨空间常驻
pub fn configure_hud_window(window: &Window) -> Option<u64> {
    let ns_window = extract_ns_window(window)?;
    ns_window.setSharingType(NSWindowSharingType::None);
    ns_window.setLevel(NSStatusWindowLevel);
    ns_window.setHasShadow(false);
    ns_window.setOpaque(false);
    ns_window.setBackgroundColor(Some(&NSColor::clearColor()));
    ns_window.setMovableByWindowBackground(true);
    ns_window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary,
    );
    let window_id = ns_window.windowNumber();
    Some(window_id.max(0) as u64)
}

pub fn configure_picker_overlay_window(window: &Window) {
    let Some(ns_window) = extract_ns_window(window) else {
        return;
    };
    ns_window.setSharingType(NSWindowSharingType::None);
    ns_window.setLevel(NSStatusWindowLevel);
    ns_window.setHasShadow(false);
    ns_window.setOpaque(false);
    ns_window.setBackgroundColor(Some(&NSColor::clearColor()));
}

/// 在 macOS Dock 图标上同步展示录制状态徽标（`● REC` / `❚❚`）
pub fn update_taskbar_recording_indicator(
    _launcher_window: Option<&Window>,
    is_recording: bool,
    is_paused: bool,
) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let dock_tile = app.dockTile();
    if !is_recording {
        dock_tile.setBadgeLabel(None);
    } else if is_paused {
        let badge = NSString::from_str("❚❚");
        dock_tile.setBadgeLabel(Some(&badge));
    } else {
        let badge = NSString::from_str("● REC");
        dock_tile.setBadgeLabel(Some(&badge));
    }
    dock_tile.display();
}

pub fn query_display_physical_metrics(
    display_id: CGDirectDisplayID,
    fallback_logical_w: u32,
    fallback_logical_h: u32,
) -> (u32, u32, f32) {
    let mode = CGDisplayCopyDisplayMode(display_id);
    let phys_w = CGDisplayMode::pixel_width(mode.as_deref()) as u32;
    let phys_h = CGDisplayMode::pixel_height(mode.as_deref()) as u32;
    let bounds = CGDisplayBounds(display_id);
    let logical_w = (bounds.size.width.round() as u32).max(fallback_logical_w.max(1));

    if phys_w > 0 && phys_h > 0 {
        let scale = (phys_w as f32 / logical_w as f32).max(1.0);
        (phys_w, phys_h, scale)
    } else {
        (fallback_logical_w, fallback_logical_h, 1.0)
    }
}

/// 使用 `CGWindowListCopyWindowInfo` 按从前到后的 Z 序枚举所有屏幕可见普通应用窗口（`kCGWindowLayer == 0`）
pub fn enumerate_desktop_windows() -> Vec<DesktopWindowInfo> {
    let self_pid = std::process::id() as i64;
    let options =
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let Some(info_array): Option<objc2_core_foundation::CFRetained<CFArray>> =
        CGWindowListCopyWindowInfo(options, kCGNullWindowID)
    else {
        return Vec::new();
    };

    let key_layer = CFString::from_static_str("kCGWindowLayer");
    let key_pid = CFString::from_static_str("kCGWindowOwnerPID");
    let key_num = CFString::from_static_str("kCGWindowNumber");
    let key_owner = CFString::from_static_str("kCGWindowOwnerName");
    let key_name = CFString::from_static_str("kCGWindowName");
    let key_bounds = CFString::from_static_str("kCGWindowBounds");

    let mut out = Vec::new();
    let count = info_array.len();

    unsafe {
        for idx in 0..count {
            let raw_ptr = info_array.value_at_index(idx as isize);
            if raw_ptr.is_null() {
                continue;
            }
            let dict = &*(raw_ptr as *const CFDictionary);

            let Some(layer) = cf_dict_get_i64(dict, &key_layer) else {
                continue;
            };
            if layer != 0 {
                continue;
            }

            let Some(owner_pid) = cf_dict_get_i64(dict, &key_pid) else {
                continue;
            };
            if owner_pid == self_pid {
                continue;
            }

            let Some(window_id) = cf_dict_get_i64(dict, &key_num) else {
                continue;
            };
            if window_id <= 0 {
                continue;
            }

            let Some(rect) = cf_dict_get_cgrect(dict, &key_bounds) else {
                continue;
            };
            let w = rect.size.width.round() as i32;
            let h = rect.size.height.round() as i32;
            if w < 64 || h < 64 {
                continue;
            }

            let app_name = cf_dict_get_string(dict, &key_owner).unwrap_or_default();
            let win_title = cf_dict_get_string(dict, &key_name).unwrap_or_default();
            let display_title = if win_title.is_empty() {
                app_name.clone()
            } else if app_name.is_empty() {
                win_title
            } else {
                format!("{app_name} — {win_title}")
            };

            if display_title.trim().is_empty() {
                continue;
            }

            out.push(DesktopWindowInfo {
                id: window_id as u64,
                title: display_title,
                app_name,
                x: rect.origin.x.round() as i32,
                y: rect.origin.y.round() as i32,
                width: w as u32,
                height: h as u32,
            });
        }
    }
    out
}

unsafe fn cf_dict_get_i64(dict: &CFDictionary, key: &CFString) -> Option<i64> {
    unsafe {
        let mut val_ptr: *const core::ffi::c_void = core::ptr::null();
        if !dict.value_if_present(
            key as *const CFString as *const core::ffi::c_void,
            &mut val_ptr,
        ) || val_ptr.is_null()
        {
            return None;
        }
        let num = &*(val_ptr as *const CFNumber);
        num.as_i64()
    }
}

unsafe fn cf_dict_get_string(dict: &CFDictionary, key: &CFString) -> Option<String> {
    unsafe {
        let mut val_ptr: *const core::ffi::c_void = core::ptr::null();
        if !dict.value_if_present(
            key as *const CFString as *const core::ffi::c_void,
            &mut val_ptr,
        ) || val_ptr.is_null()
        {
            return None;
        }
        let cf_str = &*(val_ptr as *const CFString);
        Some(cf_str.to_string())
    }
}

unsafe fn cf_dict_get_cgrect(dict: &CFDictionary, key: &CFString) -> Option<CGRect> {
    unsafe {
        let mut val_ptr: *const core::ffi::c_void = core::ptr::null();
        if !dict.value_if_present(
            key as *const CFString as *const core::ffi::c_void,
            &mut val_ptr,
        ) || val_ptr.is_null()
        {
            return None;
        }
        let bounds_dict = &*(val_ptr as *const CFDictionary);
        let kx = CFString::from_static_str("X");
        let ky = CFString::from_static_str("Y");
        let kw = CFString::from_static_str("Width");
        let kh = CFString::from_static_str("Height");

        let x = cf_dict_get_f64(bounds_dict, &kx)?;
        let y = cf_dict_get_f64(bounds_dict, &ky)?;
        let w = cf_dict_get_f64(bounds_dict, &kw)?;
        let h = cf_dict_get_f64(bounds_dict, &kh)?;

        Some(CGRect {
            origin: CGPoint { x, y },
            size: CGSize {
                width: w,
                height: h,
            },
        })
    }
}

unsafe fn cf_dict_get_f64(dict: &CFDictionary, key: &CFString) -> Option<f64> {
    unsafe {
        let mut val_ptr: *const core::ffi::c_void = core::ptr::null();
        if !dict.value_if_present(
            key as *const CFString as *const core::ffi::c_void,
            &mut val_ptr,
        ) || val_ptr.is_null()
        {
            return None;
        }
        let num = &*(val_ptr as *const CFNumber);
        num.as_f64()
    }
}

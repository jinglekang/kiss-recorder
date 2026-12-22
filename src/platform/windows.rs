use crate::state::DesktopWindowInfo;
use gpui::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::ffi::c_void;
use std::mem::size_of;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMNCRENDERINGPOLICY, DWMNCRP_DISABLED, DWMWA_CLOAKED,
    DWMWA_NCRENDERING_POLICY, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
    DwmGetWindowAttribute, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    DeleteObject, GetDC, GetMonitorInfoW, HMONITOR, MONITORINFO,
    ReleaseDC,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance,
};
use windows::Win32::UI::Shell::{
    ITaskbarList3, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_PAUSED, TaskbarList,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DestroyIcon, EnumWindows, GWL_EXSTYLE, GetWindowDisplayAffinity,
    GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, HICON, HWND_TOPMOST, ICONINFO, IsIconic, IsWindowVisible,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowDisplayAffinity,
    SetWindowLongPtrW, SetWindowPos, WDA_EXCLUDEFROMCAPTURE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST,
};
use windows_core::{BOOL, PCWSTR};

pub fn extract_hwnd(window: &Window) -> Option<HWND> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(HWND(win32.hwnd.get() as *mut c_void)),
        _ => None,
    }
}

/// 将右上角悬浮胶囊设为：
/// - `WDA_EXCLUDEFROMCAPTURE` (0x11)：所有屏幕捕获与录屏画面直接穿透，绝不录进悬浮图标
/// - `HWND_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`：全局置顶、不在 Alt+Tab 产生冗余项、点击暂停/停止不抢当前软件焦点
pub fn configure_hud_window(window: &Window) -> Option<u64> {
    let hwnd = extract_hwnd(window)?;
    unsafe {
        // 1. 核心防录屏穿透隐身（Win10 2004+ / Win11 原生 DWM 合成排除）
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let mut current_affinity = 0u32;
        let _ = GetWindowDisplayAffinity(hwnd, &mut current_affinity);

        // 2. 注入不抢焦点与工具悬浮窗扩展样式
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let new_ex_style = ex_style
            | (WS_EX_TOPMOST.0 as isize)
            | (WS_EX_TOOLWINDOW.0 as isize)
            | (WS_EX_NOACTIVATE.0 as isize);
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex_style);

        // 3. 仅由 GPUI 绘制胶囊圆角，避免 DWM 给整个透明窗口再画一层外框和阴影。
        let policy = DWMNCRP_DISABLED;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_NCRENDERING_POLICY,
            (&policy as *const DWMNCRENDERINGPOLICY).cast(),
            size_of::<DWMNCRENDERINGPOLICY>() as u32,
        );
        let corner_pref = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner_pref as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );

        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
    Some(hwnd.0 as usize as u64)
}

pub fn configure_picker_overlay_window(window: &Window) {
    let Some(hwnd) = extract_hwnd(window) else {
        return;
    };
    unsafe {
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED,
        );
    }
}

/// A hollow native window needs no per-frame updates or full-screen GPUI surface.
pub(crate) struct RegionBorder(HWND);

impl RegionBorder {
    pub(super) fn show(
        display: &crate::state::DisplayInfo,
        bounds: gpui::Bounds<i32>,
        line: i32,
    ) -> anyhow::Result<Self> {
        use std::sync::OnceLock;
        use windows::Win32::Foundation::{COLORREF, HINSTANCE, LRESULT, WPARAM};
        use windows::Win32::Graphics::Gdi::{
            COMPLEXREGION, CombineRgn, CreateRectRgn, CreateSolidBrush, RGN_DIFF, SetWindowRgn,
        };
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, LWA_ALPHA, RegisterClassW, SW_SHOWNOACTIVATE,
            SetLayeredWindowAttributes, ShowWindow, WM_CLOSE, WNDCLASSW, WS_EX_LAYERED,
            WS_EX_TRANSPARENT, WS_POPUP,
        };
        use windows_core::w;

        const CLASS: PCWSTR = w!("KissRecorderRegionBorder");
        static REGISTERED: OnceLock<bool> = OnceLock::new();
        unsafe extern "system" fn border_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            // Only the HUD owns and closes this non-interactive window.
            if msg == WM_CLOSE {
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None)?.0);
            let registered = REGISTERED.get_or_init(|| {
                let brush = CreateSolidBrush(COLORREF(0x4444ef));
                if brush.is_invalid() {
                    return false;
                }
                let class = WNDCLASSW {
                    hInstance: instance,
                    lpszClassName: CLASS,
                    lpfnWndProc: Some(border_proc),
                    hbrBackground: brush,
                    ..Default::default()
                };
                if RegisterClassW(&class) == 0 {
                    let _ = DeleteObject(brush.into());
                    return false;
                }
                true
            });
            anyhow::ensure!(*registered, "Could not register the border window class");
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            GetMonitorInfoW(HMONITOR(display.id as *mut c_void), &mut info).ok()?;
            let (w, h) = (bounds.size.width, bounds.size.height);
            let border = Self(CreateWindowExW(
                WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST
                    | WS_EX_LAYERED
                    | WS_EX_TRANSPARENT,
                CLASS,
                PCWSTR::null(),
                WS_POPUP,
                info.rcMonitor.left + bounds.origin.x,
                info.rcMonitor.top + bounds.origin.y,
                w,
                h,
                None,
                None,
                Some(instance),
                None,
            )?);
            SetLayeredWindowAttributes(border.0, COLORREF::default(), 255, LWA_ALPHA)?;
            SetWindowDisplayAffinity(border.0, WDA_EXCLUDEFROMCAPTURE)?;

            let outer = CreateRectRgn(0, 0, w, h);
            let inner = CreateRectRgn(line, line, w - line, h - line);
            let hollow = CombineRgn(Some(outer), Some(outer), Some(inner), RGN_DIFF);
            let _ = DeleteObject(inner.into());
            // SetWindowRgn takes ownership on success only.
            if hollow != COMPLEXREGION || SetWindowRgn(border.0, Some(outer), false) == 0 {
                let _ = DeleteObject(outer.into());
                anyhow::bail!("Could not apply the recording border");
            }
            let _ = ShowWindow(border.0, SW_SHOWNOACTIVATE);
            Ok(border)
        }
    }
}

impl Drop for RegionBorder {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0);
        }
    }
}

pub fn set_launcher_excluded(window: &Window, excluded: bool) {
    use windows::Win32::UI::WindowsAndMessaging::WDA_NONE;
    let affinity = if excluded { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
    if let Some(hwnd) = extract_hwnd(window)
        && let Err(err) = unsafe { SetWindowDisplayAffinity(hwnd, affinity) }
    {
        log::warn!("Failed to change launcher capture affinity: {err}");
    }
}

/// 在 Windows 任务栏图标右下角叠加醒目红色录制圆点（暂停时为琥珀黄，空闲时清除）
pub fn update_taskbar_recording_indicator(
    launcher_window: Option<&Window>,
    is_recording: bool,
    is_paused: bool,
) {
    let Some(win) = launcher_window else {
        return;
    };
    let Some(hwnd) = extract_hwnd(win) else {
        return;
    };

    unsafe {
        // GPUI initializes OLE on the UI thread.
        let Ok(taskbar): windows_core::Result<ITaskbarList3> =
            CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)
        else {
            return;
        };
        if taskbar.HrInit().is_err() {
            return;
        }

        if !is_recording {
            let _ = taskbar.SetOverlayIcon(hwnd, HICON::default(), PCWSTR::null());
            let _ = taskbar.SetProgressState(hwnd, TBPF_NOPROGRESS);
            return;
        }

        let color_bgra = if is_paused {
            [0x18, 0xA8, 0xF5, 0xFF] // 琥珀黄 BGRA
        } else {
            [0x3B, 0x3B, 0xEF, 0xFF] // 录制红 BGRA
        };

        if let Some(hicon) = create_badge_hicon(16, color_bgra) {
            let _ = taskbar.SetOverlayIcon(hwnd, hicon, PCWSTR::null());
            let _ = DestroyIcon(hicon);
        }
        let state = if is_paused {
            TBPF_PAUSED
        } else {
            TBPF_INDETERMINATE
        };
        let _ = taskbar.SetProgressState(hwnd, state);
    }
}

unsafe fn create_badge_hicon(dim: i32, bgra: [u8; 4]) -> Option<HICON> {
    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: dim,
                biHeight: -dim, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut c_void = std::ptr::null_mut();
        let hdc = GetDC(None);
        let Ok(hbm_color) = CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
        else {
            let _ = ReleaseDC(None, hdc);
            return None;
        };
        let _ = ReleaseDC(None, hdc);

        if bits.is_null() {
            let _ = DeleteObject(hbm_color.into());
            return None;
        }

        let pixels = std::slice::from_raw_parts_mut(bits as *mut u8, (dim * dim * 4) as usize);
        let center = (dim as f32 - 1.0) * 0.5;
        let radius = dim as f32 * 0.42;

        for y in 0..dim {
            for x in 0..dim {
                let dx = x as f32 - center;
                let dy = y as f32 - center;
                let dist = (dx * dx + dy * dy).sqrt();
                let idx = ((y * dim + x) * 4) as usize;
                if dist <= radius {
                    pixels[idx..idx + 4].copy_from_slice(&bgra);
                } else if dist <= radius + 1.0 {
                    // 白色抗锯齿描边增强任务栏辨识度
                    pixels[idx..idx + 4].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xCC]);
                } else {
                    pixels[idx..idx + 4].fill(0);
                }
            }
        }

        let hbm_mask = CreateBitmap(dim, dim, 1, 1, None);
        let icon_info = ICONINFO {
            fIcon: BOOL(1),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let icon = CreateIconIndirect(&icon_info).ok();
        let _ = DeleteObject(hbm_mask.into());
        let _ = DeleteObject(hbm_color.into());
        icon
    }
}

pub fn query_display_physical_metrics(
    display_id: u64,
    fallback_w: u32,
    fallback_h: u32,
) -> (u32, u32, f32) {
    unsafe {
        let hmon = HMONITOR(display_id as *mut c_void);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            let phys_w = (info.rcMonitor.right - info.rcMonitor.left).max(1) as u32;
            let phys_h = (info.rcMonitor.bottom - info.rcMonitor.top).max(1) as u32;
            use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
            let (mut x, mut y) = (0, 0);
            let scale = if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut x, &mut y).is_ok() && x > 0 {
                x as f32 / 96.0
            } else {
                phys_w as f32 / fallback_w.max(1) as f32
            };
            return (phys_w, phys_h, scale);
        }
    }
    (fallback_w, fallback_h, 1.0)
}

/// 按 Z 序枚举所有可见且未挂起（非 DWM Cloaked）的桌面应用窗口
pub fn enumerate_desktop_windows() -> Vec<DesktopWindowInfo> {
    struct EnumCtx {
        self_pid: u32,
        list: Vec<DesktopWindowInfo>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            let ctx = &mut *(lparam.0 as *mut EnumCtx);

            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                return BOOL(1);
            }

            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == ctx.self_pid {
                return BOOL(1);
            }

            // 排除 Win10/11 UWP 后台隐藏窗口（Cloaked Windows）
            let mut cloaked: u32 = 0;
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                &mut cloaked as *mut _ as *mut c_void,
                size_of::<u32>() as u32,
            )
            .is_ok()
                && cloaked != 0
            {
                return BOOL(1);
            }

            let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
                return BOOL(1);
            }

            let text_len = GetWindowTextLengthW(hwnd);
            if text_len <= 0 {
                return BOOL(1);
            }

            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_err() {
                return BOOL(1);
            }
            let w = rect.right - rect.left;
            let h = rect.bottom - rect.top;
            if w < 64 || h < 64 {
                return BOOL(1);
            }

            let mut buf = vec![0u16; (text_len + 1) as usize];
            let actual = GetWindowTextW(hwnd, &mut buf);
            let title = String::from_utf16_lossy(&buf[..actual.max(0) as usize])
                .trim()
                .to_string();
            if title.is_empty() {
                return BOOL(1);
            }

            ctx.list.push(DesktopWindowInfo {
                id: hwnd.0 as usize as u64,
                app_name: String::new(),
                title,
                x: rect.left,
                y: rect.top,
                width: w as u32,
                height: h as u32,
            });

            BOOL(1)
        }
    }

    let mut ctx = EnumCtx {
        self_pid: std::process::id(),
        list: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut EnumCtx as isize));
    }
    ctx.list
}

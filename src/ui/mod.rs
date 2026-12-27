pub mod hud;
pub mod launcher;
pub mod picker;

use crate::capture::{mic, start_recording_session};
use crate::config::{CaptureScope, generate_output_filepath};
use crate::platform;
#[cfg(target_os = "macos")]
use crate::platform::macos::Permission;
use crate::state::{
    AppState, CaptureEnd, CaptureTarget, ExternalCommand, RecordSessionConfig, RecorderPhase,
};
use crate::tray::SystemTrayManager;
use crossbeam_channel::Sender;
use gpui::{
    App, Bounds, Entity, TitlebarOptions, WindowBackgroundAppearance, WindowBounds, WindowKind,
    WindowOptions, point, prelude::*, px, size,
};
use std::rc::Rc;

pub const LAUNCHER_WIDTH: f32 = 344.0;
pub const LAUNCHER_HEIGHT_COLLAPSED: f32 = 252.0;
pub const LAUNCHER_HEIGHT_EXPANDED: f32 = 440.0;

pub const HUD_WINDOW_WIDTH: f32 = 208.0;
pub const HUD_WINDOW_HEIGHT: f32 = 46.0;

/// 应用级窗口与录制会话编排器
#[derive(Clone)]
pub struct AppCoordinator {
    pub state: Entity<AppState>,
    pub cmd_tx: Sender<ExternalCommand>,
    pub tray: Option<Rc<SystemTrayManager>>,
}

impl AppCoordinator {
    pub fn open_launcher(&self, cx: &mut App) {
        self.open_launcher_task(cx).detach_and_log_err(cx);
    }

    fn open_launcher_task(&self, cx: &mut App) -> gpui::Task<anyhow::Result<gpui::AnyWindowHandle>> {
        let existing = self.state.read(cx).launcher_window;
        if let Some(handle) = existing.filter(|h| cx.windows().contains(h)) {
            cx.defer(move |cx| {
                if let Err(err) = handle.update(cx, |_, window, _| {
                    #[cfg(target_os = "windows")]
                    platform::windows::set_launcher_excluded(window, false);
                    window.activate_window();
                }) {
                    log::warn!("Failed to restore launcher: {err:#}");
                }
            });
            return gpui::Task::ready(Ok(handle));
        }

        // 初始高度仅用于打开窗口时居中，布局后由 LauncherView 按内容调整。
        let is_expanded = self.state.read(cx).advanced_open;
        let h = if is_expanded {
            LAUNCHER_HEIGHT_EXPANDED
        } else {
            LAUNCHER_HEIGHT_COLLAPSED
        };
        #[cfg(target_os = "windows")]
        let h = h + launcher::TITLEBAR_HEIGHT;
        let bounds = Bounds::centered(None, size(px(LAUNCHER_WIDTH), px(h)), cx);
        let coord = self.clone();
        let state_for_win = self.state.clone();
        let handle_slot = Rc::new(std::cell::Cell::new(None));
        let created_handle = handle_slot.clone();

        let open_task = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(launcher::TITLE.into()),
                    appears_transparent: cfg!(target_os = "windows"),
                    ..Default::default()
                }),
                is_resizable: false,
                ..Default::default()
            },
            move |window, cx| {
                #[cfg(target_os = "macos")]
                platform::macos::configure_launcher_titlebar(window, launcher::BACKGROUND);
                let handle = window.window_handle();
                created_handle.set(Some(handle));
                state_for_win.update(cx, |st, _| {
                    st.launcher_window = Some(handle);
                });
                #[cfg(target_os = "macos")]
                {
                    let state = state_for_win.clone();
                    window.on_window_should_close(cx, move |_, cx| {
                        state.update(cx, |st, cx| {
                            st.authorization.close_launcher(handle);
                            if st.launcher_window == Some(handle) {
                                st.launcher_window = None;
                            }
                            cx.notify();
                        });
                        true
                    });
                }
                #[cfg(not(target_os = "macos"))]
                {
                    let on_close = coord.clone();
                    window.on_window_should_close(cx, move |_, cx| {
                        on_close.handle_external_command(ExternalCommand::QuitApp, cx);
                        true
                    });
                }
                cx.new(|_| launcher::LauncherView::new(coord))
            },
        );
        cx.spawn(async move |_| {
            open_task.await?;
            handle_slot
                .get()
                .ok_or_else(|| anyhow::anyhow!("主面板未返回窗口句柄"))
        })
    }

    fn hide_launcher(&self, cx: &mut App) {
        // Keep the taskbar button (and its recording badge) alive on Windows.
        #[cfg(target_os = "windows")]
        if let Some(handle) = self.state.read(cx).launcher_window {
            cx.defer(move |cx| {
                if let Err(err) = handle.update(cx, |_, window, _| {
                    platform::windows::set_launcher_excluded(window, true);
                    window.minimize_window();
                }) {
                    log::warn!("Failed to minimize launcher: {err:#}");
                }
            });
        }
        #[cfg(not(target_os = "windows"))]
        Self::remove_window(self.state.update(cx, |st, _| st.launcher_window.take()), cx);
    }

    fn remove_window(handle: Option<gpui::AnyWindowHandle>, cx: &mut App) {
        // The current window is borrowed until its event handler returns.
        if let Some(handle) = handle {
            #[cfg(target_os = "macos")]
            platform::macos::remove_window(handle, cx);
            #[cfg(not(target_os = "macos"))]
            cx.defer(move |cx| {
                if let Err(err) = handle.update(cx, |_, window, _| window.remove_window()) {
                    log::warn!("Failed to close recorder window: {err:#}");
                }
            });
        }
    }

    fn close_picker(&self, cx: &mut App) {
        Self::remove_window(self.state.update(cx, |st, _| st.picker_window.take()), cx);
    }

    fn close_hud(&self, cx: &mut App) {
        Self::remove_window(self.state.update(cx, |st, _| st.hud_window.take()), cx);
    }

    /// 刷新系统音频与麦克风设备列表（展开高级设置时实时调用）
    pub fn refresh_devices(&self, cx: &mut App) {
        let sys_devs = mic::enumerate_system_output_devices();
        let mic_devs = mic::enumerate_mic_devices();
        let displays = platform::enumerate_displays(cx);
        self.state.update(cx, |st, cx| {
            st.system_audio_devices = sys_devs;
            st.mic_devices = mic_devs;
            if !displays.is_empty() {
                let selected = st.current_display().map(|d| d.id);
                st.prefs.selected_display_index = displays
                    .iter()
                    .position(|d| Some(d.id) == selected)
                    .unwrap_or(0);
                st.displays = displays;
            }
            cx.notify();
        });
    }

    fn set_microphone(&self, enabled: bool, cx: &mut App) {
        self.state.update(cx, |st, cx| {
            st.prefs.record_mic = enabled;
            let _ = st.prefs.save();
            cx.notify();
        });
    }

    fn toggle_microphone(&self, cx: &mut App) {
        let st = self.state.read(cx);
        if st.phase != RecorderPhase::Idle {
            return;
        }
        let enable = !st.prefs.record_mic;
        #[cfg(target_os = "macos")]
        if enable && !Permission::Microphone.is_granted() {
            self.request_permission(Permission::Microphone, cx);
            return;
        }
        self.set_microphone(enable, cx);
    }

    #[cfg(target_os = "macos")]
    fn request_permission(&self, permission: Permission, cx: &mut App) {
        let Some(request) = self.state.update(cx, |st, cx| {
            let request = st.authorization.begin(&mut st.phase, permission);
            cx.notify();
            request
        }) else {
            return;
        };
        // 从托盘发起时，用户可能已关闭主面板。
        // 等待创建完成，绑定这一次窗口；不能在授权返回时读取替代窗口。
        let open_task = self.open_launcher_task(cx);
        let coord = self.clone();
        cx.spawn(async move |cx| {
            let launcher = match open_task.await {
                Ok(handle) => handle,
                Err(err) => {
                    cx.update(|cx| {
                        coord.state.update(cx, |st, cx| {
                            st.authorization.finish(
                                request, &mut st.phase, false, None, false,
                            );
                            st.error_message = Some(format!("无法打开授权面板: {err:#}"));
                            cx.notify();
                        });
                    });
                    return;
                }
            };
            let bound = cx.update(|cx| {
                let live = cx.windows().contains(&launcher);
                coord.state.update(cx, |st, _| {
                    live
                        && st.launcher_window == Some(launcher)
                        && st.authorization.bind_launcher(request, launcher)
                })
            });
            let granted = if bound {
                permission.request(cx).await && permission.is_granted()
            } else {
                false
            };
            let launcher = cx.update(|cx| {
                let st = coord.state.read(cx);
                st.authorization.launcher(
                    request,
                    st.phase,
                    st.launcher_window,
                    cx.windows().contains(&launcher),
                )
            });
            if !granted && let Some(handle) = launcher {
                permission.show_settings_prompt(handle, cx).await;
            }
            cx.update(|cx| {
                let live = launcher.is_some_and(|h| cx.windows().contains(&h));
                let action = coord.state.update(cx, |st, cx| {
                    let action = st.authorization.finish(
                        request, &mut st.phase, granted, st.launcher_window, live,
                    );
                    cx.notify();
                    action
                });
                match action {
                    Some(Permission::Screen) => coord.start_record_flow(cx),
                    Some(Permission::Microphone) => coord.set_microphone(true, cx),
                    None => {}
                }
            });
        })
        .detach();
    }

    /// 按钮、快捷键和托盘共用授权入口，在隐藏主面板和打开选区前检查。
    pub fn trigger_record_flow(&self, cx: &mut App) {
        if self.state.read(cx).phase != RecorderPhase::Idle {
            return;
        }
        #[cfg(target_os = "macos")]
        if !Permission::Screen.is_granted() {
            self.request_permission(Permission::Screen, cx);
            return;
        }
        self.start_record_flow(cx);
    }

    fn start_record_flow(&self, cx: &mut App) {
        #[cfg(target_os = "macos")]
        if self.state.read(cx).prefs.record_mic && !Permission::Microphone.is_granted() {
            self.set_microphone(false, cx);
            self.state.update(cx, |st, cx| {
                st.error_message = Some("麦克风权限已失效，请重新开启麦克风或直接录制。".into());
                cx.notify();
            });
            self.open_launcher(cx);
            return;
        }
        let st = self.state.read(cx);
        let (scope, disp_opt) = (st.prefs.scope, st.current_display().cloned());
        self.state.update(cx, |st, _| {
            st.error_message = None;
            st.status_message = None;
        });

        self.hide_launcher(cx);
        match scope {
            CaptureScope::FullScreen => {
                let disp = disp_opt.unwrap_or(crate::state::DisplayInfo {
                    id: 0,
                    name: "主屏幕".into(),
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                    scale_factor: 1.0,
                    is_primary: true,
                });
                let target = CaptureTarget::Display {
                    display_id: disp.id,
                    width: disp.width,
                    height: disp.height,
                };
                self.begin_recording(target, cx);
            }
            CaptureScope::Window => {
                let windows = platform::enumerate_desktop_windows();
                self.state.update(cx, |st, cx| {
                    st.candidate_windows = windows;
                    st.phase = RecorderPhase::PickingWindow;
                    cx.notify();
                });
                self.open_picker_overlay(cx);
            }
            CaptureScope::Region => {
                self.state.update(cx, |st, cx| {
                    st.phase = RecorderPhase::PickingRegion;
                    cx.notify();
                });
                self.open_picker_overlay(cx);
            }
        }
    }

    pub fn cancel_picking(&self, cx: &mut App) {
        if !matches!(
            self.state.read(cx).phase,
            RecorderPhase::PickingWindow | RecorderPhase::PickingRegion
        ) {
            return;
        }
        self.close_picker(cx);
        self.state.update(cx, |st, cx| {
            st.phase = RecorderPhase::Idle;
            cx.notify();
        });
        self.open_launcher(cx);
    }

    fn selected_screen(&self, cx: &App) -> Option<Rc<dyn gpui::PlatformDisplay>> {
        let id = self.state.read(cx).current_display()?.id;
        cx.displays().into_iter().find(|d| u64::from(d.id()) == id)
    }

    fn open_picker_overlay(&self, cx: &mut App) {
        let Some(screen) = self.selected_screen(cx) else {
            self.cancel_picking(cx);
            return;
        };

        let bounds = screen.bounds();
        let display_id = screen.id();
        let coord = self.clone();
        let coord_err = self.clone();
        let state_for_win = self.state.clone();

        let open_task = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                display_id: Some(display_id),
                titlebar: None,
                window_background: WindowBackgroundAppearance::Transparent,
                focus: true,
                show: true,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                ..Default::default()
            },
            move |window, cx| {
                let st = state_for_win.read(cx);
                if !matches!(
                    st.phase,
                    RecorderPhase::PickingWindow | RecorderPhase::PickingRegion
                ) || st.picker_window.is_some()
                {
                    Self::remove_window(Some(window.window_handle()), cx);
                    return cx.new(|cx| picker::PickerOverlayView::new(coord, window, cx));
                }
                platform::configure_picker_overlay_window(window);
                let cancel = coord.clone();
                window.on_window_should_close(cx, move |_, cx| {
                    cancel.cancel_picking(cx);
                    false
                });
                let handle = window.window_handle();
                state_for_win.update(cx, |st, _| {
                    st.picker_window = Some(handle);
                });
                cx.new(|cx| picker::PickerOverlayView::new(coord, window, cx))
            },
        );

        cx.spawn(async move |cx| {
            if let Err(err) = open_task.await {
                cx.update(|cx| {
                    if !matches!(
                        coord_err.state.read(cx).phase,
                        RecorderPhase::PickingWindow | RecorderPhase::PickingRegion
                    ) {
                        return;
                    }
                    coord_err.state.update(cx, |st, cx| {
                        st.phase = RecorderPhase::Idle;
                        st.error_message = Some(format!("无法打开选区遮罩层: {err:#}"));
                        cx.notify();
                    });
                    coord_err.open_launcher(cx);
                });
            }
        })
        .detach();
    }

    /// 正式启动底层采集 + 硬件编码会话：先等待右上角防录屏悬浮胶囊创建完毕拿到原生窗口 ID，再启动采集流彻底剔除它
    pub fn begin_recording(&self, target: CaptureTarget, cx: &mut App) {
        if !self.state.read(cx).phase.can_begin_recording() {
            return;
        }
        let generation = self.state.update(cx, |st, _| {
            st.phase = RecorderPhase::Starting;
            st.recording_start_generation = st
                .recording_start_generation
                .checked_add(1)
                .expect("recording start generation exhausted");
            st.recording_start_generation
        });
        self.close_picker(cx);

        let screen_opt = self.selected_screen(cx);

        let hud_size = size(px(HUD_WINDOW_WIDTH), px(HUD_WINDOW_HEIGHT));
        let (display_id_opt, bounds) = if let Some(screen) = screen_opt {
            let sb = screen.bounds();
            let origin = point(sb.right() - hud_size.width - px(24.0), sb.top() + px(36.0));
            (
                Some(screen.id()),
                Bounds {
                    origin,
                    size: hud_size,
                },
            )
        } else {
            (None, Bounds::centered(None, hud_size, cx))
        };

        let id_slot = std::rc::Rc::new(std::cell::Cell::new(0u64));
        let id_slot_cb = id_slot.clone();
        let border = self
            .state
            .read(cx)
            .current_display()
            .and_then(|display| platform::show_region_border(&target, display));
        #[cfg(target_os = "macos")]
        let border_id = border.as_ref().map_or(0, platform::RegionBorder::window_id);
        #[cfg(not(target_os = "macos"))]
        let border_id = 0;
        let coord_hud = self.clone();
        let state_for_hud = self.state.clone();
        let hud_handle = Rc::new(std::cell::Cell::new(None));
        let created_hud = hud_handle.clone();

        let hud_task = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                display_id: display_id_opt,
                titlebar: None,
                window_background: WindowBackgroundAppearance::Transparent,
                focus: false, // 不抢夺用户当前正在录制/操作的目标窗口焦点
                show: true,
                kind: WindowKind::PopUp,
                is_movable: true,
                is_resizable: false,
                ..Default::default()
            },
            move |window, cx| {
                let st = state_for_hud.read(cx);
                if !crate::state::is_current_start(
                    st.phase, generation, st.recording_start_generation,
                ) {
                    Self::remove_window(Some(window.window_handle()), cx);
                    return cx.new(|cx| hud::HudView::new(coord_hud, border, cx));
                }
                if let Some(native_id) = platform::configure_hud_window(window) {
                    id_slot_cb.set(native_id);
                }
                let handle = window.window_handle();
                created_hud.set(Some(handle));
                state_for_hud.update(cx, |st, _| {
                    st.hud_window = Some(handle);
                });
                let stop = coord_hud.clone();
                window.on_window_should_close(cx, move |_, cx| {
                    let st = stop.state.read(cx);
                    if st.recording_start_generation != generation || st.hud_window != Some(handle) {
                        return true;
                    }
                    stop.stop_recording(None, cx);
                    false
                });
                cx.new(|cx| hud::HudView::new(coord_hud, border, cx))
            },
        );

        let coord = self.clone();
        cx.spawn(async move |cx| {
            if let Err(err) = hud_task.await {
                cx.update(|cx| {
                    let st = coord.state.read(cx);
                    if !crate::state::is_current_start(
                        st.phase, generation, st.recording_start_generation,
                    ) {
                        return;
                    }
                    coord.state.update(cx, |st, cx| {
                        st.phase = RecorderPhase::Idle;
                        st.error_message = Some(format!("无法打开录制控制条: {err:#}"));
                        cx.notify();
                    });
                    coord.open_launcher(cx);
                });
                return;
            }
            cx.update(|cx| {
                coord.start_session_after_hud_ready(
                    target, [id_slot.get(), border_id], generation, hud_handle.get(), cx,
                );
            });
        })
        .detach();
    }

    fn start_session_after_hud_ready(
        &self,
        target: CaptureTarget,
        excluded_window_ids: [u64; 2],
        generation: u64,
        expected_hud: Option<gpui::AnyWindowHandle>,
        cx: &mut App,
    ) {
        let st = self.state.read(cx);
        if !crate::state::is_current_start(st.phase, generation, st.recording_start_generation) {
            return;
        }
        let live = expected_hud.is_some_and(|h| cx.windows().contains(&h));
        if !crate::state::can_start_session(st.phase, expected_hud, st.hud_window, live) {
            // Do not disturb a successor that owns another HUD.
            if st.phase == RecorderPhase::Starting && st.hud_window == expected_hud {
                self.stop_recording(None, cx);
            }
            return;
        }
        let session_cfg_res: anyhow::Result<RecordSessionConfig> = {
            let st = self.state.read(cx);
            st.prefs.ensure_output_dir().map(|dir| {
                let output_path = generate_output_filepath(&dir);
                RecordSessionConfig {
                    target,
                    record_system_audio: st.prefs.record_system_audio,
                    record_mic: st.prefs.record_mic,
                    system_audio_device_id: st.prefs.system_audio_device_id.clone(),
                    mic_device_id: st.prefs.mic_device_id.clone(),
                    fps: st.prefs.fps,
                    output_path,
                    excluded_window_ids,
                }
            })
        };

        let session_cfg = match session_cfg_res {
            Ok(c) => c,
            Err(err) => {
                self.close_hud(cx);
                self.state.update(cx, |st, cx| {
                    st.phase = RecorderPhase::Idle;
                    st.error_message = Some(format!("准备输出目录失败: {err:#}"));
                    cx.notify();
                });
                self.open_launcher(cx);
                return;
            }
        };

        match start_recording_session(session_cfg, self.cmd_tx.clone()) {
            Ok(controller) => {
                let clock = controller.clock();
                self.sync_taskbar_and_tray(RecorderPhase::Recording, cx);

                self.state.update(cx, |st, cx| {
                    st.phase = RecorderPhase::Recording;
                    st.active_clock = Some(clock);
                    st.active_controller = Some(controller);
                    cx.notify();
                });
            }
            Err(err) => {
                self.close_hud(cx);
                self.sync_taskbar_and_tray(RecorderPhase::Idle, cx);
                self.state.update(cx, |st, cx| {
                    st.phase = RecorderPhase::Idle;
                    st.error_message = Some(format!("启动录制失败: {err:#}"));
                    cx.notify();
                });
                self.open_launcher(cx);
            }
        }
    }

    pub fn toggle_pause_resume(&self, cx: &mut App) {
        let mut next_phase = None;
        self.state.update(cx, |st, cx| {
            let Some(ref mut ctrl) = st.active_controller else {
                return;
            };
            match st.phase {
                RecorderPhase::Recording => {
                    if ctrl.pause().is_ok() {
                        st.phase = RecorderPhase::Paused;
                        next_phase = Some(RecorderPhase::Paused);
                    }
                }
                RecorderPhase::Paused => {
                    if ctrl.resume().is_ok() {
                        st.phase = RecorderPhase::Recording;
                        next_phase = Some(RecorderPhase::Recording);
                    }
                }
                _ => {}
            }
            cx.notify();
        });

        if let Some(p) = next_phase {
            self.sync_taskbar_and_tray(p, cx);
        }
    }

    pub fn stop_recording(&self, reason: Option<CaptureEnd>, cx: &mut App) {
        let cancelled_start = self.state.update(cx, |st, cx| {
            let cancelled = st.phase.cancel_start();
            if cancelled {
                cx.notify();
            }
            cancelled
        });
        if cancelled_start {
            self.close_hud(cx);
            self.open_launcher(cx);
            return;
        }
        let controller_opt = self.state.update(cx, |st, cx| {
            if !matches!(st.phase, RecorderPhase::Recording | RecorderPhase::Paused) {
                return None;
            }
            st.phase = RecorderPhase::Finalizing;
            st.active_clock = None;
            cx.notify();
            st.active_controller.take()
        });

        let Some(controller) = controller_opt else {
            return;
        };

        self.close_hud(cx);
        let finalize_res = controller.stop();

        self.state.update(cx, |st, cx| {
            st.phase = RecorderPhase::Idle;
            match finalize_res {
                Ok(saved_path) => {
                    let filename = saved_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("录像.mp4")
                        .to_string();
                    st.status_message = Some(if matches!(reason, Some(CaptureEnd::WindowClosed)) {
                        format!("目标窗口已关闭，已自动保存 {filename}")
                    } else {
                        format!("已保存 {filename}")
                    });
                    st.last_saved_path = Some(saved_path);
                }
                Err(err) => {
                    st.error_message = Some(format!("保存 MP4 失败: {err:#}"));
                }
            }
            if let Some(CaptureEnd::Failed(error)) = reason {
                let mut message = format!("采集中断: {error}");
                if let Some(save_error) = st.error_message.take() {
                    message.push_str(&format!("\n{save_error}"));
                }
                st.error_message = Some(message);
            }
            cx.notify();
        });

        self.open_launcher(cx);
        self.sync_taskbar_and_tray(RecorderPhase::Idle, cx);
    }

    fn sync_taskbar_and_tray(&self, phase: RecorderPhase, cx: &mut App) {
        if let Some(ref tray) = self.tray {
            tray.sync_phase(phase);
        }
        let is_rec = matches!(phase, RecorderPhase::Recording | RecorderPhase::Paused);
        let is_paused = phase == RecorderPhase::Paused;

        let launcher_handle = self.state.read(cx).launcher_window;
        if let Some(handle) = launcher_handle {
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, _| {
                    platform::update_taskbar_recording_indicator(Some(window), is_rec, is_paused);
                });
            });
        } else {
            platform::update_taskbar_recording_indicator(None, is_rec, is_paused);
        }
    }

    pub fn handle_external_command(&self, cmd: ExternalCommand, cx: &mut App) {
        match cmd {
            ExternalCommand::StartOrStopToggle => {
                let phase = self.state.read(cx).phase;
                match phase {
                    RecorderPhase::Idle => self.trigger_record_flow(cx),
                    RecorderPhase::Recording | RecorderPhase::Paused => {
                        self.stop_recording(None, cx)
                    }
                    RecorderPhase::PickingWindow | RecorderPhase::PickingRegion => {
                        self.cancel_picking(cx)
                    }
                    RecorderPhase::Authorizing
                    | RecorderPhase::Starting
                    | RecorderPhase::Finalizing => {}
                }
            }
            ExternalCommand::PauseOrResumeToggle => self.toggle_pause_resume(cx),
            ExternalCommand::StopRecording => self.stop_recording(None, cx),
            ExternalCommand::CaptureEnded { clock, reason } => {
                // A queued callback from a previous recording must not stop its successor.
                if self
                    .state
                    .read(cx)
                    .active_clock
                    .as_ref()
                    .is_some_and(|active| clock.ptr_eq(&std::sync::Arc::downgrade(active)))
                {
                    self.stop_recording(Some(reason), cx);
                }
            }
            ExternalCommand::ShowLauncher => {
                if self.state.read(cx).phase == RecorderPhase::Idle {
                    self.open_launcher(cx);
                }
            }
            ExternalCommand::OpenOutputFolder => {
                let target_path = {
                    let st = self.state.read(cx);
                    st.last_saved_path
                        .clone()
                        .unwrap_or_else(|| st.prefs.output_dir.clone())
                };
                platform::reveal_in_file_manager(&target_path);
            }
            ExternalCommand::QuitApp => {
                let phase = self.state.read(cx).phase;
                if matches!(
                    phase,
                    RecorderPhase::Starting | RecorderPhase::Recording | RecorderPhase::Paused
                ) {
                    self.stop_recording(None, cx);
                }
                cx.quit();
            }
        }
    }
}

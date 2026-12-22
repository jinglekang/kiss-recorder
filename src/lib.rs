pub mod capture;
pub mod config;
pub mod media;
pub mod platform;
pub mod state;
pub mod tray;
pub mod ui;

use crate::capture::mic;
use crate::config::UserPreferences;
use crate::state::{AppState, ExternalCommand, RecorderPhase};
use crate::tray::SystemTrayManager;
use crate::ui::AppCoordinator;
use gpui::{App, KeyBinding, actions, prelude::*};
use std::rc::Rc;
use std::time::Duration;

actions!(kiss_recorder, [QuitApp, ToggleRecord, TogglePause]);

pub fn run_app(cx: &mut App) {
    // A transition can temporarily leave the app without a window.
    cx.set_quit_mode(gpui::QuitMode::Explicit);
    let prefs = UserPreferences::load();
    let displays = platform::enumerate_displays(cx);
    let sys_audio_devices = mic::enumerate_system_output_devices();
    let mic_devices = mic::enumerate_mic_devices();

    let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded::<ExternalCommand>();

    let tray_opt = match SystemTrayManager::init(cmd_tx.clone()) {
        Ok(tray) => Some(Rc::new(tray)),
        Err(err) => {
            log::warn!("系统托盘初始化失败（当前桌面环境可能不支持系统托盘）: {err:#}");
            None
        }
    };

    let state_entity = cx.new(|_| AppState::new(prefs, displays, sys_audio_devices, mic_devices));

    let coordinator = AppCoordinator {
        state: state_entity,
        cmd_tx,
        tray: tray_opt,
    };

    // 打开主控极简面板
    coordinator.open_launcher(cx);
    cx.activate(true);

    // 应用内快捷键绑定
    let coord_quit = coordinator.clone();
    cx.on_action(move |_: &QuitApp, cx| {
        coord_quit.handle_external_command(ExternalCommand::QuitApp, cx);
    });
    let coord_rec = coordinator.clone();
    cx.on_action(move |_: &ToggleRecord, cx| {
        coord_rec.handle_external_command(ExternalCommand::StartOrStopToggle, cx);
    });
    let coord_pause = coordinator.clone();
    cx.on_action(move |_: &TogglePause, cx| {
        coord_pause.handle_external_command(ExternalCommand::PauseOrResumeToggle, cx);
    });

    cx.bind_keys([
        KeyBinding::new("cmd-q", QuitApp, None),
        KeyBinding::new("ctrl-q", QuitApp, None),
        KeyBinding::new("cmd-shift-r", ToggleRecord, None),
        KeyBinding::new("ctrl-shift-r", ToggleRecord, None),
        KeyBinding::new("cmd-shift-p", TogglePause, None),
        KeyBinding::new("ctrl-shift-p", TogglePause, None),
    ]);

    // 轻量主循环协程：驱动右上角悬浮胶囊秒表刷新 & 消费系统托盘与窗口关闭事件
    let coord_loop = coordinator;
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(120))
                .await;

            cx.update(|cx| {
                while let Ok(cmd) = cmd_rx.try_recv() {
                    coord_loop.handle_external_command(cmd, cx);
                }

                let auto_closed = coord_loop.state.update(cx, |st, cx| {
                    if matches!(st.phase, RecorderPhase::Recording | RecorderPhase::Paused) {
                        cx.notify();
                        if let Some(ref mut ctrl) = st.active_controller {
                            return ctrl.take_target_closed_event();
                        }
                    }
                    false
                });

                if auto_closed {
                    coord_loop.stop_recording(true, cx);
                }
            });
        }
    })
    .detach();
}

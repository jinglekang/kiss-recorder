use crate::state::{ExternalCommand, RecorderPhase};
use crossbeam_channel::Sender;
use muda::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

/// 系统托盘 / macOS 顶部菜单栏控制器（运行时动态切换空闲、录制红点、暂停琥珀黄图标）
pub struct SystemTrayManager {
    tray: TrayIcon,
    item_record_stop: MenuItem,
    item_pause_resume: MenuItem,
    icon_idle: Icon,
    icon_recording: Icon,
    icon_paused: Icon,
}

impl SystemTrayManager {
    pub fn init(cmd_tx: Sender<ExternalCommand>) -> anyhow::Result<Self> {
        let icon_idle = generate_tray_icon(TrayVisualState::Idle)?;
        let icon_recording = generate_tray_icon(TrayVisualState::Recording)?;
        let icon_paused = generate_tray_icon(TrayVisualState::Paused)?;

        let menu = Menu::new();
        let item_record_stop = MenuItem::new("开始录制", true, None);
        let item_pause_resume = MenuItem::new("暂停录制", false, None);
        let item_show_launcher = MenuItem::new("显示主面板", true, None);
        let item_open_folder = MenuItem::new("打开视频保存目录", true, None);
        let item_quit = MenuItem::new("退出", true, None);

        let id_rec_stop: MenuId = item_record_stop.id().clone();
        let id_pause: MenuId = item_pause_resume.id().clone();
        let id_show: MenuId = item_show_launcher.id().clone();
        let id_folder: MenuId = item_open_folder.id().clone();
        let id_quit: MenuId = item_quit.id().clone();

        let _ = menu.append(&item_record_stop);
        let _ = menu.append(&item_pause_resume);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&item_show_launcher);
        let _ = menu.append(&item_open_folder);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&item_quit);

        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
            let cmd = if event.id == id_rec_stop {
                Some(ExternalCommand::StartOrStopToggle)
            } else if event.id == id_pause {
                Some(ExternalCommand::PauseOrResumeToggle)
            } else if event.id == id_show {
                Some(ExternalCommand::ShowLauncher)
            } else if event.id == id_folder {
                Some(ExternalCommand::OpenOutputFolder)
            } else if event.id == id_quit {
                Some(ExternalCommand::QuitApp)
            } else {
                None
            };
            if let Some(c) = cmd {
                let _ = cmd_tx.try_send(c);
            }
        })));

        let tray = TrayIconBuilder::new()
            .with_tooltip("极简录屏 (KISS Recorder)")
            .with_menu(Box::new(menu))
            .with_icon(icon_idle.clone())
            .build()?;

        Ok(Self {
            tray,
            item_record_stop,
            item_pause_resume,
            icon_idle,
            icon_recording,
            icon_paused,
        })
    }

    pub fn sync_phase(&self, phase: RecorderPhase) {
        match phase {
            RecorderPhase::Recording => {
                let _ = self.tray.set_icon(Some(self.icon_recording.clone()));
                let _ = self.tray.set_tooltip(Some("极简录屏 — 正在录制中"));
                self.item_record_stop.set_text("⏹ 停止录制并保存");
                self.item_pause_resume.set_text("⏸ 暂停录制");
                self.item_pause_resume.set_enabled(true);
            }
            RecorderPhase::Paused => {
                let _ = self.tray.set_icon(Some(self.icon_paused.clone()));
                let _ = self.tray.set_tooltip(Some("极简录屏 — 已暂停"));
                self.item_record_stop.set_text("⏹ 停止录制并保存");
                self.item_pause_resume.set_text("▶ 继续录制");
                self.item_pause_resume.set_enabled(true);
            }
            _ => {
                let _ = self.tray.set_icon(Some(self.icon_idle.clone()));
                let _ = self.tray.set_tooltip(Some("极简录屏 (KISS Recorder)"));
                self.item_record_stop.set_text("⏺ 开始录制");
                self.item_pause_resume.set_text("⏸ 暂停录制");
                self.item_pause_resume.set_enabled(false);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum TrayVisualState {
    Idle,
    Recording,
    Paused,
}

/// 纯内存程序化矢量绘制 32×32 抗锯齿系统托盘图标（零外部图片资源依赖）
fn generate_tray_icon(state: TrayVisualState) -> anyhow::Result<Icon> {
    const DIM: u32 = 32;
    let mut rgba = vec![0u8; (DIM * DIM * 4) as usize];
    let center = (DIM as f32 - 1.0) * 0.5;

    for y in 0..DIM {
        for x in 0..DIM {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let idx = ((y * DIM + x) * 4) as usize;

            match state {
                TrayVisualState::Idle => {
                    // 简洁外环 + 柔和圆心
                    if (10.5..=13.0).contains(&dist) {
                        rgba[idx..idx + 4].copy_from_slice(&[225, 230, 240, 240]);
                    } else if dist <= 5.5 {
                        rgba[idx..idx + 4].copy_from_slice(&[239, 68, 68, 235]);
                    }
                }
                TrayVisualState::Recording => {
                    // 醒目实心红色录制圆点 + 亮白描边外圈
                    if dist <= 10.0 {
                        rgba[idx..idx + 4].copy_from_slice(&[239, 68, 68, 255]);
                    } else if (11.5..=13.5).contains(&dist) {
                        rgba[idx..idx + 4].copy_from_slice(&[255, 255, 255, 220]);
                    }
                }
                TrayVisualState::Paused => {
                    // 琥珀色圆底 + 双竖杠暂停符号
                    if dist <= 13.0 {
                        let in_bar_x = (10..=13).contains(&x) || (18..=21).contains(&x);
                        let in_bar_y = (10..=21).contains(&y);
                        if in_bar_x && in_bar_y {
                            rgba[idx..idx + 4].copy_from_slice(&[20, 22, 26, 255]);
                        } else {
                            rgba[idx..idx + 4].copy_from_slice(&[245, 158, 11, 255]);
                        }
                    }
                }
            }
        }
    }

    Ok(Icon::from_rgba(rgba, DIM, DIM)?)
}

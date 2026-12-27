use crate::config::{CaptureScope, UserPreferences, align_even_dimension};
use crate::media::clock::RecordingClock;
use crate::media::mixer::AudioMeter;
use gpui::AnyWindowHandle;
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::Duration;

mod phase;
pub use phase::RecorderPhase;
pub(crate) use phase::{can_start_session, is_current_start};
#[cfg(target_os = "macos")]
pub(crate) mod authorization;

/// 音频输入/输出设备条目
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDeviceEntry {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// 显示器元数据
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayInfo {
    pub id: u64,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f32,
    pub is_primary: bool,
}

/// 桌面可见窗口元数据（供全屏透明选窗遮罩实时高亮与句柄绑定）
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopWindowInfo {
    /// Windows 下为 `HWND` (`usize as u64`)，macOS 下为 `CGWindowID` (`u32 as u64`)
    pub id: u64,
    pub title: String,
    pub app_name: String,
    /// 原生桌面坐标（Windows 物理像素，macOS 逻辑点）
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// 最终确定的采集目标
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureTarget {
    Display {
        display_id: u64,
        width: u32,
        height: u32,
    },
    Window {
        window_id: u64,
        title: String,
        initial_width: u32,
        initial_height: u32,
    },
    Region {
        display_id: u64,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    },
}

impl CaptureTarget {
    pub fn aligned_canvas_size(&self) -> (u32, u32) {
        match *self {
            Self::Display { width, height, .. } => (
                align_even_dimension(width, 64),
                align_even_dimension(height, 64),
            ),
            Self::Window {
                initial_width,
                initial_height,
                ..
            } => (
                align_even_dimension(initial_width, 64),
                align_even_dimension(initial_height, 64),
            ),
            Self::Region { width, height, .. } => (
                align_even_dimension(width, 64),
                align_even_dimension(height, 64),
            ),
        }
    }
}

/// 单次录制的完整会话参数
#[derive(Clone, Debug)]
pub struct RecordSessionConfig {
    pub target: CaptureTarget,
    pub record_system_audio: bool,
    pub record_mic: bool,
    pub system_audio_device_id: Option<String>,
    pub mic_device_id: Option<String>,
    pub fps: u32,
    pub output_path: PathBuf,
    /// ScreenCaptureKit 排除录制胶囊与自选区域边框。零表示没有相应的窗口。
    pub excluded_window_ids: [u64; 2],
}

/// 底层采集与硬件编码会话控制接口
pub trait RecordingController: Send {
    fn pause(&mut self) -> anyhow::Result<()>;
    fn resume(&mut self) -> anyhow::Result<()>;
    fn stop(self: Box<Self>) -> anyhow::Result<PathBuf>;
    fn clock(&self) -> Arc<RecordingClock>;
    fn audio_meter(&self) -> Option<&AudioMeter> {
        None
    }
}

#[derive(Clone, Debug)]
pub enum CaptureEnd {
    WindowClosed,
    Failed(String),
}

/// 外部事件通道消息（来自系统托盘菜单或后台监控线程）
#[derive(Clone, Debug)]
pub enum ExternalCommand {
    StartOrStopToggle,
    PauseOrResumeToggle,
    StopRecording,
    ShowLauncher,
    OpenOutputFolder,
    CaptureEnded {
        clock: Weak<RecordingClock>,
        reason: CaptureEnd,
    },
    QuitApp,
}

/// 全局共享状态（由 GPUI `Entity<AppState>` 持有）
pub struct AppState {
    pub phase: RecorderPhase,
    pub(crate) recording_start_generation: u64,
    #[cfg(target_os = "macos")]
    pub(crate) authorization: authorization::Authorization<AnyWindowHandle>,
    pub prefs: UserPreferences,
    pub advanced_open: bool,
    pub displays: Vec<DisplayInfo>,
    pub system_audio_devices: Vec<AudioDeviceEntry>,
    pub mic_devices: Vec<AudioDeviceEntry>,
    pub candidate_windows: Vec<DesktopWindowInfo>,
    pub active_controller: Option<Box<dyn RecordingController>>,
    pub active_clock: Option<Arc<RecordingClock>>,
    pub last_saved_path: Option<PathBuf>,
    pub status_message: Option<String>,
    pub error_message: Option<String>,

    // 活跃的 GPUI 窗口句柄
    pub launcher_window: Option<AnyWindowHandle>,
    pub picker_window: Option<AnyWindowHandle>,
    pub hud_window: Option<AnyWindowHandle>,
}

impl AppState {
    pub fn new(
        prefs: UserPreferences,
        displays: Vec<DisplayInfo>,
        system_audio_devices: Vec<AudioDeviceEntry>,
        mic_devices: Vec<AudioDeviceEntry>,
    ) -> Self {
        let mut prefs = prefs;
        // 恢复已开启的开关时只检查现有权限，首次申请留给用户点击。
        #[cfg(target_os = "macos")]
        {
            prefs.record_mic = authorization::restore_microphone(
                prefs.record_mic,
                !prefs.record_mic || crate::platform::macos::Permission::Microphone.is_granted(),
            );
        }
        // KISS 容错：若上次选中的外接音频/麦克风设备已拔出，自动静默回退至系统默认（None）
        if let Some(ref id) = prefs.system_audio_device_id
            && !system_audio_devices.iter().any(|d| &d.id == id)
        {
            prefs.system_audio_device_id = None;
        }
        if let Some(ref id) = prefs.mic_device_id
            && !mic_devices.iter().any(|d| &d.id == id)
        {
            prefs.mic_device_id = None;
        }
        if prefs.selected_display_index >= displays.len() {
            prefs.selected_display_index = 0;
        }

        Self {
            phase: RecorderPhase::Idle,
            recording_start_generation: 0,
            #[cfg(target_os = "macos")]
            authorization: Default::default(),
            prefs,
            advanced_open: false,
            displays,
            system_audio_devices,
            mic_devices,
            candidate_windows: Vec::new(),
            active_controller: None,
            active_clock: None,
            last_saved_path: None,
            status_message: None,
            error_message: None,
            launcher_window: None,
            picker_window: None,
            hud_window: None,
        }
    }

    pub fn elapsed(&self) -> Duration {
        self.active_clock
            .as_ref()
            .map(|c| c.elapsed())
            .unwrap_or(Duration::ZERO)
    }

    pub fn format_elapsed_mm_ss(&self) -> String {
        let total_secs = self.elapsed().as_secs();
        let hours = total_secs / 3600;
        let mins = (total_secs % 3600) / 60;
        let secs = total_secs % 60;
        if hours > 0 {
            format!("{hours:02}:{mins:02}:{secs:02}")
        } else {
            format!("{mins:02}:{secs:02}")
        }
    }

    pub fn current_display(&self) -> Option<&DisplayInfo> {
        self.displays
            .get(self.prefs.selected_display_index)
            .or_else(|| self.displays.first())
    }

    pub fn set_scope(&mut self, scope: CaptureScope) {
        self.prefs.scope = scope;
        let _ = self.prefs.save();
    }
}

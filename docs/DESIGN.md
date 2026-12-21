# 极简跨平台录屏软件设计方案（Pure Rust + GPUI + 原生硬编）

## 1. 设计目标与 KISS 准则

本软件定位为**“打开即录、录完即走”**的轻量原生跨平台录屏工具，严格遵循 **KISS（Keep It Simple, Stupid）** 原则：

- **技术零臃肿**：**无 WebView、无 JS 运行时、无 FFmpeg 外部库**。从 UI 渲染到画面采集再到硬件编码，100% 纯 Rust 单进程实现，单可执行文件体积控制在 **10MB 以内**。
- **配置零打扰**：默认直接使用操作系统默认扬声器（内录）与默认麦克风，停止录制后直接静默保存至系统视频目录，不弹繁琐对话框；低频设备选择全部收进折叠的“高级设置”。
- **性能零负担**：全程走 GPU 显存纹理直通系统硬件编码器（Apple `VideoToolbox` / Windows `Media Foundation`），4K 60fps 录制时 CPU 占用率低于 2%。
- **支持平台**：
  - **macOS**：macOS 13.0 (Ventura) 及以上（Apple Silicon & Intel）
  - **Windows**：Windows 10 (2004 / Build 19041) 及以上、Windows 11

---

## 2. 交互与窗口原型设计

整个应用仅包含 **3 个按需出现的轻量级 GPUI 窗口** 以及 **系统托盘 / 任务栏图标联动**。

### 2.1 窗口 ①：主控面板（`LauncherWindow`）

启动软件后唯一可见的紧凑面板（默认约 `320 × 210 px`，无多余菜单栏）。点击开始录制后自动隐藏。

```text
┌──────────────────────────────────────────┐
│  ● 极简录屏                        ─  ×  │
├──────────────────────────────────────────┤
│                                          │
│          ╭────────────────────╮          │
│          │   ⏺   开始录制     │          │
│          ╰────────────────────╯          │
│                                          │
│  范围   [ 全屏 ]  [ 窗口 ]  [ 自选矩形 ] │
│                                          │
│  🔊 系统声音  [●─]     🎙️ 麦克风  [─○]   │
│                                          │
│  ▸ 高级设置                              │
└──────────────────────────────────────────┘
```

点击 `▾ 高级设置` 时，窗口向下平滑伸长（默认收起，改动自动持久化到本地轻量配置文件）：

```text
│  ▾ 高级设置                              │
│  ┌────────────────────────────────────┐  │
│  │ 系统声音: [ 系统默认输出设备    ▾ ]│  │
│  │ 麦克风:   [ 系统默认输入设备    ▾ ]│  │
│  │ 保存位置: [ ~/Movies/Captures  📁 ]│  │
│  │ 帧率:     (●) 60 FPS   ( ) 30 FPS  │  │
│  └────────────────────────────────────┘  │
└──────────────────────────────────────────┘
```

> [!TIP]
> **设备自动回退容错**：若用户曾在高级设置中选过某个外接 USB 麦克风/耳机，下次启动时该设备已拔出，软件不报错、不弹窗，自动静默回退至“系统默认设备”。

### 2.2 窗口 ②：全屏透明选窗 / 框选遮罩（`PickerOverlayWindow`）

当范围选中 **“窗口”** 或 **“自选矩形”** 并点击“开始录制”时，主面板隐藏，弹出覆盖显示器的无边框透明遮罩层（按 `Esc` 或鼠标右键随时取消并返回主面板）：

- **窗口模式**：预读取当前桌面所有可见应用窗口层级。鼠标移动时，GPUI 以 120fps 实时高亮框出光标所在窗口并显示窗口标题；**左键单击即锁定该窗口句柄并立即开录**（比传统下拉列表找窗口名字直观得多）。
- **自选矩形模式**：屏幕呈现轻微半透明暗化遮罩，鼠标按下拖拽挖空出亮色选区并实时显示 `宽 × 高` 像素标签，**松开鼠标立即对选区开录**（底层自动将宽高向偶数像素对齐）。

### 2.3 窗口 ③：右上角悬浮计时胶囊（`HudWindow`）

开始录制后出现在主屏幕右上角（距屏幕顶/右边缘 `24px`，自动避开 macOS 顶部菜单栏）。

```text
【平时状态（窄胶囊，极低存在感）】
   ╭──────────────╮
   │  🔴  01:24   │     (暂停态变为: ❚❚ 01:24 琥珀色)
   ╰──────────────╯

【鼠标指向/悬停状态（平滑展开控制按钮）】
   ╭─────────────────────────╮
   │  🔴  01:24   │ ⏸ │ ⏹ │  (⏸ 暂停/继续   ⏹ 停止并保存)
   ╰─────────────────────────╯
```

- **自由拖拽**：按住胶囊左侧（红点与时间区域）拖动，直接移动悬浮窗位置；鼠标移出后延迟 `200ms` 自动收起按钮。
- **不抢焦点（No-Activate）**：点击暂停/继续/停止时，不会激活录屏软件自身焦点，不影响用户正在演示的软件或全屏 PPT。
- **防录屏隐身**：在系统合成器层将该窗口彻底剔除，**录出的视频中绝对不会出现该悬浮胶囊**（即便全屏录制或把胶囊拖进自选矩形内部也不会被录到）。

### 2.4 任务栏与系统托盘联动

- **系统托盘 / macOS 菜单栏**：常驻图标。空闲时为单色常规图标；录制时切换为**醒目红点图标**（暂停时为黄色暂停图标）。点击托盘菜单可执行：`暂停/继续`、`停止录制`、`打开保存目录`、`显示主界面`、`退出`。
- **任务栏 / Dock 图标**：录制期间任务栏同步展示录制状态（Windows 任务栏图标叠加红色录制角标 `SetOverlayIcon`；macOS Dock 图标叠加红色录制 `dockTile` 徽标），方便用户在隐藏悬浮窗或看任务栏时一眼确认正在录制。

---

## 3. 核心架构与数据流

### 3.1 录制生命周期状态机

```mermaid
stateDiagram-v2
    [*] --> Idle: 启动应用
    Idle --> Picking: 点击录制 - 窗口或自选矩形模式
    Picking --> Idle: 按 Esc 或右键取消
    Picking --> Recording: 单击目标窗口或松手确认矩形
    Idle --> Recording: 点击录制 - 全屏模式
    Recording --> Paused: 悬停胶囊点暂停或托盘暂停
    Paused --> Recording: 点击继续
    Recording --> Finalizing: 点击停止或目标窗口被关闭
    Paused --> Finalizing: 点击停止
    Finalizing --> Idle: 写入 MP4 索引尾并提示保存完成
```

### 3.2 零拷贝采集与原生硬件编码流水线

```mermaid
flowchart LR
    subgraph UI["GPUI 0.3 界面与窗口层"]
        Launcher["主控小面板"]
        Picker["全屏透明选窗 / 框选遮罩"]
        HUD["右上角悬浮胶囊 (防录屏隐身)"]
        Tray["系统托盘 & 任务栏录制图标"]
    end

    subgraph Capture["系统原生采集层"]
        VidCap["画面采集: macOS SCK / Win WGC"]
        SysAud["系统内录: macOS SCK / Win WASAPI"]
        MicAud["麦克风采集: cpal"]
    end

    subgraph Sync["同步与 GPU 处理层"]
        Clock["RecordingClock (单调时钟 & 暂停扣减)"]
        Scale["GPU 裁剪与等比缩放 (VTPixelTransfer / D3D11)"]
        Mixer["无锁缓冲 + rubato 48kHz 实时混音"]
    end

    subgraph Encode["系统原生硬编层 (零 FFmpeg)"]
        HW["macOS AVAssetWriter / Win IMFSinkWriter"]
        MP4["标准 H.264 + AAC (.mp4)"]
    end

    Launcher --> Clock
    Picker --> VidCap
    HUD --> Clock
    Tray --> Clock

    VidCap -->|"GPU 显存纹理直通"| Scale
    Scale -->|"固定偶数画布 + 视频 PTS"| HW
    SysAud --> Mixer
    MicAud --> Mixer
    Clock -.->|"统一单调 PTS"| Scale
    Clock -.->|"统一单调 PTS"| Mixer
    Mixer -->|"48kHz 立体声 PCM + 音频 PTS"| HW
    HW --> MP4
```

---

## 4. 五大关键技术机制详解

### 4.1 悬浮胶囊“肉眼可见、录屏隐身、不抢焦点、无边框拖拽”

GPUI 创建 `HudWindow` 时配置 `WindowKind::PopUp`、`WindowBackgroundAppearance::Transparent`、`focus: false`。在窗口打开瞬间，通过 `raw_window_handle::HasWindowHandle` 获取底层系统窗口句柄，执行平台专属强化：

| 能力项 | Windows 实现 (`windows` crate) | macOS 实现 (`objc2-app-kit` crate) |
| :--- | :--- | :--- |
| **防录屏隐身** | 调用 `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)`（`0x11`），DWM 直接在捕获层穿透该窗口，无黑块。 | 1. 设置 `ns_window.setSharingType(NSWindowSharingNone)`；<br>2. 取 `windowNumber` 传入 `ScreenCaptureKit` 的 `excludingWindows` 数组，连阴影一并剔除。 |
| **置顶与去残余边框** | `SetWindowPos(..., HWND_TOPMOST, ...)`，调整 DWM 窗口样式去除 `PopUp` 默认细边框。 | 设置 `NSStatusWindowLevel` 全局置顶、`setHasShadow(false)` 消除透明弹窗外框阴影，加入 `CanJoinAllSpaces`。 |
| **点击不抢焦点** | 扩展样式加入 `WS_EX_NOACTIVATE`。 | 窗口级别采用 Non-activating Panel 掩码，点击按钮不激活自身 App。 |
| **丝滑原生拖拽** | 按下非按钮区时调用 `ReleaseCapture()` + `SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION, 0)`，交由系统内核处理跨 DPI 拖拽。 | 按下事件中直接调用 `[ns_window performWindowDragWithEvent: event]`。 |

### 4.2 窗口录制“动态跟随移动与尺寸变化”

摒弃传统的“定时查窗口坐标再对全屏抠图”方案（容易录进遮挡窗口且拖动有残影），直接采用现代操作系统**窗口句柄级独立图层捕获**：

1. **窗口位置跟随与抗遮挡**：
   - **macOS**：`SCContentFilter(desktopIndependentWindow: target_sc_window)`。
   - **Windows**：`GraphicsCaptureItem::CreateForWindow(target_hwnd)`。
   - **效果**：无论用户把目标窗口拖到屏幕哪个角落、跨显示器移动，甚至被其他弹窗挡在前面，录下来的画面始终锁定目标窗口本身。
2. **窗口拉伸变形（Resize）的 GPU 画布自适应**：
   - **约束**：H.264 硬编要求宽高必须为偶数，且同一 `.mp4` 视频流中途变分辨率会导致各类播放器花屏。
   - **处理**：以开录瞬间的窗口偶数对齐分辨率 `(W0, H0)`（上限封顶所在显示器物理分辨率）固定初始化硬件编码器。当录制中途窗口被用户拉大或缩小至 `(Wt, Ht)` 时：
     - **Windows**：`Direct3D11CaptureFramePool` 检测到 `ContentSize` 变化立即调用 `Recreate` 适配新帧尺寸，再通过 **D3D11 VideoProcessor** 在 GPU 内将新纹理**等比居中缩放（自动补黑边 Letterbox/Pillarbox）并完成 `BGRA -> NV12` 色彩空间转换**后直通编码器。
     - **macOS**：通过系统硬件加速的 **`VTPixelTransferSession`**（配置 `kVTScalingMode_Letterbox`）将变尺寸的 `CVPixelBuffer` 零 CPU 拷贝等比居中贴入编码器固定画布池 `CVPixelBufferPool`。
3. **窗口最小化与关闭容错**：
   - 目标窗口**最小化**时：系统暂停送帧，编码调度器每 `500ms` 维持一帧最近画面心跳（防止极端 VFR 时间跨度过大导致部分播放器卡顿），音频继续正常录制；窗口恢复后无缝衔接。
   - 目标窗口**被关闭**时：监听 `GraphicsCaptureItem::Closed` / `SCStream` 停止回调，自动安全触发停止并完成 MP4 封包，发送通知“录制窗口已关闭，视频已自动保存”。

### 4.3 自选矩形区域的零冗余裁剪

- 用户框选完成后，将逻辑坐标换算为显示器物理像素，并强制做偶数位对齐：`width = (w & !1).max(64)`，`height = (h & !1).max(64)`。
- **macOS**：直接把矩形传给 `SCStreamConfiguration.sourceRect`，由系统 WindowServer 在源头只合成该矩形区域，不抓全屏纹理。
- **Windows**：对显示器全屏 `ID3D11Texture2D` 调用 `CopySubresourceRegion`（指定 `D3D11_BOX`）在显存内直接裁出子区域送入编码器，无 CPU 内存往返。

### 4.4 免虚拟驱动音频内录、混音与暂停音画同步

> [!IMPORTANT]
> **为什么混成单条音轨而不是写多音轨 MP4？**
> 系统自带播放器、浏览器及聊天软件在播放多音轨 MP4 时通常只解码第 1 条音轨，会导致“录了麦克风但播放没声音”。在录制端实时混音为单条标准 `48kHz / 双声道 / AAC 192kbps` 音轨是最符合 KISS 的可靠方案。

1. **采集源**：
   - **系统声音**：macOS 13+ 直接启用 `SCStreamConfiguration.capturesAudio = true`（零虚拟声卡）；Windows 使用 `WASAPI` 打开默认渲染终端（或高级设置指定终端）的 `AUDCLNT_STREAMFLAGS_LOOPBACK` 模式（注：当电脑静音无任何声音播放时，WASAPI Loopback 不推数据包，采集线程自动填充静音零帧以保证混音时钟连续）。
   - **麦克风**：通过 `cpal` 打开 `default_input_device()`（或高级设置指定设备）。
2. **重采样与软限幅混音**：
   - 系统音与麦克风各自写入独立的单生产者单消费者无锁环形缓冲（`rtrb`）。
   - 混音工作线程以 `10ms`（480 采样点 @ 48kHz）为节拍推进：若蓝牙麦克风输入为 `16kHz` 或 `44.1kHz`，经 `rubato` 实时重采样至 `48kHz f32 Stereo`，与系统音频叠加后做平滑软限幅（防止双音源叠加削波爆音）。
3. **暂停 / 继续（Pause & Resume）严格音画同步**：
   - 统一由全局 `RecordingClock` 管理时间戳：
     - 内部记录 `start_qpc_or_mach_time` 与原子累加器 `paused_duration_ns`。
     - 暂停期间：所有到达的视频纹理与音频采样块在入口处直接丢弃。
     - 恢复录制时：`paused_duration_ns += resume_time - pause_time`。
     - 所有送入编码器的音视频帧时间戳统一计算为：`pts = raw_hw_pts - start_pts - paused_duration_ns`。无论暂停多少次，编码器内部时间轴完全连续，绝不产生音画漂移。

### 4.5 纯系统原生硬件编码与防丢稿设计

- **macOS (`AVAssetWriter` + `VideoToolbox`)**：
  - 视频 `AVAssetWriterInput` 使用硬件 H.264（`AVVideoCodecTypeH264`），设置 `expectsMediaDataInRealTime = true`。
  - 开启 **`movieFragmentInterval = 5s`**（输出兼容标准的分段 MP4 结构），即使电脑意外断电或进程被强杀，已录制的前序片段依然可正常播放，不会整个文件损坏。
- **Windows (`Media Foundation IMFSinkWriter`)**：
  - 通过 `MFCreateDXGIDeviceManager` 共享采集端的 `ID3D11Device`，设置 `MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS = TRUE`，系统自动调度显卡硬件编码器（NVIDIA NVENC / Intel QSV / AMD AMF；无硬件编码器的虚拟机环境自动降级至 Windows 内置 MFT H.264 软编兜底）。
  - 码率自适应策略（无需用户手动调码率，保持 KISS）：
    - `<= 1080p @ 60fps`：`12 Mbps`
    - `2K @ 60fps`：`20 Mbps`
    - `4K @ 60fps`：`35 Mbps`

---

## 5. 项目目录结构与核心接口定义

### 5.1 代码模块结构

```text
kiss-recorder/
├── Cargo.toml
└── src/
    ├── main.rs                 # GPUI 应用启动、系统托盘创建、窗口生命周期编排
    ├── config.rs               # 极简持久化配置 (高级设置中的设备 ID、保存目录、帧率)
    ├── state.rs                # 全局 AppState Entity (驱动主面板、悬浮窗、托盘同步刷新)
    ├── ui/
    │   ├── launcher.rs         # 主控小面板视图 (录制大按钮、开关、折叠高级设置)
    │   ├── picker.rs           # 全屏透明选窗高亮 / 矩形拖拽遮罩视图
    │   └── hud.rs              # 右上角悬浮计时胶囊视图 (悬停展开暂停/停止、拖拽)
    ├── platform/
    │   ├── mod.rs              # 跨平台窗口扩展与桌面窗口枚举抽象
    │   ├── macos.rs            # NSWindow 防录屏/置顶/无阴影/拖拽、Dock 徽标、窗口列表
    │   └── windows.rs          # HWND WDA_EXCLUDEFROMCAPTURE/置顶/无焦点、任务栏角标、窗口列表
    ├── capture/
    │   ├── mod.rs              # CaptureSession 抽象与音视频原始帧定义
    │   ├── macos_sck.rs        # ScreenCaptureKit (画面 + 原生系统音频 + 窗口跟随)
    │   ├── win_wgc.rs          # Windows.Graphics.Capture (D3D11 纹理 + HWND 窗口跟随)
    │   ├── win_wasapi.rs       # WASAPI Loopback (含静音自动补零帧)
    │   └── mic.rs              # cpal 麦克风采集与设备枚举
    └── media/
        ├── clock.rs            # RecordingClock (单调时间基准与暂停时长扣除)
        ├── mixer.rs            # rtrb 无锁队列 + rubato 48kHz 实时混音器
        ├── encoder.rs          # NativeEncoder trait 与输出文件命名管理
        ├── macos_avwriter.rs   # AVAssetWriter + VTPixelTransferSession 等比画布缩放
        └── win_mf.rs           # IMFSinkWriter + D3D11 VideoProcessor 等比画布缩放
```

### 5.2 核心 Rust 数据结构与 Trait 蓝图

```rust
use std::path::PathBuf;
use std::time::Duration;

/// 录制范围模式
#[derive(Clone, Debug, PartialEq)]
pub enum CaptureTarget {
    /// 全屏（指定显示器原生 ID）
    Display { display_id: u32 },
    /// 单窗口动态跟随（Windows 为 HWND usize，macOS 为 CGWindowID u32）
    Window { window_id: u64, initial_width: u32, initial_height: u32 },
    /// 自选矩形（物理像素，宽高已对齐至偶数）
    Region { display_id: u32, x: i32, y: i32, width: u32, height: u32 },
}

/// 录制会话配置（默认全部走系统默认，高级设置按需覆盖）
#[derive(Clone, Debug)]
pub struct RecordConfig {
    pub target: CaptureTarget,
    pub record_system_audio: bool,
    pub record_mic: bool,
    pub system_audio_device_id: Option<String>, // None = 系统默认输出设备
    pub mic_device_id: Option<String>,          // None = 系统默认输入设备
    pub fps: u32,                               // 默认 60
    pub output_dir: PathBuf,                    // 默认系统 Movies / Videos 目录
    pub excluded_hud_window_id: u64,            // 右上角悬浮胶囊窗口 ID，供采集层彻底剔除
}

/// 录制运行期控制句柄（供 GPUI 悬浮胶囊与系统托盘无锁调用）
pub trait RecordingController: Send + Sync {
    fn pause(&self);
    fn resume(&self);
    fn stop(self: Box<Self>) -> anyhow::Result<PathBuf>;
    fn elapsed(&self) -> Duration;
    fn is_paused(&self) -> bool;
}
```

### 5.3 核心依赖选型（`Cargo.toml` 摘要）

- **跨平台公共依赖**：
  - `gpui = "0.3"`（纯 GPU 界面渲染与多窗口调度）
  - `raw-window-handle = "0.6"`（桥接 GPUI 窗口与系统原生句柄）
  - `tray-icon` + `muda`（系统托盘图标与原生右键菜单）
  - `cpal`（麦克风默认设备采集与列表枚举）
  - `rtrb` + `rubato`（无锁音频环形队列与高质量实时重采样）
  - `serde` + `toml` + `dirs`（保存高级设置与定位系统默认视频目录）
- **macOS 专属依赖 (`cfg(target_os = "macos")`)**：
  - `objc2`、`objc2-foundation`、`objc2-app-kit`、`objc2-av-foundation`、`objc2-core-media`、`objc2-video-toolbox`、`screencapturekit`（或 `objc2-screen-capture-kit`）
- **Windows 专属依赖 (`cfg(target_os = "windows")`)**：
  - `windows = { features = ["Graphics_Capture", "Win32_Graphics_Direct3D11", "Win32_Graphics_Dxgi", "Win32_Media_MediaFoundation", "Win32_Media_Audio", "Win32_UI_WindowsAndMessaging", "Win32_UI_Shell"] }`

---

## 6. 分阶段开发落地路线（MVP -> 完整交付）

为保证每一步都可独立运行验证，建议按 4 个极简里程碑推进：

1. **阶段一：GPUI 极简外壳与防录屏悬浮窗验证**
   - 完成 `LauncherWindow`（录制按钮、范围切换、声音开关、折叠高级设置）+ `HudWindow`（右上角悬浮计时、悬停展开暂停/停止、原生拖拽）+ 系统托盘/任务栏状态切换。
   - 优先在双端跑通 `HudWindow` 的**防录屏隐身**（用系统自带截图/录屏验证悬浮窗完全透明不可见）。
2. **阶段二：全屏零拷贝采集 + 原生硬件编码打通**
   - 实现 `RecordingClock`（含暂停/继续时间戳扣减），打通 macOS (`ScreenCaptureKit -> AVAssetWriter`) 与 Windows (`WGC -> IMFSinkWriter`) 的全屏 60fps H.264 `.mp4` 硬件直录。
3. **阶段三：选窗动态跟随 + 自选矩形遮罩**
   - 实现 GPUI 全屏透明 `PickerOverlayWindow`（悬停高亮选窗 + 拖拽画矩形）。
   - 接入单窗口句柄捕获与录制中途窗口拉伸的 GPU 等比缩放（`VTPixelTransferSession` / `D3D11 VideoProcessor`）以及目标窗口关闭自动保存容错。
4. **阶段四：双音频流免驱采集与混音收尾**
   - 接入系统默认声音内录（SCK Audio / WASAPI Loopback 含静音补帧）+ `cpal` 麦克风采集 + `48kHz` 实时混音器写入 AAC 音轨，联调多次暂停/恢复下的毫秒级音画同步。

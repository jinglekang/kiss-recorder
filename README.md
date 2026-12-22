# Kiss Recorder (极简跨平台原生录屏)

基于 **Pure Rust + GPUI 0.3 + 系统原生硬件编码（零 WebView、零 FFmpeg）** 打造的极简跨平台录屏工具。

## 核心特性

- **KISS 交互**：启动仅一个大录制按钮、录制范围三选一（全屏 / 窗口 / 自选矩形）以及系统声音与麦克风开关。
- **零配置音频**：Windows 默认录制系统默认输出，可在“高级设置”中切换输出设备。macOS 通过 ScreenCaptureKit 录制系统混音，不区分输出设备。两个平台均可选择麦克风，无需安装虚拟声卡。
- **防录屏悬浮计时胶囊**：点击开始录制后主面板隐藏，屏幕右上角浮现 `🔴 00:12` 胶囊；支持**自由拖拽**，**鼠标悬停自动展开 `⏸ 暂停` 与 `⏹ 停止`**，且在系统合成器层**完全排除在录屏画面之外**（Windows `WDA_EXCLUDEFROMCAPTURE` / macOS `ScreenCaptureKit excludingWindows`）。
- **任务栏与托盘同步**：系统托盘/菜单栏图标实时切换录制红点与暂停状态，任务栏（Windows `ITaskbarList3` 叠加角标 / macOS `DockTile` 徽标）同步指示录制态。
- **单窗口动态跟随**：直接锁定原生窗口句柄（Windows `GraphicsCaptureItem` / macOS `SCContentFilter`），窗口移动或被遮挡均不穿帮；录制中途窗口拉伸变形时由 GPU 硬件（`D3D11 VideoProcessor` / `VTPixelTransferSession`）自动等比居中缩放适配至固定偶数画布。
- **零 FFmpeg 原生硬编**：GPU 显存纹理零拷贝直通 Windows `Media Foundation (IMFSinkWriter)` 与 macOS `AVAssetWriter (VideoToolbox)`，直接输出高兼容标准 `H.264 + 48kHz AAC (.mp4)`。

## 本地编译与运行

### 1. 环境准备
确保已安装最新稳定版 Rust（`rustc >= 1.85`，推荐通过 [rustup.rs](https://rustup.rs) 安装或执行 `rustup update stable`）：

- **macOS (macOS 13.0 Ventura 及以上)**：
  - 安装命令行开发工具：`xcode-select --install`（已启用 `gpui_platform/runtime_shaders`，无需安装完整版 Xcode 即可编译 Metal 着色器）。
  - 打开应用时不会申请权限。首次打开 **麦克风** 开关时申请麦克风权限，允许后才开启。点击 **开始录制** 时申请录屏权限，允许后才会进入选区或开始录制。
  - 如已拒绝，请点击 **打开系统设置**，在 **隐私与安全性** 的 **录屏与系统录音** 或 **麦克风** 中授权，再重试原操作。通过 VS Code 或终端运行时，请检查对应应用的权限。若系统提示重启，请先退出并重新打开该应用。
- **Windows (Windows 10 2004+ / Windows 11)**：
  - 安装 Visual Studio C++ Build Tools（勾选“使用 C++ 的桌面开发”及 Windows 10/11 SDK）。

### 2. 克隆与启动
```bash
git clone https://github.com/jinglekang/kiss-recorder.git
cd kiss-recorder
cargo run --release
```

编译后的单文件可执行程序位于：
- **macOS**: `target/release/kiss-recorder`
- **Windows**: `target/release/kiss-recorder.exe`（Release 模式下已配置 GUI 子系统，双击运行无黑框控制台）

### 3. 快捷键
- `Cmd+Shift+R` (macOS) / `Ctrl+Shift+R` (Windows)：开始 / 停止录制
- `Cmd+Shift+P` (macOS) / `Ctrl+Shift+P` (Windows)：暂停 / 继续录制
- `Esc` 或鼠标右键：在“选窗口 / 自选矩形”遮罩界面取消并返回主面板

详细架构与机制说明请参阅 [docs/DESIGN.md](docs/DESIGN.md)。

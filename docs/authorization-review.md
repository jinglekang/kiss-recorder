**kiss-recorder 0.1.1 授权与窗口生命周期审查**

基线：`v0.1.1` 与审查时 `main` 均为 `b49f19b6868b0d2198649f97b854d9a094ce4048`，其父提交为指定的 `babb5b892ae5fbcd75e301704196ce5433600544`。检查了 UI 协调器、启动状态、权限适配器、AppKit 关闭实现、SCK 会话启动、启动偏好、快捷键和托盘入口。

**发现与处理**

| 结论 | 原版本依据与触发条件 | 本地补丁 |
| --- | --- | --- |
| P2：`Starting` 期间关闭 HUD 的意图被忽略 | [HUD 关闭回调](https://github.com/jinglekang/kiss-recorder/blob/b49f19b6868b0d2198649f97b854d9a094ce4048/src/ui/mod.rs#L428-L432) 调用 `stop_recording` 并返回 false；[停止逻辑](https://github.com/jinglekang/kiss-recorder/blob/b49f19b6868b0d2198649f97b854d9a094ce4048/src/ui/mod.rs#L546-L560) 仅处理 Recording/Paused。若 HUD 已创建、启动任务尚未续执行时收到关闭请求，关闭会被拦截，之后仍可能启动录制。这是代码路径结论，尚未在真实 AppKit 事件循环复现。 | Starting 可以取消；创建 HUD、处理创建失败及启动采集前均核对启动代次；启动采集还核对 HUD 身份及存活状态。旧 HUD 的关闭事件不能停止新会话。 |
| 加固：授权回调未绑定发起窗口及请求身份 | [原授权协程](https://github.com/jinglekang/kiss-recorder/blob/b49f19b6868b0d2198649f97b854d9a094ce4048/src/ui/mod.rs#L177-L205) 在系统请求返回后读取 launcher，再无条件置 Idle。如果窗口被替换，会把新窗口视为旧请求的继续执行条件。**普通“关闭后允许”原本已有窗口存活检查，不能据此声称必然误录。** 现有 ShowLauncher 命令在 Authorizing 时也会被拦截；窗口替换属于防御性覆盖，未确认常规操作可稳定触发。 | 等待主窗口创建完成后绑定固定窗口和 RequestId。关闭取消继续执行资格；系统请求仍串行等待结束，避免创建并行 TCC 请求。拒绝、创建失败、重复或过期结果不能误启录制或覆盖新状态。 |
| 加固：底层启动缺少显式录屏权限预检 | [原 SCK 启动](https://github.com/jinglekang/kiss-recorder/blob/b49f19b6868b0d2198649f97b854d9a094ce4048/src/capture/macos_sck.rs#L59-L80) 已在编码器创建前查询共享内容、构建目标过滤器并检查麦克风，但屏幕撤权主要依赖 SCK 查询报错。 | 在 SCK 查询和编码器创建前显式预检屏幕及所需麦克风权限。保留查询后的麦克风复检和 SCK 的实际错误处理。回调返回允许后，也重新查询对应权限；不把旧布尔值当成永久授权。 |

已确认原方案中的合理部分：按钮、快捷键与托盘共用录制入口；Authorizing 阻止重复录制和切换麦克风；恢复偏好只查询权限；AVFoundation 的回调只写 channel，不直接操作 UI；拒绝后通过设置提示引导用户；`SCShareableContent`/目标有效性检查位于编码器创建之前。

[AppKit 关闭顺序](https://github.com/jinglekang/kiss-recorder/blob/b49f19b6868b0d2198649f97b854d9a094ce4048/src/platform/macos.rs#L34-L50) 保留原修复：提取原生窗口后退出 GPUI window update，再 orderOut、flush、close；不改回直接删除 GPUI 窗口。Rust 状态测试不能证明这一顺序消除了 AccessKit/Objective-C 异常。

**自动化测试的范围**

复用 AppCoordinator、AppState 与原权限 API，无新增依赖。将实际生产使用的 RecorderPhase 和授权策略提取到 `src/state/phase.rs`、`src/state/authorization.rs`。测试以整数模拟窗口身份，但不复制另一套状态机。

| 测试文件 | 用例数 | 验证内容 | 不能证明的行为 |
| --- | --- | --- | --- |
| `tests/authorization_regression.rs` | 26 | 全部 phase 的入口限制；屏幕/麦克风授权动作；拒绝后重试；授权或拒绝提示期间关闭窗口；关闭重开及缺失关闭通知；重复触发/重复结果/旧结果；托盘请求绑定窗口与创建失败；启动偏好；屏幕/麦克风撤权组合；Starting 取消；旧 HUD 结果和重复 begin | 不运行 GPUI 事件循环、OS 权限请求或真实文件编码器，不验证 UI 路由与这些策略的端到端集成 |
| `src/platform/macos/permissions.rs` 单元测试 | 3 | 使用生产 `receive_permission_result` 和真实 async-channel，覆盖回调早于首次 poll、后台线程唤醒等待中的 future、发送端断开按拒绝处理 | 不调用 AVFoundation、CoreGraphics、AppKit，也不证明 OS 一定回调、UI 一定完成提示关闭 |

原 CI 的 macOS/Windows `cargo test` 会收集新的集成测试；3 个权限 channel 测试随 macOS 单元测试收集。新增 Linux CI job 直接用 rustc 编译策略测试，避免依赖 GPUI/音频库。没有触发远程工作流。

在仓库根目录执行不依赖 GUI 的测试：

```bash
mkdir -p target
rustc --edition=2024 --test tests/authorization_regression.rs -o target/authorization-regression
./target/authorization-regression
```

在已配置工具链及平台依赖的 macOS 上执行：

```bash
cargo test --locked --test authorization_regression
cargo test --locked --lib platform::macos::permissions::tests
cargo test --locked
cargo build --locked --release
```

Windows 也应运行完整 `cargo test --locked`，因为 Starting/HUD 守卫是共用代码。

**必须在真实 macOS 验证，当前全部待执行**

使用测试专用系统账户或应用身份，记录 macOS 版本、运行方式（发布二进制/终端/VS Code）、授权初态、操作与实际结果。不要把终端的授权当成发布程序的授权。系统要求重启应用时，退出后再启动；不假设当前进程会立刻获得权限。

| 场景 | 操作 | 预期与观察项 |
| --- | --- | --- |
| 冷启动、已有麦克风偏好 | 分别以麦克风允许/拒绝初态启动 | 启动不弹权限申请；失效偏好在内存中关闭。没有静默启动录制 |
| 麦克风首次允许/拒绝 | 打开麦克风开关，分别允许/拒绝 | 仅允许并通过新查询后开启；拒绝不录制，设置提示关闭后可重试。检查用途说明，不能发生系统隐私终止 |
| 录屏首次允许/拒绝 | 全屏、窗口、矩形分别触发 | 允许前不隐藏主窗口进入选区；拒绝不启动采集。检查系统是否要求重启，预检仍失败时应提示设置并可重试，不能循环自动申请 |
| 授权中关闭主窗口 | 在系统权限对话框等待时关闭主窗口，再允许/拒绝 | 回调结束后不自动录制、不自动开启麦克风；请求结束后从托盘可重新打开和重试 |
| 拒绝提示期间关闭 | 拒绝后让“打开系统设置/取消”提示保持打开，再关闭父窗口 | 验证 AppKit sheet 的 receiver 是否完成；回调完成后不能长期卡 Authorizing。此行为无法由纯 Rust 策略测试证明 |
| 重复入口 | 授权和设置提示期间连续点录制、麦克风、快捷键及托盘录制 | 同时最多一个权限流程，没有重复 picker/HUD/采集；完成后下一次用户操作仍有效 |
| 托盘启动 | 主窗口已关闭，录屏权限未授予时从托盘录制 | 先创建可交互的授权主窗口；窗口创建完成后申请；拒绝有可见提示；关闭取消继续执行 |
| 选区期间撤权 | 进入窗口/矩形选区后撤销录屏或所需麦克风权限，再确认目标 | SCK 启动失败时回 Idle、关闭 HUD/边框、显示错误，不显示假录制状态。预检拒绝时不创建 MP4；不能把此断言扩大到编码器已启动后的失败 |
| Starting 期间关闭 HUD | 在 HUD 创建和采集启动之间制造可控延迟，关闭 HUD，再移除延迟 | 取消后不启动录制；立刻再录一次，旧 HUD 的成功、失败或关闭事件不能改变新会话 |
| AppKit 关闭路径压力测试 | 多次执行选区取消、确认、停止、HUD 关闭、再次录制 | 检查原生窗口/GPUI 句柄同步移除、无残留边框、无 AccessKit/nextResponder 异常。使用原 AppKit 关闭路径，不凭单元测试宣称无崩溃 |
| 录制过程中撤权 | 实际录制后撤销屏幕或麦克风权限 | 观察 SCK/音频回调及停止通知，确认文件保存/错误反馈；预检无法消除运行中撤权。麦克风中途失效的系统行为、静音或降级策略仍需实测 |
| 目标消失及输出检查 | 选窗后关闭目标窗口，再开始；另测试输出目录不可写 | 验证实际错误回到主窗口、没有假录制状态；目标过滤失败发生在编码器创建前。输出文件和进程存活必须实测 |

Starting 的窗口很短，普通手动点击不一定命中。测试专用延迟应加在 HUD task 完成后、调用 `start_session_after_hud_ready` 前；仅用于本地调试，不提交到发布代码。

**本次验证记录（2026-12-27）**

| 检查 | 结果 |
| --- | --- |
| 基线与 tag/main 比对 | 均为 b49f19b；指定修复为其父提交 |
| 初始源文件完整性 | 从 GitHub 获取的 39 个文件均核对 Git blob SHA；随后取得真实 Git 历史并以 origin/main 为补丁基线 |
| `git diff --check` | 通过，仅为空白/补丁检查，不代表 Rust 语法、类型或运行测试通过 |
| `cargo test --locked --test authorization_regression` | 未执行测试：命令退出 127，`cargo: command not found` |
| `rustc --edition=2024 --test tests/authorization_regression.rs ...` | 未编译：命令退出 127，`rustc: command not found` |
| 3 个 macOS channel 测试、完整构建、AppKit/TCC/SCK 行为 | 均未执行；当前执行环境为 Linux，且无 Rust 工具链 |

**提交前：29 个新增 Rust 测试均尚未运行，补丁尚未通过 Rust 编译验证。** 没有将已发布版本的历史 CI 结果当作此补丁的验证结果。后续提交与 CI 状态以 Git 历史和对应工作流结果为准；真实 macOS 手工验证仍待执行。

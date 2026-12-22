use block2::RcBlock;
use gpui::{AnyWindowHandle, AsyncApp, PromptButton, PromptLevel};
use objc2::runtime::Bool;
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use objc2_core_graphics::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Permission {
    Screen,
    Microphone,
}

impl Permission {
    // 查询不会触发系统弹窗，可用于恢复偏好和检查授权是否被撤销。
    pub fn is_granted(self) -> bool {
        match self {
            Self::Screen => CGPreflightScreenCaptureAccess(),
            Self::Microphone => unsafe {
                AVMediaTypeAudio.is_some_and(|audio| {
                    AVCaptureDevice::authorizationStatusForMediaType(audio)
                        == AVAuthorizationStatus::Authorized
                })
            },
        }
    }

    pub async fn request(self, cx: &AsyncApp) -> bool {
        match self {
            Self::Screen => {
                cx.background_executor()
                    .spawn(async { CGRequestScreenCaptureAccess() })
                    .await
            }
            Self::Microphone => {
                let Some(audio) = (unsafe { AVMediaTypeAudio }) else {
                    return false;
                };
                // AVFoundation 可在任意队列回调，只将结果传回 GPUI 主线程。
                let (tx, rx) = async_channel::bounded(1);
                let handler = RcBlock::new(move |granted: Bool| {
                    let _ = tx.try_send(granted.as_bool());
                });
                unsafe {
                    AVCaptureDevice::requestAccessForMediaType_completionHandler(audio, &handler);
                }
                rx.recv().await.unwrap_or(false)
            }
        }
    }

    pub async fn show_settings_prompt(self, handle: AnyWindowHandle, cx: &mut AsyncApp) {
        let (title, detail, url) = match self {
            Self::Screen => (
                "需要录屏权限",
                "请在“隐私与安全性 → 录屏与系统录音”中允许录屏，再点“开始录制”。从终端或 VS Code 启动时，请为对应应用授权。",
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
            ),
            Self::Microphone => (
                "需要麦克风权限",
                "请在“隐私与安全性 → 麦克风”中允许访问，再打开麦克风开关。从终端或 VS Code 启动时，请为对应应用授权。",
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone",
            ),
        };
        let Ok(answer) = handle.update(cx, |_, window, cx| {
            window.activate_window();
            window.prompt(
                PromptLevel::Info,
                title,
                Some(detail),
                &[
                    PromptButton::ok("打开系统设置"),
                    PromptButton::cancel("取消"),
                ],
                cx,
            )
        }) else {
            return;
        };
        if matches!(answer.await, Ok(0)) {
            cx.update(|cx| cx.open_url(url));
        }
    }
}

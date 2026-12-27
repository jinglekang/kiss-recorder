use block2::RcBlock;
use gpui::{AnyWindowHandle, AsyncApp, PromptButton, PromptLevel};
use objc2::runtime::Bool;
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use objc2_core_graphics::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};

pub(crate) use crate::state::authorization::Permission;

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
                receive_permission_result(rx).await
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

async fn receive_permission_result(rx: async_channel::Receiver<bool>) -> bool {
    rx.recv().await.unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::receive_permission_result;
    use std::future::Future;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::task::{Context, Poll, Wake, Waker};

    struct WakeCount(AtomicUsize);

    impl Wake for WakeCount {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn callback_result_before_first_poll_preserves_grant_and_denial() {
        for granted in [false, true] {
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || tx.try_send(granted).unwrap())
                .join()
                .unwrap();
            let mut result = std::pin::pin!(receive_permission_result(rx));
            let mut cx = Context::from_waker(Waker::noop());
            assert_eq!(result.as_mut().poll(&mut cx), Poll::Ready(granted));
        }
    }

    #[test]
    fn callback_from_worker_wakes_pending_ui_future() {
        let (tx, rx) = async_channel::bounded(1);
        let count = Arc::new(WakeCount(AtomicUsize::new(0)));
        let waker = Waker::from(count.clone());
        let mut cx = Context::from_waker(&waker);
        let mut result = std::pin::pin!(receive_permission_result(rx));
        assert_eq!(result.as_mut().poll(&mut cx), Poll::Pending);
        std::thread::spawn(move || tx.try_send(true).unwrap())
            .join()
            .unwrap();
        assert!(count.0.load(Ordering::SeqCst) > 0);
        assert_eq!(result.as_mut().poll(&mut cx), Poll::Ready(true));
    }

    #[test]
    fn missing_callback_sender_is_treated_as_denial() {
        let (tx, rx) = async_channel::bounded(1);
        drop(tx);
        let mut result = std::pin::pin!(receive_permission_result(rx));
        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(result.as_mut().poll(&mut cx), Poll::Ready(false));
    }
}

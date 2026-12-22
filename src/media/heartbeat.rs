use crate::media::clock::RecordingClock;
use crossbeam_channel::{RecvTimeoutError, Sender, bounded};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub(crate) const INTERVAL: Duration = Duration::from_millis(500);

/// Window capture can stop sending samples while the window is static or minimized.
pub(crate) struct VideoHeartbeat {
    stop: Sender<()>,
    worker: Option<JoinHandle<()>>,
}

impl VideoHeartbeat {
    pub fn start(
        clock: Arc<RecordingClock>,
        repeat: impl Fn(u64) -> anyhow::Result<Duration> + Send + 'static,
    ) -> anyhow::Result<Self> {
        let (stop, rx) = bounded(1);
        let worker = thread::Builder::new()
            .name("kiss-window-heartbeat".into())
            .spawn(move || {
                #[cfg(target_os = "windows")]
                let com = unsafe {
                    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
                    CoInitializeEx(None, COINIT_MULTITHREADED)
                };
                let mut wait = INTERVAL;
                while let Err(RecvTimeoutError::Timeout) = rx.recv_timeout(wait) {
                    let Some(pts_ns) = clock.current_pts_ns() else {
                        if clock.is_stopped() {
                            break;
                        }
                        wait = Duration::from_millis(50);
                        continue;
                    };
                    #[cfg(target_os = "macos")]
                    let result = objc2::rc::autoreleasepool(|_| repeat(pts_ns));
                    #[cfg(target_os = "windows")]
                    let result = repeat(pts_ns);
                    match result {
                        Ok(delay) => wait = delay,
                        Err(err) => {
                            log::warn!("窗口补帧失败: {err:#}");
                            break;
                        }
                    }
                }
                #[cfg(target_os = "windows")]
                if com.is_ok() {
                    unsafe { windows::Win32::System::Com::CoUninitialize() };
                }
            })?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }

    // Called under the same lock as incoming frames. A newer sample wins the race.
    pub fn next_delay(last_pts_ns: Option<u64>, now_ns: u64) -> Duration {
        let elapsed = last_pts_ns.map_or(0, |last| now_ns.saturating_sub(last));
        INTERVAL.saturating_sub(Duration::from_nanos(elapsed))
    }
}

impl Drop for VideoHeartbeat {
    fn drop(&mut self) {
        let _ = self.stop.try_send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_repeat_an_existing_frame_after_half_a_second() {
        assert_eq!(VideoHeartbeat::next_delay(None, 600_000_000), INTERVAL);
        assert_eq!(
            VideoHeartbeat::next_delay(Some(0), 500_000_000),
            Duration::ZERO
        );
        assert_eq!(
            VideoHeartbeat::next_delay(Some(300_000_000), 500_000_000),
            Duration::from_millis(300)
        );
        assert_eq!(
            VideoHeartbeat::next_delay(Some(510_000_000), 500_000_000),
            INTERVAL
        );
    }
}

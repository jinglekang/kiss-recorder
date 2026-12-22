use parking_lot::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

const STATE_RUNNING: u8 = 0;
const STATE_PAUSED: u8 = 1;
const STATE_STOPPED: u8 = 2;
const STATE_WAITING_FOR_VIDEO: u8 = 3;

#[derive(Default)]
struct Timeline {
    start: Option<Instant>,
    frozen_at: Option<Instant>,
    video_origin_ns: Option<u64>,
    last_video_pts_ns: u64,
}

/// The audio callbacks only need the atomic running flag. Timeline changes and video
/// timestamps share a lock so a resume cannot publish a partially updated origin.
pub struct RecordingClock {
    state: AtomicU8,
    timeline: Mutex<Timeline>,
}

impl RecordingClock {
    pub fn new() -> Self {
        Self {
            state: AtomicU8::new(STATE_RUNNING),
            timeline: Mutex::new(Timeline {
                start: Some(Instant::now()),
                ..Default::default()
            }),
        }
    }

    /// Device initialization can take seconds. Start audio and elapsed time with video.
    pub fn for_capture() -> Self {
        Self {
            state: AtomicU8::new(STATE_WAITING_FOR_VIDEO),
            timeline: Mutex::default(),
        }
    }

    #[inline]
    pub fn is_running(&self) -> bool {
        self.state.load(Ordering::Acquire) == STATE_RUNNING
    }

    #[inline]
    pub fn is_paused(&self) -> bool {
        self.state.load(Ordering::Acquire) == STATE_PAUSED
    }

    #[inline]
    pub fn is_stopped(&self) -> bool {
        self.state.load(Ordering::Acquire) == STATE_STOPPED
    }

    /// 暂停录制：冻结有效计时，采集层在 `is_paused()` 期间直接丢弃到来的原始音视频帧
    pub fn pause(&self) {
        self.pause_at(Instant::now());
    }

    pub fn pause_at(&self, now: Instant) {
        let mut timeline = self.timeline.lock();
        if !self.is_stopped() && !self.is_paused() {
            timeline.frozen_at = Some(now);
            self.state.store(STATE_PAUSED, Ordering::Release);
        }
    }

    pub fn resume(&self) {
        self.resume_at(Instant::now());
    }

    pub fn resume_at(&self, now: Instant) {
        let mut timeline = self.timeline.lock();
        if !self.is_paused() {
            return;
        }
        if let Some(paused_at) = timeline.frozen_at.take() {
            let pause = now.saturating_duration_since(paused_at);
            if let Some(start) = &mut timeline.start {
                *start += pause;
            }
            if let Some(origin) = &mut timeline.video_origin_ns {
                *origin = origin.saturating_add(pause.as_nanos() as u64);
            }
        }
        let state = if timeline.start.is_some() {
            STATE_RUNNING
        } else {
            STATE_WAITING_FOR_VIDEO
        };
        self.state.store(state, Ordering::Release);
    }

    pub fn stop(&self) {
        let mut timeline = self.timeline.lock();
        timeline.frozen_at.get_or_insert_with(Instant::now);
        self.state.store(STATE_STOPPED, Ordering::Release);
    }

    pub fn elapsed(&self) -> Duration {
        self.elapsed_at(Instant::now())
    }

    pub fn elapsed_at(&self, now: Instant) -> Duration {
        let timeline = self.timeline.lock();
        let Some(start) = timeline.start else {
            return Duration::ZERO;
        };
        timeline
            .frozen_at
            .unwrap_or(now)
            .min(now)
            .saturating_duration_since(start)
    }

    pub fn current_pts_ns(&self) -> Option<u64> {
        let timeline = self.timeline.lock();
        if !self.is_running() {
            return None;
        }
        Some(timeline.start?.elapsed().as_nanos() as u64)
    }

    pub fn map_video_hw_pts_ns(&self, raw_hw_ns: u64) -> Option<u64> {
        let mut timeline = self.timeline.lock();
        if self.is_stopped() || self.is_paused() {
            return None;
        }
        let Some(origin) = timeline.video_origin_ns else {
            timeline.video_origin_ns = Some(raw_hw_ns);
            timeline.start.get_or_insert_with(Instant::now);
            self.state.store(STATE_RUNNING, Ordering::Release);
            return Some(0);
        };
        let candidate = raw_hw_ns.saturating_sub(origin);
        if candidate <= timeline.last_video_pts_ns {
            timeline.last_video_pts_ns = timeline.last_video_pts_ns.saturating_add(1_000);
        } else {
            timeline.last_video_pts_ns = candidate;
        }
        Some(timeline.last_video_pts_ns)
    }
}

impl Default for RecordingClock {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_before_first_frame_does_not_shift_the_video_origin() {
        for clock in [RecordingClock::new(), RecordingClock::for_capture()] {
            let t0 = Instant::now();
            clock.pause_at(t0);
            assert_eq!(clock.map_video_hw_pts_ns(1), None);
            clock.resume_at(t0 + Duration::from_secs(2));
            assert_eq!(clock.map_video_hw_pts_ns(10_000_000_000), Some(0));
            assert_eq!(clock.map_video_hw_pts_ns(10_033_000_000), Some(33_000_000));
            assert_eq!(
                clock.map_video_hw_pts_ns(11_000_000_000),
                Some(1_000_000_000)
            );
        }
    }

    #[test]
    fn capture_waits_for_video_and_stays_frozen_after_stop() {
        let clock = RecordingClock::for_capture();
        assert!(!clock.is_running());
        assert_eq!(clock.elapsed(), Duration::ZERO);
        assert_eq!(clock.current_pts_ns(), None);
        assert_eq!(clock.map_video_hw_pts_ns(0), Some(0));
        assert!(clock.is_running());
        clock.pause();
        let elapsed = clock.elapsed();
        clock.stop();
        clock.resume();
        assert!(clock.is_stopped());
        assert_eq!(
            clock.elapsed_at(Instant::now() + Duration::from_secs(5)),
            elapsed
        );
        assert_eq!(clock.map_video_hw_pts_ns(1), None);
    }

    #[test]
    fn test_pause_resume_pts_continuity() {
        let clock = RecordingClock::new();
        let t0 = clock.timeline.lock().start.unwrap();

        // 录制前 2 秒
        assert_eq!(clock.map_video_hw_pts_ns(1_000_000_000), Some(0));
        assert_eq!(
            clock.map_video_hw_pts_ns(3_000_000_000),
            Some(2_000_000_000)
        );

        // 第 2 秒暂停，持续暂停 5 秒
        clock.pause_at(t0 + Duration::from_secs(2));
        assert!(clock.is_paused());
        assert_eq!(clock.map_video_hw_pts_ns(5_000_000_000), None);
        assert_eq!(
            clock.elapsed_at(t0 + Duration::from_secs(6)),
            Duration::from_secs(2)
        );

        // 第 7 秒恢复
        clock.resume_at(t0 + Duration::from_secs(7));
        assert!(clock.is_running());

        // 第 7.5 秒到来的一帧（原始硬件时间 8.5s，起点 1.0s，暂停 5.0s -> 有效 PTS 应为 2.5s）
        assert_eq!(
            clock.map_video_hw_pts_ns(8_500_000_000),
            Some(2_500_000_000)
        );
    }
}

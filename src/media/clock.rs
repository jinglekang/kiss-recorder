use parking_lot::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const STATE_RUNNING: u8 = 0;
const STATE_PAUSED: u8 = 1;
const STATE_STOPPED: u8 = 2;

/// 全局单调录制时钟：统一管理视频与双音频流的 PTS 时间基准，保证任意次暂停/恢复后严格音画同步
pub struct RecordingClock {
    start_instant: Instant,
    state: AtomicU8,
    accumulated_pause_ns: AtomicU64,
    pause_started_at: Mutex<Option<Instant>>,
    /// 首个硬件帧时间戳锚点（用于将 WGC QPC / ScreenCaptureKit CMTime 对齐到 0 起点）
    video_hw_origin_ns: AtomicU64,
    video_hw_origin_set: AtomicU8,
    last_emitted_video_pts_ns: AtomicU64,
}

impl RecordingClock {
    pub fn new() -> Self {
        Self {
            start_instant: Instant::now(),
            state: AtomicU8::new(STATE_RUNNING),
            accumulated_pause_ns: AtomicU64::new(0),
            pause_started_at: Mutex::new(None),
            video_hw_origin_ns: AtomicU64::new(0),
            video_hw_origin_set: AtomicU8::new(0),
            last_emitted_video_pts_ns: AtomicU64::new(0),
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
        let mut guard = self.pause_started_at.lock();
        if self
            .state
            .compare_exchange(
                STATE_RUNNING,
                STATE_PAUSED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            *guard = Some(now);
        }
    }

    /// 恢复录制：累加本次暂停耗时，后续所有音视频 PTS 自动扣除该区间
    pub fn resume(&self) {
        self.resume_at(Instant::now());
    }

    pub fn resume_at(&self, now: Instant) {
        let mut guard = self.pause_started_at.lock();
        if self.state.load(Ordering::Acquire) == STATE_PAUSED {
            if let Some(paused_at) = guard.take() {
                let delta_ns = now.saturating_duration_since(paused_at).as_nanos() as u64;
                self.accumulated_pause_ns
                    .fetch_add(delta_ns, Ordering::AcqRel);
            }
            self.state.store(STATE_RUNNING, Ordering::Release);
        }
    }

    pub fn stop(&self) {
        let now = Instant::now();
        let mut guard = self.pause_started_at.lock();
        if let Some(paused_at) = guard.take() {
            let delta_ns = now.saturating_duration_since(paused_at).as_nanos() as u64;
            self.accumulated_pause_ns
                .fetch_add(delta_ns, Ordering::AcqRel);
        }
        self.state.store(STATE_STOPPED, Ordering::Release);
    }

    /// 获取当前有效录制时长（已扣除所有暂停区间，暂停态下数值保持静止）
    pub fn elapsed(&self) -> Duration {
        self.elapsed_at(Instant::now())
    }

    pub fn elapsed_at(&self, now: Instant) -> Duration {
        let raw_ns = now
            .saturating_duration_since(self.start_instant)
            .as_nanos() as u64;
        let mut paused_ns = self.accumulated_pause_ns.load(Ordering::Acquire);
        if self.is_paused()
            && let Some(paused_at) = *self.pause_started_at.lock()
        {
            paused_ns = paused_ns
                .saturating_add(now.saturating_duration_since(paused_at).as_nanos() as u64);
        }
        Duration::from_nanos(raw_ns.saturating_sub(paused_ns))
    }

    /// 获取基于系统单调时钟的当前有效 PTS（纳秒）；若处于暂停或停止态则返回 `None`
    pub fn current_pts_ns(&self) -> Option<u64> {
        if !self.is_running() {
            return None;
        }
        Some(self.elapsed().as_nanos() as u64)
    }

    /// 将采集硬件时间戳（如 WGC QPC 100ns 或 ScreenCaptureKit `CMTime` ns）投影为连续单调的视频 PTS（纳秒）
    pub fn map_video_hw_pts_ns(&self, raw_hw_ns: u64) -> Option<u64> {
        if !self.is_running() {
            return None;
        }
        if self
            .video_hw_origin_set
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            self.video_hw_origin_ns.store(raw_hw_ns, Ordering::Release);
            self.last_emitted_video_pts_ns.store(0, Ordering::Release);
            return Some(0);
        }

        let origin = self.video_hw_origin_ns.load(Ordering::Acquire);
        let paused = self.accumulated_pause_ns.load(Ordering::Acquire);
        let candidate = raw_hw_ns.saturating_sub(origin).saturating_sub(paused);

        // 保证严格单调递增（防止暂停恢复临界点出现相同或微幅回退 PTS 导致硬编器丢帧报错）
        let mut prev = self.last_emitted_video_pts_ns.load(Ordering::Acquire);
        loop {
            let next = if candidate <= prev {
                prev + 1_000 // +1 微秒最小步进保护
            } else {
                candidate
            };
            match self.last_emitted_video_pts_ns.compare_exchange_weak(
                prev,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(next),
                Err(actual) => prev = actual,
            }
        }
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
    fn test_pause_resume_pts_continuity() {
        let clock = RecordingClock::new();
        let t0 = clock.start_instant;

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

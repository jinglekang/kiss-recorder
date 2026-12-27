/// 应用生命周期状态机。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecorderPhase {
    /// 空闲态：主控小面板可见，托盘为常规图标。
    Idle,
    /// 等待系统授权期间，禁止重入录制和麦克风开关。
    Authorizing,
    /// 窗口点选遮罩激活中。
    PickingWindow,
    /// 矩形拖拽遮罩激活中。
    PickingRegion,
    Starting,
    /// 正在录制中：主面板隐藏，右上角悬浮胶囊和托盘红点可见。
    Recording,
    /// 录制已暂停。
    Paused,
    /// 正在刷入编码尾帧并封包 MP4。
    Finalizing,
}

impl RecorderPhase {
    pub(crate) fn can_begin_recording(self) -> bool {
        matches!(self, Self::Idle | Self::PickingWindow | Self::PickingRegion)
    }

    /// Closing the HUD while it is opening must also cancel the queued start.
    pub(crate) fn cancel_start(&mut self) -> bool {
        if *self != Self::Starting {
            return false;
        }
        *self = Self::Idle;
        true
    }
}

pub(crate) fn is_current_start(phase: RecorderPhase, expected: u64, current: u64) -> bool {
    phase == RecorderPhase::Starting && expected == current
}

pub(crate) fn can_start_session<W: Copy + Eq>(
    phase: RecorderPhase,
    expected: Option<W>,
    current: Option<W>,
    live: bool,
) -> bool {
    phase == RecorderPhase::Starting && expected.is_some() && expected == current && live
}

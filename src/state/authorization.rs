//! Platform-independent authorization policy used by the real coordinator.
//! Window identities are generic so tests need neither GPUI nor a TCC database.
use super::RecorderPhase;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Permission {
    Screen,
    Microphone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RequestId(u64);

struct Pending<W> {
    id: RequestId,
    permission: Permission,
    launcher: Option<W>,
    bound: bool,
}

pub(crate) struct Authorization<W> {
    next_id: u64,
    pending: Option<Pending<W>>,
}

impl<W> Default for Authorization<W> {
    fn default() -> Self {
        Self {
            next_id: 0,
            pending: None,
        }
    }
}

impl<W: Copy + Eq> Authorization<W> {
    pub fn begin(
        &mut self,
        phase: &mut RecorderPhase,
        permission: Permission,
    ) -> Option<RequestId> {
        // Keep an outstanding OS request serialized even after its window closes.
        // TCC requests cannot be cancelled; their eventual result must be drained.
        if *phase != RecorderPhase::Idle || self.pending.is_some() {
            return None;
        }
        self.next_id = self.next_id.checked_add(1)?;
        let id = RequestId(self.next_id);
        self.pending = Some(Pending {
            id,
            permission,
            launcher: None,
            bound: false,
        });
        *phase = RecorderPhase::Authorizing;
        Some(id)
    }

    pub fn bind_launcher(&mut self, id: RequestId, launcher: W) -> bool {
        let Some(pending) = self.pending.as_mut().filter(|p| p.id == id) else {
            return false;
        };
        // A replacement window must never adopt a previous window's request.
        if pending.bound {
            return false;
        }
        pending.launcher = Some(launcher);
        pending.bound = true;
        true
    }

    pub fn launcher(
        &self,
        id: RequestId,
        phase: RecorderPhase,
        current: Option<W>,
        live: bool,
    ) -> Option<W> {
        let pending = self.pending.as_ref().filter(|p| p.id == id)?;
        (phase == RecorderPhase::Authorizing && live && pending.launcher == current)
            .then_some(pending.launcher)
            .flatten()
    }

    pub fn finish(
        &mut self,
        id: RequestId,
        phase: &mut RecorderPhase,
        granted: bool,
        current: Option<W>,
        live: bool,
    ) -> Option<Permission> {
        // A duplicate or stale completion cannot reset a successor's phase.
        let pending = self.pending.as_ref().filter(|p| p.id == id)?;
        let action = (granted && self.launcher(id, *phase, current, live).is_some())
            .then_some(pending.permission);
        self.pending = None;
        if *phase == RecorderPhase::Authorizing {
            *phase = RecorderPhase::Idle;
        }
        action
    }

    /// Closing the authorizing launcher cancels continuation, not the OS request.
    pub fn close_launcher(&mut self, launcher: W) {
        if let Some(pending) = &mut self.pending
            && pending.launcher == Some(launcher)
        {
            pending.launcher = None;
        }
    }
}

/// No prompt: restoring preferences must not ask for permission at startup.
pub(crate) fn restore_microphone(enabled: bool, granted: bool) -> bool {
    enabled && granted
}

/// Check before querying SCK content or creating the encoder/output file.
pub(crate) fn capture_permission_error(
    record_mic: bool,
    screen: bool,
    mic: bool,
) -> Option<&'static str> {
    if !screen {
        Some("录屏权限已失效，请在系统设置中授权后重试。")
    } else if record_mic && !mic {
        Some("麦克风权限已失效，请重新开启麦克风或关闭麦克风录制。")
    } else {
        None
    }
}

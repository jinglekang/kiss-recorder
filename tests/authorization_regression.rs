//! The production policy, without GPUI, hardware, preferences, or TCC side effects.
//! Also runnable directly: rustc --edition=2024 --test tests/authorization_regression.rs
#[path = "../src/state/phase.rs"]
mod phase;
use phase::{RecorderPhase, can_start_session, is_current_start};
#[path = "../src/state/authorization.rs"]
mod authorization;
use authorization::{Authorization, Permission, RequestId, capture_permission_error, restore_microphone};

const ALL_PHASES: [RecorderPhase; 8] = [
    RecorderPhase::Idle,
    RecorderPhase::Authorizing,
    RecorderPhase::PickingWindow,
    RecorderPhase::PickingRegion,
    RecorderPhase::Starting,
    RecorderPhase::Recording,
    RecorderPhase::Paused,
    RecorderPhase::Finalizing,
];

fn request(permission: Permission) -> (Authorization<u64>, RecorderPhase, RequestId) {
    let mut auth = Authorization::default();
    let mut phase = RecorderPhase::Idle;
    let id = auth.begin(&mut phase, permission).unwrap();
    assert!(auth.bind_launcher(id, 10));
    (auth, phase, id)
}

#[test]
fn only_idle_can_begin_permission_request() {
    for initial in ALL_PHASES {
        for permission in [Permission::Screen, Permission::Microphone] {
            let mut auth = Authorization::<u64>::default();
            let mut phase = initial;
            let id = auth.begin(&mut phase, permission);
            assert_eq!(id.is_some(), initial == RecorderPhase::Idle);
            assert_eq!(phase, if id.is_some() { RecorderPhase::Authorizing } else { initial });
        }
    }
}

#[test]
fn button_hotkey_and_tray_reentry_cannot_replace_pending_request() {
    let (mut auth, mut phase, id) = request(Permission::Screen);
    for _ in 0..3 {
        assert_eq!(auth.begin(&mut phase, Permission::Screen), None);
        assert_eq!(auth.begin(&mut phase, Permission::Microphone), None);
    }
    assert_eq!(auth.finish(id, &mut phase, true, Some(10), true), Some(Permission::Screen));
}

#[test]
fn denial_is_idle_and_retry_requires_a_new_user_request() {
    for permission in [Permission::Screen, Permission::Microphone] {
        let (mut auth, mut phase, id) = request(permission);
        assert_eq!(auth.launcher(id, phase, Some(10), true), Some(10));
        assert_eq!(phase, RecorderPhase::Authorizing); // Settings prompt still pending.
        assert_eq!(auth.begin(&mut phase, permission), None);
        assert_eq!(auth.finish(id, &mut phase, false, Some(10), true), None);
        assert_eq!(phase, RecorderPhase::Idle);
        let retry = auth.begin(&mut phase, permission).unwrap();
        assert_ne!(retry, id);
        assert!(auth.bind_launcher(retry, 10));
        assert_eq!(auth.finish(retry, &mut phase, true, Some(10), true), Some(permission));
    }
}

#[test]
fn microphone_grant_returns_only_enable_microphone_action() {
    let (mut auth, mut phase, id) = request(Permission::Microphone);
    assert_eq!(auth.finish(id, &mut phase, true, Some(10), true), Some(Permission::Microphone));
    assert_eq!(phase, RecorderPhase::Idle);
}

#[test]
fn screen_grant_returns_only_screen_action() {
    let (mut auth, mut phase, id) = request(Permission::Screen);
    assert_eq!(auth.finish(id, &mut phase, true, Some(10), true), Some(Permission::Screen));
    assert_eq!(phase, RecorderPhase::Idle);
}

#[test]
fn close_during_request_does_not_continue_on_grant_or_denial() {
    for permission in [Permission::Screen, Permission::Microphone] {
        for granted in [false, true] {
            let (mut auth, mut phase, id) = request(permission);
            auth.close_launcher(10);
            assert_eq!(auth.launcher(id, phase, None, false), None);
            assert_eq!(auth.finish(id, &mut phase, granted, None, false), None);
            assert_eq!(phase, RecorderPhase::Idle);
            assert!(auth.begin(&mut phase, permission).is_some());
        }
    }
}

#[test]
fn close_and_reopen_cannot_adopt_old_permission_request() {
    for permission in [Permission::Screen, Permission::Microphone] {
        let (mut auth, mut phase, id) = request(permission);
        auth.close_launcher(10);
        // Window 20 exists, but did not initiate this request.
        assert!(!auth.bind_launcher(id, 20));
        assert_eq!(auth.launcher(id, phase, Some(20), true), None);
        assert_eq!(auth.begin(&mut phase, permission), None); // Drain original TCC request first.
        assert_eq!(auth.finish(id, &mut phase, true, Some(20), true), None);
        assert_eq!(phase, RecorderPhase::Idle);
    }
}

#[test]
fn dead_or_replaced_window_is_rejected_even_without_close_notification() {
    for (current, live) in [(Some(10), false), (Some(20), true), (None, false)] {
        let (mut auth, mut phase, id) = request(Permission::Screen);
        assert_eq!(auth.launcher(id, phase, current, live), None);
        assert_eq!(auth.finish(id, &mut phase, true, current, live), None);
        assert_eq!(phase, RecorderPhase::Idle);
    }
}

#[test]
fn closing_an_unrelated_window_does_not_cancel_request() {
    let (mut auth, mut phase, id) = request(Permission::Screen);
    auth.close_launcher(20);
    assert_eq!(auth.finish(id, &mut phase, true, Some(10), true), Some(Permission::Screen));
}

#[test]
fn close_while_denial_prompt_is_open_returns_idle_without_action() {
    let (mut auth, mut phase, id) = request(Permission::Microphone);
    assert_eq!(auth.launcher(id, phase, Some(10), true), Some(10));
    auth.close_launcher(10);
    assert_eq!(auth.finish(id, &mut phase, false, None, false), None);
    assert_eq!(phase, RecorderPhase::Idle);
}

#[test]
fn tray_launch_waits_for_a_window_before_permission_continuation() {
    let mut auth = Authorization::default();
    let mut phase = RecorderPhase::Idle;
    let id = auth.begin(&mut phase, Permission::Screen).unwrap();
    assert_eq!(auth.launcher(id, phase, None, false), None);
    assert!(auth.bind_launcher(id, 30));
    assert_eq!(auth.finish(id, &mut phase, true, Some(30), true), Some(Permission::Screen));
}

#[test]
fn launcher_creation_failure_does_not_leave_authorizing_stuck() {
    let mut auth = Authorization::<u64>::default();
    let mut phase = RecorderPhase::Idle;
    let id = auth.begin(&mut phase, Permission::Screen).unwrap();
    assert_eq!(auth.finish(id, &mut phase, false, None, false), None);
    assert_eq!(phase, RecorderPhase::Idle);
    assert!(auth.begin(&mut phase, Permission::Screen).is_some());
}

#[test]
fn unbound_request_cannot_continue_even_when_an_unrelated_launcher_exists() {
    let mut auth = Authorization::<u64>::default();
    let mut phase = RecorderPhase::Idle;
    let id = auth.begin(&mut phase, Permission::Screen).unwrap();
    assert_eq!(auth.finish(id, &mut phase, true, Some(20), true), None);
    assert_eq!(phase, RecorderPhase::Idle);
}

#[test]
fn binding_cannot_replace_original_window() {
    let (mut auth, mut phase, id) = request(Permission::Screen);
    assert!(!auth.bind_launcher(id, 20));
    assert_eq!(auth.finish(id, &mut phase, true, Some(10), true), Some(Permission::Screen));
}

#[test]
fn duplicate_completion_cannot_reset_recording() {
    let (mut auth, mut phase, id) = request(Permission::Screen);
    assert_eq!(auth.finish(id, &mut phase, true, Some(10), true), Some(Permission::Screen));
    phase = RecorderPhase::Recording;
    assert_eq!(auth.finish(id, &mut phase, true, Some(10), true), None);
    assert_eq!(phase, RecorderPhase::Recording);
}

#[test]
fn stale_completion_cannot_reset_successor_authorization() {
    let (mut auth, mut phase, old) = request(Permission::Screen);
    auth.finish(old, &mut phase, false, Some(10), true);
    let new = auth.begin(&mut phase, Permission::Microphone).unwrap();
    assert!(auth.bind_launcher(new, 20));
    assert!(!auth.bind_launcher(old, 10));
    assert_eq!(auth.launcher(old, phase, Some(20), true), None);
    assert_eq!(auth.finish(old, &mut phase, true, Some(20), true), None);
    assert_eq!(phase, RecorderPhase::Authorizing);
    assert_eq!(auth.finish(new, &mut phase, true, Some(20), true), Some(Permission::Microphone));
}

#[test]
fn completion_in_another_phase_never_enables_or_starts_anything() {
    for next in ALL_PHASES.into_iter().filter(|p| *p != RecorderPhase::Authorizing) {
        let (mut auth, _, id) = request(Permission::Screen);
        let mut phase = next;
        assert_eq!(auth.finish(id, &mut phase, true, Some(10), true), None);
        assert_eq!(phase, next);
    }
}

#[test]
fn startup_restores_mic_only_with_existing_permission() {
    for (saved, permitted, expected) in [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (true, true, true),
    ] {
        assert_eq!(restore_microphone(saved, permitted), expected);
    }
}

#[test]
fn screen_revocation_blocks_capture_regardless_of_audio_configuration() {
    for record_mic in [false, true] {
        for mic in [false, true] {
            let error = capture_permission_error(record_mic, false, mic).unwrap();
            assert!(error.contains("录屏权限"));
        }
    }
}

#[test]
fn mic_revocation_blocks_only_recordings_that_requested_microphone() {
    assert!(capture_permission_error(true, true, false).unwrap().contains("麦克风权限"));
    assert_eq!(capture_permission_error(false, true, false), None);
    assert_eq!(capture_permission_error(false, true, true), None);
    assert_eq!(capture_permission_error(true, true, true), None);
}

#[test]
fn grant_does_not_override_a_fresh_revocation_check() {
    let (mut auth, mut phase, id) = request(Permission::Screen);
    // OS reply is true, but a fresh preflight reports a revoked permission.
    let reply = true;
    let preflight = false;
    assert_eq!(auth.finish(id, &mut phase, reply && preflight, Some(10), true), None);
    assert_eq!(phase, RecorderPhase::Idle);
}

#[test]
fn closing_starting_hud_cancels_queued_session_start() {
    let mut phase = RecorderPhase::Starting;
    assert!(phase.cancel_start());
    // Native removal can be deferred; even a still-live HUD must not start.
    assert!(!can_start_session(phase, Some(10), Some(10), true));
    assert_eq!(phase, RecorderPhase::Idle);
    assert!(!phase.cancel_start());
}

#[test]
fn only_starting_phase_can_be_cancelled_as_a_pending_start() {
    for initial in ALL_PHASES {
        let mut phase = initial;
        assert_eq!(phase.cancel_start(), initial == RecorderPhase::Starting);
        assert_eq!(phase, if initial == RecorderPhase::Starting { RecorderPhase::Idle } else { initial });
    }
}

#[test]
fn session_start_requires_exact_live_hud_and_starting_phase() {
    use RecorderPhase::*;
    for (phase, expected, current, live, allowed) in [
        (Starting, Some(10), Some(10), true, true),
        (Starting, Some(10), Some(10), false, false),
        (Starting, Some(10), Some(20), true, false),
        (Starting, None, None, true, false),
        (Idle, Some(10), Some(10), true, false),
        (Authorizing, Some(10), Some(10), true, false),
        (PickingWindow, Some(10), Some(10), true, false),
        (PickingRegion, Some(10), Some(10), true, false),
        (Recording, Some(10), Some(10), true, false),
        (Paused, Some(10), Some(10), true, false),
        (Finalizing, Some(10), Some(10), true, false),
    ] {
        assert_eq!(can_start_session(phase, expected, current, live), allowed);
    }
}

#[test]
fn old_hud_creation_success_or_error_cannot_mutate_successor() {
    for phase in ALL_PHASES {
        assert!(!is_current_start(phase, 1, 2));
        assert_eq!(is_current_start(phase, 2, 2), phase == RecorderPhase::Starting);
    }
}

#[test]
fn duplicate_begin_recording_is_rejected_in_busy_phases() {
    use RecorderPhase::*;
    for (phase, allowed) in [
        (Idle, true),
        (PickingWindow, true),
        (PickingRegion, true),
        (Authorizing, false),
        (Starting, false),
        (Recording, false),
        (Paused, false),
        (Finalizing, false),
    ] {
        assert_eq!(phase.can_begin_recording(), allowed);
    }
}

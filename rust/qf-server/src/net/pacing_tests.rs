use super::{PacingAction, pacing_action_for_remaining, server_pacing_action};
use qf_protocol::MonoTime;
use std::time::Duration;

#[test]
fn sleep_starts_only_after_the_platform_quantum() {
    for quantum in [Duration::from_millis(2), Duration::from_millis(16)] {
        assert_eq!(
            pacing_action_for_remaining(quantum, quantum),
            PacingAction::Yield
        );
        assert_eq!(
            pacing_action_for_remaining(quantum + Duration::from_nanos(1), quantum),
            PacingAction::Sleep(Duration::from_nanos(1))
        );
    }
}

#[test]
fn pacing_uses_the_earliest_deadline_and_preserves_a_spin_guard() {
    let now = MonoTime(Duration::from_millis(10));
    #[cfg(windows)]
    let expected = PacingAction::Sleep(Duration::from_millis(4));
    #[cfg(not(windows))]
    let expected = PacingAction::Sleep(Duration::from_millis(18));
    assert_eq!(
        server_pacing_action(
            now,
            [
                MonoTime(Duration::from_millis(40)),
                MonoTime(Duration::from_millis(30))
            ]
        ),
        expected
    );
    assert_eq!(
        pacing_action_for_remaining(Duration::from_micros(100), Duration::from_millis(2)),
        PacingAction::Spin
    );
    assert_eq!(
        pacing_action_for_remaining(Duration::from_micros(101), Duration::from_millis(2)),
        PacingAction::Yield
    );
}

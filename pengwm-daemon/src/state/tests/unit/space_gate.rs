use super::*;

#[test]
fn poll_throttle_respects_idle_limbo_and_settle_intervals() {
    let mut gate = SpaceGate::default();
    let t0 = Instant::now();
    assert!(gate.begin_poll(t0, false));
    // Idle on Desktop 1: throttled to 2 s.
    assert!(!gate.begin_poll(t0 + Duration::from_millis(100), false));
    assert!(!gate.begin_poll(t0 + Duration::from_millis(1999), false));
    assert!(gate.begin_poll(t0 + Duration::from_millis(50), true));
    assert!(gate.begin_poll(
        t0 + SPACE_IDLE_POLL_INTERVAL + Duration::from_millis(50),
        false
    ));

    // Entering limbo switches immediately to 100 ms polling.
    let snap: SpaceDesktopStates = [(1u32, false)].into_iter().collect();
    let tr = gate.update(Some(&snap), [1u32]);
    assert_eq!(tr.entered, vec![1]);
    let t_limbo = t0 + Duration::from_secs(5);
    assert!(gate.begin_poll(t_limbo, false));
    assert!(!gate.begin_poll(t_limbo + Duration::from_millis(50), false));
    assert!(gate.begin_poll(t_limbo + SPACE_LIMBO_POLL_INTERVAL, false));

    // Arming settle keeps 100 ms polling for 1 s, then reverts to 2 s.
    let desktop1: SpaceDesktopStates = [(1u32, true)].into_iter().collect();
    gate.update(Some(&desktop1), [1u32]);
    let t_notify = t0 + Duration::from_secs(10);
    gate.arm_settle(t_notify);
    assert!(gate.begin_poll(t_notify, true));
    assert!(!gate.begin_poll(t_notify + Duration::from_millis(50), false));
    assert!(gate.begin_poll(t_notify + Duration::from_millis(100), false));
    assert!(!gate.begin_poll(t_notify + SPACE_SETTLE_WINDOW, false));
    assert!(gate.begin_poll(
        t_notify + Duration::from_millis(100) + SPACE_IDLE_POLL_INTERVAL,
        false
    ));
}

#[test]
fn update_tracks_entered_left_and_fails_open_on_none() {
    let mut gate = SpaceGate::default();
    let snap1: SpaceDesktopStates = [(1u32, false), (2u32, true)].into_iter().collect();
    let tr1 = gate.update(Some(&snap1), [1u32, 2u32]);
    assert_eq!(tr1.entered, vec![1]);
    assert!(tr1.left.is_empty());
    assert!(!gate.may_act(1));
    assert!(gate.may_act(2));
    assert!(gate.has_gated_displays());

    let tr_fail = gate.update(None, [1u32, 2u32]);
    assert_eq!(tr_fail.left, vec![1]);
    assert_eq!(tr_fail.fail_open_reason, Some("detector unavailable"));
    assert!(gate.may_act(1));
    assert!(!gate.has_gated_displays());
}

#[test]
fn deferred_hides_partition_keep_drop_hide_and_cancel() {
    let mut gate = SpaceGate::default();
    gate.defer_hide(10, 1);
    gate.defer_hide(11, 2);
    gate.defer_hide(12, 1);
    gate.defer_hide(13, 3);
    gate.cancel_deferred_hide(12);

    let ready = gate.take_ready_deferred_hides(|wid, ws, _| match wid {
        10 => DeferredHideDisposition::Hide,
        11 => DeferredHideDisposition::Keep,
        13 if ws == 3 => DeferredHideDisposition::Drop,
        _ => DeferredHideDisposition::Drop,
    });
    assert_eq!(ready, BTreeMap::from([(1usize, vec![10u64])]));

    // Only window 11 should remain queued.
    let second = gate.take_ready_deferred_hides(|_, _, _| DeferredHideDisposition::Hide);
    assert_eq!(second, BTreeMap::from([(2usize, vec![11u64])]));
}

#[test]
fn update_fast_path_when_no_limbo_and_all_on_first_desktop() {
    let mut gate = SpaceGate::default();
    let snap: SpaceDesktopStates = [(1u32, true), (2u32, true)].into_iter().collect();
    let tr = gate.update(Some(&snap), [1u32, 2u32]);
    assert!(tr.entered.is_empty());
    assert!(tr.left.is_empty());
    assert_eq!(tr.entered.capacity(), 0);
    assert_eq!(tr.left.capacity(), 0);
    assert!(tr.fail_open_reason.is_none());
    assert!(!gate.has_gated_displays());
}

#[test]
fn update_in_place_when_limbo_unchanged_allocates_zero_transitions() {
    let mut gate = SpaceGate::default();
    let snap: SpaceDesktopStates = [(1u32, false), (2u32, true)].into_iter().collect();
    let tr1 = gate.update(Some(&snap), [1u32, 2u32]);
    assert_eq!(tr1.entered, vec![1]);
    assert!(tr1.left.is_empty());

    let tr2 = gate.update(Some(&snap), [1u32, 2u32]);
    assert!(tr2.entered.is_empty());
    assert!(tr2.left.is_empty());
    assert_eq!(tr2.entered.capacity(), 0);
    assert_eq!(tr2.left.capacity(), 0);
    assert!(!gate.may_act(1));
    assert!(gate.may_act(2));
}

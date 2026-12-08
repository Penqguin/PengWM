use super::*;

#[test]
fn poll_throttle_respects_interval_unless_forced() {
    let mut gate = SpaceGate::default();
    let t0 = Instant::now();
    assert!(gate.begin_poll(t0, false));
    assert!(!gate.begin_poll(t0 + Duration::from_millis(50), false));
    assert!(gate.begin_poll(t0 + Duration::from_millis(50), true));
    assert!(gate.begin_poll(t0 + SPACE_POLL_INTERVAL + Duration::from_millis(50), false));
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

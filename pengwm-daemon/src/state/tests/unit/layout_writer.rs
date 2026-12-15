use super::*;
use crate::adapter_test::{Fault, TestAdapter, TestHandle};

const NORMAL_GRACE: Duration = Duration::from_millis(250);
const WAKE_GRACE: Duration = Duration::from_secs(10);

fn target() -> Rect {
    Rect::new(0.0, 0.0, 960.0, 1040.0)
}

fn far() -> Rect {
    Rect::new(500.0, 500.0, 960.0, 1040.0)
}

fn setup_adapter(wids: &[WindowId]) -> (TestHandle, Box<dyn OsAdapter>) {
    let adapter = TestAdapter::new();
    {
        let mut wins = adapter.windows.borrow_mut();
        let mut wpids = adapter.window_pids.borrow_mut();
        for &wid in wids {
            wins.entry(42).or_default().push(wid);
            wpids.insert(wid, 42);
        }
    }
    let handle = TestHandle::new(adapter);
    let os: Box<dyn OsAdapter> = Box::new(handle.shared());
    (handle, os)
}

fn apply_one(
    writer: &mut LayoutWriter,
    wid: WindowId,
    rect: Rect,
    os: &dyn OsAdapter,
    grace: Duration,
    now: Instant,
) -> LayoutEffects {
    let targets = HashMap::from([(wid, rect)]);
    writer.apply(&targets, &HashSet::new(), os, grace, now)
}

#[test]
fn skip_when_already_at_target() {
    let (handle, os) = setup_adapter(&[7]);
    let mut writer = LayoutWriter::new();
    let t = target();
    let now = Instant::now();

    assert_eq!(
        apply_one(&mut writer, 7, t, &*os, NORMAL_GRACE, now),
        LayoutEffects::default()
    );
    assert_eq!(handle.writes(), 1);
    assert_eq!(handle.rect(7), Some(t));

    // Even if OS drifts externally, skip-if-unchanged avoids redundant writes
    // until invalidated.
    handle.inject_rect(7, far());
    apply_one(&mut writer, 7, t, &*os, NORMAL_GRACE, now);
    assert_eq!(handle.writes(), 1);
}

#[test]
fn read_before_write_claims_placed_window_and_falls_through_otherwise() {
    let (handle, os) = setup_adapter(&[7, 8, 9]);
    let mut writer = LayoutWriter::new();
    let t = target();
    let now = Instant::now();

    // 7 already sits at target: read-before-write claims it without writing.
    handle.inject_rect(7, t);
    // 8 sits elsewhere: written. 9 is unreadable: written.
    handle.inject_rect(8, far());
    let targets = HashMap::from([(7, t), (8, t), (9, t)]);
    writer.apply(&targets, &HashSet::new(), &*os, NORMAL_GRACE, now);
    assert_eq!(handle.writes(), 2);

    // Next pass skips all three with zero writes.
    writer.apply(&targets, &HashSet::new(), &*os, NORMAL_GRACE, now);
    assert_eq!(handle.writes(), 2);
}

#[test]
fn pin_strikes_back_off_then_heal_and_cap_stops_retrying() {
    let (handle, os) = setup_adapter(&[7]);
    let mut writer = LayoutWriter::new();
    let t = target();
    let other = Rect::new(960.0, 0.0, 960.0, 1040.0);
    let mut now = Instant::now();
    handle.set_fault(7, Fault::Pinned);
    handle.inject_rect(7, far());

    // Strikes 1..=3: each apply writes and probes fullscreen.
    for strike in 1..=3 {
        let before = handle.writes();
        let effects = apply_one(&mut writer, 7, t, &*os, NORMAL_GRACE, now);
        assert_eq!(handle.writes(), before + 1, "strike {strike}");
        assert_eq!(effects.probe_fullscreen, vec![7]);
    }

    // Backoff active for 15s.
    let backed = handle.writes();
    apply_one(
        &mut writer,
        7,
        t,
        &*os,
        NORMAL_GRACE,
        now + Duration::from_secs(14),
    );
    assert_eq!(handle.writes(), backed);

    // Strike 4 and 5 after backoff expires.
    now += Duration::from_secs(16);
    apply_one(&mut writer, 7, t, &*os, NORMAL_GRACE, now);
    assert_eq!(handle.writes(), backed + 1);

    now += Duration::from_secs(16);
    apply_one(&mut writer, 7, t, &*os, NORMAL_GRACE, now);
    assert_eq!(handle.writes(), backed + 2);

    // At PIN_CAP (5 strikes), even waiting well past PIN_BACKOFF stays quiet.
    now += Duration::from_secs(120);
    apply_one(&mut writer, 7, t, &*os, NORMAL_GRACE, now);
    assert_eq!(handle.writes(), backed + 2);

    // Changed target is a fresh situation: writes immediately and heals when clear.
    handle.clear_fault(7);
    apply_one(&mut writer, 7, other, &*os, NORMAL_GRACE, now);
    assert_eq!(handle.writes(), backed + 3);
    assert_eq!(handle.rect(7), Some(other));

    // Now skip-if-unchanged resumes.
    apply_one(&mut writer, 7, other, &*os, NORMAL_GRACE, now);
    assert_eq!(handle.writes(), backed + 3);
}

#[test]
fn invalidate_keeps_pin_evidence_while_seed_hidden_clears_it() {
    let (handle, os) = setup_adapter(&[7]);
    let mut writer = LayoutWriter::new();
    let t = target();
    let mut now = Instant::now();
    handle.set_fault(7, Fault::Pinned);
    handle.inject_rect(7, far());

    for _ in 1..=3 {
        apply_one(&mut writer, 7, t, &*os, NORMAL_GRACE, now);
        writer.invalidate(7);
    }
    let backed = handle.writes();
    apply_one(&mut writer, 7, t, &*os, NORMAL_GRACE, now);
    assert_eq!(handle.writes(), backed, "backoff holds across invalidate");

    // Hiding resets the placement episode and clears pin backoff.
    now += Duration::from_secs(1);
    writer.seed_hidden(Rect::new(0.0, 1079.0, 1.0, 1.0), [7], now);
    handle.clear_fault(7);
    apply_one(&mut writer, 7, t, &*os, NORMAL_GRACE, now);
    assert_eq!(handle.writes(), backed + 1);
    assert_eq!(handle.rect(7), Some(t));
}

#[test]
fn gone_grace_respects_caller_duration_and_live_readbacks_reset_it() {
    let (handle, os) = setup_adapter(&[7, 8]);
    let mut writer = LayoutWriter::new();
    let t = target();
    let mut now = Instant::now();
    handle.set_fault(7, Fault::Gone);
    handle.set_fault(8, Fault::Gone);

    // Off wake: 250ms untrack fallback.
    let first = apply_one(&mut writer, 7, t, &*os, NORMAL_GRACE, now);
    assert!(first.untrack.is_empty());
    let within = apply_one(
        &mut writer,
        7,
        t,
        &*os,
        NORMAL_GRACE,
        now + Duration::from_millis(200),
    );
    assert!(within.untrack.is_empty());

    // Live readback (Pinned or Drift) resets a stale gone timer.
    handle.set_fault(7, Fault::Pinned);
    handle.inject_rect(7, far());
    apply_one(
        &mut writer,
        7,
        t,
        &*os,
        NORMAL_GRACE,
        now + Duration::from_secs(300),
    );
    handle.set_fault(7, Fault::Gone);
    handle.inject_rect(7, Rect::new(0.0, 0.0, 0.0, 0.0)); // unreadable? wait: Fault::Gone overrides, inject_rect only affects window_rect; remove via os.close_window:
    os.close_window(7);
    let reset = apply_one(
        &mut writer,
        7,
        t,
        &*os,
        NORMAL_GRACE,
        now + Duration::from_secs(301),
    );
    assert!(reset.untrack.is_empty(), "live readback cleared old miss");

    let expired = apply_one(
        &mut writer,
        7,
        t,
        &*os,
        NORMAL_GRACE,
        now + Duration::from_secs(302),
    );
    assert_eq!(expired.untrack, vec![7]);

    // Wake grace (10s): a 1s miss does not untrack, past 10s untracks.
    apply_one(&mut writer, 8, t, &*os, WAKE_GRACE, now);
    now += Duration::from_secs(1);
    assert!(apply_one(&mut writer, 8, t, &*os, WAKE_GRACE, now)
        .untrack
        .is_empty());
    now += Duration::from_secs(10);
    assert_eq!(
        apply_one(&mut writer, 8, t, &*os, WAKE_GRACE, now).untrack,
        vec![8]
    );
}

#[test]
fn drift_and_transient_never_claim_and_arm_throttle() {
    let (handle, os) = setup_adapter(&[7]);
    let mut writer = LayoutWriter::new();
    let t = target();
    let now = Instant::now();
    handle.inject_rect(7, far());
    handle.set_fault(7, Fault::Drift);

    let e1 = apply_one(&mut writer, 7, t, &*os, NORMAL_GRACE, now);
    assert_eq!(e1.probe_fullscreen, vec![7]);
    assert!(writer.throttle_armed(7));

    handle.set_fault(7, Fault::Transient("kAXErrorFailure".into()));
    let e2 = apply_one(&mut writer, 7, t, &*os, NORMAL_GRACE, now);
    assert_eq!(e2.probe_fullscreen, vec![7]);
    assert!(writer.throttle_armed(7));

    handle.clear_fault(7);
    apply_one(&mut writer, 7, t, &*os, NORMAL_GRACE, now);
    assert!(!writer.throttle_armed(7));
    assert_eq!(handle.writes(), 3);
}

#[test]
fn note_displaced_and_sweep_misplaced_enforce_grace_and_skips() {
    let (handle, os) = setup_adapter(&[7, 8, 9, 10]);
    let mut writer = LayoutWriter::new();
    let t = target();
    let other = Rect::new(960.0, 0.0, 960.0, 1040.0);
    let mut now = Instant::now();

    let targets = HashMap::from([(7, t), (8, t), (9, t), (10, t)]);
    writer.apply(&targets, &HashSet::new(), &*os, NORMAL_GRACE, now);
    let writes_initial = handle.writes();

    // Inside DISPLACE_GRACE: displacement neither invalidates nor reads.
    handle.inject_rect(7, far());
    assert_eq!(
        writer.note_displaced(7, Some(far()), now),
        DisplacementCheck { past_grace: false }
    );
    assert!(!writer.sweep_misplaced(&targets, &*os, now, |wid| wid == 10));
    writer.apply(&targets, &HashSet::new(), &*os, NORMAL_GRACE, now);
    assert_eq!(handle.writes(), writes_initial);

    // Past DISPLACE_GRACE: displaced 7 invalidates; 8 matches target; 9 unreadable; 10 skipped.
    now += Duration::from_secs(5);
    os.close_window(9);
    handle.inject_rect(10, far());
    assert!(writer.sweep_misplaced(&targets, &*os, now, |wid| wid == 10));
    writer.apply(&targets, &HashSet::new(), &*os, NORMAL_GRACE, now);
    assert_eq!(handle.writes(), writes_initial + 1);
    assert_eq!(handle.rect(7), Some(t));
    assert_eq!(handle.rect(10), Some(far()));

    // Unsettled target (different rect for 8) triggers re-apply.
    let changed = HashMap::from([(7, t), (8, other), (10, t)]);
    assert!(writer.sweep_misplaced(&changed, &*os, now, |wid| wid == 10));

    // note_displaced with None (unreadable) invalidates placed entries past grace.
    now += Duration::from_secs(5);
    assert_eq!(
        writer.note_displaced(7, None, now),
        DisplacementCheck { past_grace: true }
    );
    assert!(writer.sweep_misplaced(&HashMap::from([(7, t)]), &*os, now, |_| false));
    // Already-invalidated / uncached window still reports past_grace: true.
    assert_eq!(
        writer.note_displaced(7, Some(far()), now),
        DisplacementCheck { past_grace: true }
    );
}

#[test]
fn sweep_misplaced_respects_pin_backoff_until_expiry() {
    let (handle, os) = setup_adapter(&[7]);
    let mut writer = LayoutWriter::new();
    let t = target();
    let mut now = Instant::now();
    handle.set_fault(7, Fault::Pinned);
    handle.inject_rect(7, far());

    for _ in 1..=3 {
        apply_one(&mut writer, 7, t, &*os, NORMAL_GRACE, now);
    }
    let targets = HashMap::from([(7, t)]);
    assert!(!writer.sweep_misplaced(&targets, &*os, now, |_| false));

    now += Duration::from_secs(16);
    assert!(writer.sweep_misplaced(&targets, &*os, now, |_| false));
}

#[test]
fn clear_topology_preserves_gone_grace_while_clear_on_wake_drops_everything() {
    let (handle, os) = setup_adapter(&[7, 8]);
    let mut writer = LayoutWriter::new();
    let t = target();
    let mut now = Instant::now();
    handle.set_fault(7, Fault::Gone);
    handle.set_fault(8, Fault::Transient("boom".into()));

    apply_one(&mut writer, 7, t, &*os, NORMAL_GRACE, now);
    apply_one(&mut writer, 8, t, &*os, NORMAL_GRACE, now);
    assert!(writer.throttle_armed(8));

    writer.clear_topology();
    assert!(!writer.throttle_armed(8));
    // Gone grace timer for 7 survived topology clear.
    now += Duration::from_secs(1);
    assert_eq!(
        apply_one(&mut writer, 7, t, &*os, NORMAL_GRACE, now).untrack,
        vec![7]
    );

    // Wake clear resets gone grace and skip entries too.
    apply_one(&mut writer, 7, t, &*os, NORMAL_GRACE, now);
    writer.clear_on_wake();
    now += Duration::from_secs(1);
    assert!(
        apply_one(&mut writer, 7, t, &*os, NORMAL_GRACE, now)
            .untrack
            .is_empty(),
        "clear_on_wake restarts gone grace"
    );

    writer.forget(8);
    assert!(!writer.throttle_armed(8));
}

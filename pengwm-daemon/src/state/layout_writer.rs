use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use pengwm_core::layout::{
    rects_close, rects_displaced, rects_displaced_of_tile, Rect, WriteOutcome, DISPLACE_GRACE,
    LAYOUT_EPSILON,
};
use pengwm_core::tree::WindowId;

use crate::adapter::OsAdapter;

/// Actions the caller must take after [`LayoutWriter::apply`] completes.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct LayoutEffects {
    /// Writes that were refused or drifted on a still-alive element; the
    /// caller probes whether the window entered native fullscreen.
    pub probe_fullscreen: Vec<WindowId>,
    /// Windows that stayed `Gone` past the caller-supplied `gone_grace`.
    pub untrack: Vec<WindowId>,
}

/// Owns the layout-write and misplaced-sweep funnels across the `OsAdapter`
/// seam: skip-if-unchanged (the Firefox reflow storm), read-before-write
/// claim, post-write grace/epsilon so animation settling does not trip
/// snap-back, gone grace (with caller-supplied wake patience), pin backoff for
/// futile writes, and hidden-rect seeding so switch-back never compares equal
/// to a stale tiled entry.
///
/// Every time-sensitive operation takes an explicit `now: Instant`, so tests
/// drive the exact same interface as production using `TestAdapter` without
/// wall-clock sleep or clock-mutation backdoors.
pub(super) struct LayoutWriter {
    /// Last rect successfully pushed to the OS per window (tiles and hides),
    /// with the write time. Skips redundant writes and anchors `DISPLACE_GRACE`.
    applied_rects: HashMap<WindowId, (Rect, Instant)>,
    /// Last time a transient failure was log-emitted per window. Cleared on
    /// success so a new failure episode logs fresh.
    layout_fail_logged: HashMap<WindowId, Instant>,
    /// First time a tracked window reported `Gone`. Untrack only after staying
    /// missing past the caller's `gone_grace`. Cleared on live readback,
    /// success, destroy, terminate, and wake.
    gone_since: HashMap<WindowId, Instant>,
    /// Consecutive `Pinned` reports per window and target. Cleared on success,
    /// target change, hidden seed, destroy, terminate, topology clear, and wake
    /// — deliberately *not* on `invalidate` (the misplaced sweep sees pinned
    /// windows as displaced on every tick).
    pin_state: HashMap<WindowId, PinState>,
}

impl LayoutWriter {
    /// Consecutive `Pinned` reports before writes back off.
    const PIN_STRIKES: u32 = 3;
    /// How long a pinned window's writes are skipped before the next retry.
    const PIN_BACKOFF: Duration = Duration::from_secs(15);
    /// Total `Pinned` strikes at the same target after which the writer stops
    /// retrying until the target changes or a write lands.
    const PIN_CAP: u32 = 5;

    pub(super) fn new() -> Self {
        Self {
            applied_rects: HashMap::new(),
            layout_fail_logged: HashMap::new(),
            gone_since: HashMap::new(),
            pin_state: HashMap::new(),
        }
    }

    /// Execute one layout pass across `os`: skip unchanged or backed-off
    /// windows, claim already-placed entries with one read-before-write when
    /// uncached, write remaining targets, and classify outcomes into
    /// [`LayoutEffects`].
    pub(super) fn apply(
        &mut self,
        targets: &HashMap<WindowId, Rect>,
        top_edge_tiles: &HashSet<WindowId>,
        os: &dyn OsAdapter,
        gone_grace: Duration,
        now: Instant,
    ) -> LayoutEffects {
        let mut effects = LayoutEffects::default();
        for (&window_id, &target) in targets {
            let actual = if !self.applied_rects.contains_key(&window_id)
                && !self.pin_would_backoff(window_id, target, now)
            {
                os.window_rect(window_id)
            } else {
                None
            };
            if !self.should_write(window_id, target, actual, now) {
                continue;
            }
            let outcome =
                os.set_window_rect(window_id, target, top_edge_tiles.contains(&window_id));
            self.record_outcome(window_id, target, outcome, gone_grace, now, &mut effects);
        }
        effects
    }

    /// Check visible workspace tiles for external displacement past
    /// `DISPLACE_GRACE` and detect unsettled or backoff-expired windows that
    /// need a layout pass. Returns `true` when the caller should re-run
    /// layout on this workspace.
    pub(super) fn sweep_misplaced(
        &mut self,
        targets: &HashMap<WindowId, Rect>,
        os: &dyn OsAdapter,
        now: Instant,
        is_skipped: impl Fn(WindowId) -> bool,
    ) -> bool {
        let mut needs_apply = false;
        for (&window_id, &target) in targets {
            if is_skipped(window_id) {
                continue;
            }
            if let Some(pin) = self.pin_state.get(&window_id) {
                if pin.target != target || !self.pin_backoff_active(window_id, now) {
                    needs_apply = true;
                }
                continue;
            }
            match self.applied_rects.get(&window_id).copied() {
                Some((applied, written_at)) if applied == target => {
                    if now.saturating_duration_since(written_at) < DISPLACE_GRACE {
                        continue;
                    }
                    let Some(actual) = os.window_rect(window_id) else {
                        continue;
                    };
                    if rects_displaced_of_tile(target, actual) {
                        log::info!(
                            "layout_writer: window {} displaced target ({:.0},{:.0} {}x{}) actual ({:.0},{:.0} {}x{}), invalidating",
                            window_id,
                            target.x,
                            target.y,
                            target.width,
                            target.height,
                            actual.x,
                            actual.y,
                            actual.width,
                            actual.height
                        );
                        self.invalidate(window_id);
                        needs_apply = true;
                    }
                }
                _ => needs_apply = true,
            }
        }
        needs_apply
    }

    /// Forget the skip entry so the next layout re-asserts the target.
    /// Leaves `pin_state` intact so pinned windows still reach `PIN_STRIKES`.
    pub(super) fn invalidate(&mut self, window_id: WindowId) {
        self.applied_rects.remove(&window_id);
    }

    /// Drop every entry for a window (destroy / terminate / pop-out paths).
    pub(super) fn forget(&mut self, window_id: WindowId) {
        self.applied_rects.remove(&window_id);
        self.layout_fail_logged.remove(&window_id);
        self.gone_since.remove(&window_id);
        self.pin_state.remove(&window_id);
    }

    /// Drop the whole cache after wake so stale AX refs re-verify and gone
    /// grace + pin counts restart cleanly.
    pub(super) fn clear_on_wake(&mut self) {
        self.applied_rects.clear();
        self.layout_fail_logged.clear();
        self.gone_since.clear();
        self.pin_state.clear();
    }

    /// Drop applied/pin/fail-log state after a topology change while keeping
    /// any pending gone-grace timers intact.
    pub(super) fn clear_topology(&mut self) {
        self.applied_rects.clear();
        self.layout_fail_logged.clear();
        self.pin_state.clear();
    }

    /// Invalidate when a move event genuinely disagrees with our applied rect
    /// outside `DISPLACE_GRACE` (or when unreadable, to re-probe via write).
    pub(super) fn note_displaced(
        &mut self,
        window_id: WindowId,
        actual: Option<Rect>,
        now: Instant,
    ) {
        let (target, written_at) = match self.applied_rects.get(&window_id) {
            Some(v) => *v,
            None => return,
        };
        let displaced = match actual {
            Some(r) => rects_displaced(r, target),
            None => true,
        };
        if displaced && now.saturating_duration_since(written_at) > DISPLACE_GRACE {
            log::debug!(
                "layout_writer: window {} displaced (actual {:?}), invalidating",
                window_id,
                actual
            );
            self.invalidate(window_id);
        }
    }

    /// Record where hidden windows were placed so switch-back does not compare
    /// equal to a stale tiled entry, and clear old tile pin backoff.
    pub(super) fn seed_hidden(
        &mut self,
        rect: Rect,
        window_ids: impl IntoIterator<Item = WindowId>,
        now: Instant,
    ) {
        for wid in window_ids {
            self.applied_rects.insert(wid, (rect, now));
            self.pin_state.remove(&wid);
        }
    }

    /// True when a transient failure was log-emitted and no success has cleared it.
    #[cfg(test)]
    pub(super) fn throttle_armed(&self, window_id: WindowId) -> bool {
        self.layout_fail_logged.contains_key(&window_id)
    }

    fn pin_would_backoff(&self, window_id: WindowId, target: Rect, now: Instant) -> bool {
        self.pin_state
            .get(&window_id)
            .is_some_and(|pin| pin.target == target && self.pin_backoff_active(window_id, now))
    }

    fn pin_backoff_active(&self, window_id: WindowId, now: Instant) -> bool {
        self.pin_state.get(&window_id).is_some_and(|pin| {
            if pin.strikes >= Self::PIN_CAP {
                return true;
            }
            pin.strikes >= Self::PIN_STRIKES
                && now.saturating_duration_since(pin.last_attempt) < Self::PIN_BACKOFF
        })
    }

    fn should_write(
        &mut self,
        window_id: WindowId,
        target: Rect,
        actual: Option<Rect>,
        now: Instant,
    ) -> bool {
        if self.applied_rects.get(&window_id).map(|(r, _)| r) == Some(&target) {
            return false;
        }
        if !self.applied_rects.contains_key(&window_id) {
            if let Some(actual) = actual {
                if rects_close(actual, target, LAYOUT_EPSILON) {
                    self.record_success(window_id, target, now);
                    return false;
                }
            }
        }
        if let Some(pin) = self.pin_state.get(&window_id).copied() {
            if pin.target != target {
                self.pin_state.remove(&window_id);
            } else if self.pin_backoff_active(window_id, now) {
                log::debug!(
                    "layout_writer: window {} pinned, backing off write (retry in {:?})",
                    window_id,
                    Self::PIN_BACKOFF
                );
                return false;
            }
        }
        true
    }

    fn record_success(&mut self, window_id: WindowId, target: Rect, now: Instant) {
        self.applied_rects.insert(window_id, (target, now));
        self.layout_fail_logged.remove(&window_id);
        self.gone_since.remove(&window_id);
        self.pin_state.remove(&window_id);
    }

    fn record_outcome(
        &mut self,
        window_id: WindowId,
        target: Rect,
        outcome: WriteOutcome,
        gone_grace: Duration,
        now: Instant,
        effects: &mut LayoutEffects,
    ) {
        match outcome {
            WriteOutcome::Ok => self.record_success(window_id, target, now),
            WriteOutcome::Pinned { actual, .. } => {
                self.gone_since.remove(&window_id);
                let strikes = match self.pin_state.get(&window_id) {
                    Some(pin) if pin.target == target => pin.strikes + 1,
                    _ => 1,
                };
                self.pin_state.insert(
                    window_id,
                    PinState {
                        strikes,
                        last_attempt: now,
                        target,
                    },
                );
                if strikes == Self::PIN_STRIKES {
                    log::warn!(
                        "layout_writer: window {} pinned at {:?} (target {:?}), backing off — retrying every {:?}",
                        window_id,
                        actual,
                        target,
                        Self::PIN_BACKOFF
                    );
                } else if strikes == Self::PIN_CAP {
                    log::warn!(
                        "layout_writer: window {} pinned at {:?} (target {:?}) for {:?} strikes — giving up until the target changes",
                        window_id,
                        actual,
                        target,
                        Self::PIN_CAP
                    );
                } else {
                    log::debug!(
                        "layout_writer: window {} pinned strike {}/{} (target {:?} actual {:?})",
                        window_id,
                        strikes,
                        Self::PIN_STRIKES,
                        target,
                        actual
                    );
                }
                effects.probe_fullscreen.push(window_id);
            }
            WriteOutcome::Gone => match self.gone_since.get(&window_id) {
                Some(first) if now.saturating_duration_since(*first) >= gone_grace => {
                    log::warn!(
                        "layout_writer: window {} still gone after {:?}, untracking",
                        window_id,
                        gone_grace,
                    );
                    effects.untrack.push(window_id);
                }
                Some(_) => {
                    log::debug!(
                        "layout_writer: window {} missing, within gone grace — keeping",
                        window_id,
                    );
                }
                None => {
                    log::debug!(
                        "layout_writer: window {} missing, starting gone grace — keeping",
                        window_id,
                    );
                    self.gone_since.insert(window_id, now);
                }
            },
            WriteOutcome::Drift { target, actual } => {
                self.gone_since.remove(&window_id);
                self.log_transient(window_id, now, || {
                    format!(
                        "drift did not converge target {:?} actual {:?}",
                        target, actual
                    )
                });
                effects.probe_fullscreen.push(window_id);
            }
            WriteOutcome::Transient(msg) => {
                self.log_transient(window_id, now, || msg);
                effects.probe_fullscreen.push(window_id);
            }
        }
    }

    fn log_transient(&mut self, window_id: WindowId, now: Instant, msg: impl FnOnce() -> String) {
        const FAIL_LOG_THROTTLE: Duration = Duration::from_secs(5);
        let repeat = self
            .layout_fail_logged
            .get(&window_id)
            .is_some_and(|last| now.saturating_duration_since(*last) < FAIL_LOG_THROTTLE);
        if repeat {
            if log::log_enabled!(log::Level::Debug) {
                log::debug!(
                    "layout_writer: write retry failed for window {}: {}",
                    window_id,
                    msg()
                );
            }
        } else {
            log::warn!(
                "layout_writer: write failed for window {}: {} (retrying)",
                window_id,
                msg()
            );
            self.layout_fail_logged.insert(window_id, now);
        }
    }
}

/// Consecutive Pinned reports for one window and target, most recently at
/// `last_attempt`. Keyed per target so a changed target starts fresh.
#[derive(Clone, Copy)]
struct PinState {
    strikes: u32,
    last_attempt: Instant,
    target: Rect,
}

#[cfg(test)]
mod tests {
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
        writer.note_displaced(7, Some(far()), now);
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
        writer.note_displaced(7, None, now);
        assert!(writer.sweep_misplaced(&HashMap::from([(7, t)]), &*os, now, |_| false));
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
}

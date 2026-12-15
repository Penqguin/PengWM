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

/// Whether a `WindowMoved` notification fell outside `DISPLACE_GRACE`,
/// captured before [`LayoutWriter::note_displaced`] invalidates `applied_rects`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DisplacementCheck {
    pub past_grace: bool,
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
                if pin.target != target || !pin.is_backoff_active(now) {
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
    /// outside `DISPLACE_GRACE` (or when unreadable, to re-probe via write),
    /// and report whether the move occurred past `DISPLACE_GRACE` before
    /// clearing the cached write timestamp.
    pub(super) fn note_displaced(
        &mut self,
        window_id: WindowId,
        actual: Option<Rect>,
        now: Instant,
    ) -> DisplacementCheck {
        let Some(&(target, written_at)) = self.applied_rects.get(&window_id) else {
            return DisplacementCheck { past_grace: true };
        };
        if now.saturating_duration_since(written_at) < DISPLACE_GRACE {
            return DisplacementCheck { past_grace: false };
        }
        let displaced = match actual {
            Some(r) => rects_displaced(r, target),
            None => true,
        };
        if displaced {
            log::debug!(
                "layout_writer: window {} displaced (actual {:?}), invalidating",
                window_id,
                actual
            );
            self.invalidate(window_id);
        }
        DisplacementCheck { past_grace: true }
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

    #[cfg(test)]
    pub(super) fn has_state_for_test(&self, window_id: WindowId) -> bool {
        self.applied_rects.contains_key(&window_id)
            || self.layout_fail_logged.contains_key(&window_id)
            || self.gone_since.contains_key(&window_id)
            || self.pin_state.contains_key(&window_id)
    }

    fn pin_would_backoff(&self, window_id: WindowId, target: Rect, now: Instant) -> bool {
        self.pin_state
            .get(&window_id)
            .is_some_and(|pin| pin.target == target && pin.is_backoff_active(now))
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
            } else if pin.is_backoff_active(now) {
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

impl PinState {
    fn is_backoff_active(self, now: Instant) -> bool {
        self.strikes >= LayoutWriter::PIN_CAP
            || (self.strikes >= LayoutWriter::PIN_STRIKES
                && now.saturating_duration_since(self.last_attempt) < LayoutWriter::PIN_BACKOFF)
    }
}

#[cfg(test)]
#[path = "tests/unit/layout_writer.rs"]
mod tests;

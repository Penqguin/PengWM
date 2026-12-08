//! The native-Space gate (ADR-0007).
//!
//! PengWM manages only the first user desktop of each display. macOS
//! Spaces are per display (with "Displays have separate Spaces"), so the
//! gate is per display too: while display A shows Desktop 2, its windows
//! are not touched, while display B on Desktop 1 stays fully managed.
//!
//! The rule is an *action* gate, not a membership filter: the model keeps
//! tracking windows wherever they are, and every OS-visible write
//! (`apply_layout`, hide placements, raises, focus, commands) is gated by
//! the acting display. On return the display is resynced from the model,
//! including the hide placements deferred while it was away.
//!
//! The detector is the read-only SkyLight snapshot in `macos::spaces`;
//! `None` (unavailable) fails open — every display stays fully managed.
//! The snapshot is polled at most every [`SPACE_LIMBO_POLL_INTERVAL`] (100 ms)
//! while any display is in limbo or within [`SPACE_SETTLE_WINDOW`] (1 s) of
//! `ActiveSpaceDidChange`, and throttled to [`SPACE_IDLE_POLL_INTERVAL`] (2 s)
//! while idle on Desktop 1. The ActiveSpaceDidChange notification and every
//! command force an immediate refresh.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant};

use crate::adapter::SpaceDesktopStates;
use pengwm_core::tree::WindowId;

use super::StateManager;

/// Fast tick poll pace while in Space limbo or inside the post-notification
/// settle window. Catches transitions macOS does not post (window drags between
/// spaces, some fullscreen changes).
const SPACE_LIMBO_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Idle tick poll pace when every display is on Desktop 1 outside the settle
/// window, avoiding 10 Hz idle SkyLight CF object churn.
const SPACE_IDLE_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Window armed by `ActiveSpaceDidChange` during which tick polls stay at
/// 100 ms to catch delayed/animated Space transitions.
const SPACE_SETTLE_WINDOW: Duration = Duration::from_secs(1);

struct SpaceTransition {
    entered: Vec<u32>,
    left: Vec<u32>,
    fail_open_reason: Option<&'static str>,
}

enum DeferredHideDisposition {
    Keep,
    Drop,
    Hide,
}

/// Encapsulates per-display Space limbo, deferred hides, adaptive two-tier
/// poll throttling, and one-shot detector warnings.
#[derive(Default)]
pub(super) struct SpaceGate {
    limbo: BTreeSet<u32>,
    deferred_hides: HashMap<WindowId, usize>,
    snapshot_at: Option<Instant>,
    settle_until: Option<Instant>,
    detector_warned: bool,
}

impl SpaceGate {
    fn poll_interval(&self, now: Instant) -> Duration {
        if !self.limbo.is_empty() || self.settle_until.is_some_and(|until| now < until) {
            SPACE_LIMBO_POLL_INTERVAL
        } else {
            SPACE_IDLE_POLL_INTERVAL
        }
    }

    fn arm_settle(&mut self, now: Instant) {
        self.settle_until = Some(now + SPACE_SETTLE_WINDOW);
    }

    /// Enforce the adaptive tick throttle (100 ms in limbo or within the 1 s
    /// post-notification settle window; 2 s when idle on Desktop 1) unless
    /// `force` is set.
    fn begin_poll(&mut self, now: Instant, force: bool) -> bool {
        if !force {
            let interval = self.poll_interval(now);
            if let Some(last) = self.snapshot_at {
                if now.saturating_duration_since(last) < interval {
                    return false;
                }
            }
        }
        self.snapshot_at = Some(now);
        true
    }

    /// Reconcile a fresh detector snapshot against `active_monitors` and report
    /// displays that entered or left Space limbo. Short-circuits with zero heap
    /// allocations when `self.limbo` is empty and every reported display is on
    /// its first desktop.
    fn update(
        &mut self,
        states: Option<&SpaceDesktopStates>,
        active_monitors: impl IntoIterator<Item = u32>,
    ) -> SpaceTransition {
        let Some(states) = states else {
            if !self.detector_warned {
                self.detector_warned = true;
                log::warn!(
                    "native-space gate unavailable — every display stays fully managed (read-only query; no SIP changes involved)"
                );
            }
            if self.limbo.is_empty() {
                return SpaceTransition {
                    entered: Vec::new(),
                    left: Vec::new(),
                    fail_open_reason: None,
                };
            }
            let left = self.limbo.iter().copied().collect();
            self.limbo.clear();
            return SpaceTransition {
                entered: Vec::new(),
                left,
                fail_open_reason: Some("detector unavailable"),
            };
        };

        if self.detector_warned {
            self.detector_warned = false;
            log::info!("native-space gate recovered");
        }

        if self.limbo.is_empty() && states.all_on_first_desktop() {
            return SpaceTransition {
                entered: Vec::new(),
                left: Vec::new(),
                fail_open_reason: None,
            };
        }

        // Only displays that host a workspace matter. A display missing
        // from the snapshot is allowed (fail open).
        // Mutate `self.limbo` in place using a small stack buffer (zero heap
        // allocations when steady-state in limbo for up to 8 displays).
        let mut next_inline = [0u32; 8];
        let mut next_inline_len = 0usize;
        let mut next_overflow: Vec<u32> = Vec::new();
        let mut entered = Vec::new();

        for monitor in active_monitors {
            if states.get(monitor) == Some(false) {
                if next_inline_len < next_inline.len() {
                    next_inline[next_inline_len] = monitor;
                    next_inline_len += 1;
                } else {
                    next_overflow.push(monitor);
                }
                if self.limbo.insert(monitor) {
                    entered.push(monitor);
                }
            }
        }

        let mut left = Vec::new();
        let next_slice = &next_inline[..next_inline_len];
        self.limbo.retain(|monitor| {
            let keep = next_slice.contains(monitor) || next_overflow.contains(monitor);
            if !keep {
                left.push(*monitor);
            }
            keep
        });

        SpaceTransition {
            entered,
            left,
            fail_open_reason: None,
        }
    }

    /// True while `monitor` is on its first user desktop (not in Space limbo).
    fn may_act(&self, monitor: u32) -> bool {
        !self.limbo.contains(&monitor)
    }

    /// True if any hosted display is currently in Space limbo.
    pub(super) fn has_gated_displays(&self) -> bool {
        !self.limbo.is_empty()
    }

    /// Queue a hide placement deferred while `workspace_idx` sat in limbo.
    pub(super) fn defer_hide(&mut self, window_id: WindowId, workspace_idx: usize) {
        self.deferred_hides.insert(window_id, workspace_idx);
    }

    /// Drop any pending deferred hide when a window leaves or transfers.
    pub(super) fn cancel_deferred_hide(&mut self, window_id: WindowId) {
        self.deferred_hides.remove(&window_id);
    }

    #[cfg(test)]
    pub(super) fn has_deferred_hide(&self, window_id: WindowId) -> bool {
        self.deferred_hides.contains_key(&window_id)
    }

    /// Partition deferred hides according to `classify`, removing `Drop` and `Hide`
    /// entries while preserving `Keep` entries, grouped by `workspace_idx`.
    fn take_ready_deferred_hides(
        &mut self,
        classify: impl Fn(WindowId, usize, &dyn Fn(u32) -> bool) -> DeferredHideDisposition,
    ) -> BTreeMap<usize, Vec<WindowId>> {
        if self.deferred_hides.is_empty() {
            return BTreeMap::new();
        }
        let limbo = &self.limbo;
        let may_act = |monitor: u32| !limbo.contains(&monitor);
        let actions: Vec<(WindowId, usize, DeferredHideDisposition)> = self
            .deferred_hides
            .iter()
            .map(|(&window_id, &workspace_idx)| {
                (
                    window_id,
                    workspace_idx,
                    classify(window_id, workspace_idx, &may_act),
                )
            })
            .collect();
        let mut ready: BTreeMap<usize, Vec<WindowId>> = BTreeMap::new();
        for (window_id, workspace_idx, disposition) in actions {
            match disposition {
                DeferredHideDisposition::Keep => {}
                DeferredHideDisposition::Drop => {
                    self.deferred_hides.remove(&window_id);
                }
                DeferredHideDisposition::Hide => {
                    self.deferred_hides.remove(&window_id);
                    ready.entry(workspace_idx).or_default().push(window_id);
                }
            }
        }
        ready
    }
}

impl StateManager {
    /// Refresh the gate from the adapter and act on transitions.
    ///
    /// Entering limbo: log and clear the drag state — a drag in flight
    /// must not keep swapping tiles on a desktop the user is leaving.
    /// Leaving limbo: resync the display (visible layout, deferred hides,
    /// stacking). `force` bypasses the tick throttle for the
    /// notification/command paths, where 100 ms of staleness could let an
    /// action land on the wrong Space.
    pub(super) fn refresh_space_gate(&mut self, now: Instant, force: bool) {
        if !self.space_gate.begin_poll(now, force) {
            return;
        }
        let states = self.os.displays_on_first_desktop();
        let transition = self
            .space_gate
            .update(states.as_ref(), self.displays.active().keys().copied());

        if !transition.entered.is_empty() {
            self.retain_workspace_pills();
        }
        for monitor in transition.entered {
            log::info!(
                "display {} entered a non-first native desktop — WM idle there until it returns",
                monitor
            );
            self.drag.clear();
        }
        for monitor in transition.left {
            if let Some(reason) = transition.fail_open_reason {
                log::info!("display {} gate cleared ({}) — resyncing", monitor, reason);
            } else {
                log::info!(
                    "display {} returned to its first native desktop — resyncing",
                    monitor
                );
            }
            self.resync_display(monitor, now);
        }
        // Workspaces can move displays while deferred hides wait (a
        // hotplug remap): drain any whose new display is allowed instead
        // of stranding the entry until a monitor id happens to return.
        self.drain_deferred_hides(now);
    }

    /// The one gate question: may the WM act on this display right now?
    pub(super) fn display_may_act(&self, monitor: u32) -> bool {
        self.space_gate.may_act(monitor)
    }

    /// The gate for commands that act on the focused workspace.
    pub(super) fn active_display_may_act(&self) -> bool {
        match self.workspaces.get(self.active_workspace_idx()) {
            Some(ws) => self.display_may_act(ws.monitor_id),
            // No workspace answer: nothing to act on anyway.
            None => true,
        }
    }

    /// The gate for a workspace-indexed action / judgment.
    pub(super) fn workspace_may_act(&self, workspace_idx: usize) -> bool {
        self.workspaces
            .get(workspace_idx)
            .map(|ws| self.display_may_act(ws.monitor_id))
            .unwrap_or(true)
    }

    /// The gate for a window-indexed judgment: a window homed to a display
    /// in limbo must not be untracked, hidden, or revealed. Windows with
    /// no known home (untracked overlays, fresh discoveries) are judged
    /// normally.
    pub(super) fn window_may_act(&self, window_id: WindowId) -> bool {
        self.window_home_monitor(window_id)
            .map(|monitor| self.display_may_act(monitor))
            .unwrap_or(true)
    }

    /// The display a tracked window belongs to: its tree workspace, its
    /// popup workspace, or the workspace a parked window remembers.
    pub(super) fn window_home_monitor(&self, window_id: WindowId) -> Option<u32> {
        let idx = self
            .find_workspace_of_any(window_id)
            .or_else(|| self.store.parked_idx(window_id))?;
        self.workspaces.get(idx).map(|ws| ws.monitor_id)
    }

    /// Re-assert one returning display from the model: drain its deferred
    /// hide placements, re-tile whichever workspace it shows, restore
    /// stacking. Scoped by design — a display still in limbo is untouched.
    fn resync_display(&mut self, monitor: u32, now: Instant) {
        // Deferred hides first, so windows admitted to hidden workspaces
        // while away go offscreen before the visible layout is re-asserted.
        self.drain_deferred_hides(now);

        if let Some(idx) = self.displays.visible_on(monitor) {
            if idx < self.workspaces.len() {
                self.apply_layout_at(idx, now);
            }
        }
        self.reveal_stack(Some(monitor));
        self.publish_bar_state();
    }

    /// Write every deferred hide whose workspace is currently on an
    /// allowed display and is not visible. Entries still waiting on a
    /// gated display stay queued; entries whose window left the workspace
    /// (destroyed or moved) and entries whose workspace became visible
    /// are dropped — the visible layout owns those windows.
    fn drain_deferred_hides(&mut self, now: Instant) {
        let workspaces = &self.workspaces;
        let displays = &self.displays;
        let ready = self.space_gate.take_ready_deferred_hides(
            |window_id, workspace_idx, display_may_act| {
                let Some(ws) = workspaces.get(workspace_idx) else {
                    return DeferredHideDisposition::Drop;
                };
                if displays.is_visible(workspace_idx, workspaces) {
                    return DeferredHideDisposition::Drop;
                }
                if !display_may_act(ws.monitor_id) {
                    return DeferredHideDisposition::Keep;
                }
                let member = pengwm_core::workspace::position_of_member(workspaces, window_id)
                    == Some(workspace_idx);
                if !member {
                    return DeferredHideDisposition::Drop;
                }
                DeferredHideDisposition::Hide
            },
        );
        for (workspace_idx, window_ids) in ready {
            self.hide_windows_for_workspace(workspace_idx, &window_ids, now);
        }
    }

    /// Force an immediate snapshot (the `SpaceChanged` notification) and arm
    /// the 1 s fast-poll settle window.
    pub(crate) fn on_space_changed(&mut self) {
        self.on_space_changed_at(Instant::now());
    }

    pub(super) fn on_space_changed_at(&mut self, now: Instant) {
        self.space_gate.arm_settle(now);
        self.refresh_space_gate(now, true);
    }

    #[cfg(test)]
    pub(super) fn refresh_space_gate_for_test(&mut self) {
        self.refresh_space_gate(Instant::now(), true);
    }
}

#[cfg(test)]
#[path = "tests/unit/space_gate.rs"]
mod tests;

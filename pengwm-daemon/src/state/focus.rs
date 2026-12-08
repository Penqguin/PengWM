//! Owns focus timing, delta-gated OS reconciliation, passive click intent,
//! and acceptance — not membership or output assignment.
//!
//! Observations enter through explicit-time operations in both production and
//! tests. Workspace and DisplaySet retain focus truth; this module owns when to
//! update it and preserves publication and fullscreen-parking checkpoints.
use std::time::{Duration, Instant};

use crate::adapter::ClickTarget;
use pengwm_core::tree::WindowId;

use super::StateManager;

const FOCUS_QUIET_PERIOD: Duration = Duration::from_millis(250);
const SWITCH_PROTECTION: Duration = Duration::from_millis(150);
const WM_FOCUS_TRANSITION_GRACE: Duration = Duration::from_millis(200);
const DESKTOP_CLICK_GRACE: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Copy)]
struct PendingFocusTransition {
    previous_os: (Option<i32>, Option<WindowId>),
    expected_window: Option<WindowId>,
    until: Instant,
}

/// Temporal and delta-baseline state is private here: callers report intents,
/// not field edits.
#[derive(Default)]
pub(super) struct FocusState {
    dirty_since: Option<Instant>,
    switch_until: Option<Instant>,
    /// Up to two pre-switch windows across rapid consecutive workspace switches,
    /// so late notifications from either stay blocked during the 150 ms switch
    /// window while a genuinely different visible window supersedes protection.
    switch_previous_windows: [Option<WindowId>; 2],
    /// Last settled OS observation, even if acceptance rejects the window.
    last_window: Option<WindowId>,
    /// Last observed `(frontmost_pid, focused_window)` baseline for delta-gated
    /// focus reconciliation (ADR-0013).
    last_observed_os_focus: Option<(Option<i32>, Option<WindowId>)>,
    /// In-flight click or WM-initiated focus change where macOS may not have
    /// reflected the new `(frontmost_pid, focused_window)` yet.
    pending_transition: Option<PendingFocusTransition>,
    /// Grace window after a bare desktop click so Finder activation does not
    /// snap `focused_output` back to another display.
    desktop_click_until: Option<Instant>,
}

impl StateManager {
    fn read_os_focus(&self) -> (Option<i32>, Option<WindowId>) {
        let pid = self.os.frontmost_pid();
        let wid = pid.and_then(|p| self.os.focused_window_for_pid(p));
        (pid, wid)
    }

    pub(super) fn os_focused_window(&self) -> Option<WindowId> {
        self.read_os_focus().1
    }

    pub(super) fn observed_os_window(&self) -> Option<WindowId> {
        self.focus.last_observed_os_focus.and_then(|(_, wid)| wid)
    }

    pub(super) fn init_focus_state(&mut self) {
        self.focus.last_observed_os_focus = Some(self.read_os_focus());
    }

    /// Refresh the observed OS focus baseline on wake commit without
    /// clobbering any armed quiet-settle work.
    pub(super) fn refresh_os_focus_baseline(&mut self) {
        self.focus.last_observed_os_focus = Some(self.read_os_focus());
    }

    /// Record a window PengWM itself just focused so rapid commands do not
    /// misread in-flight async macOS activation as external OS drift.
    pub(super) fn note_wm_focused_window(&mut self, window_id: WindowId, now: Instant) {
        let prev = self
            .focus
            .last_observed_os_focus
            .unwrap_or_else(|| self.read_os_focus());
        self.focus.pending_transition = Some(PendingFocusTransition {
            previous_os: prev,
            expected_window: Some(window_id),
            until: now + WM_FOCUS_TRANSITION_GRACE,
        });
        self.focus.dirty_since = None;
        self.focus.desktop_click_until = None;
    }

    /// Snapshot current OS focus as the baseline when `FocusDisplay` or
    /// `Workspace` lands on an empty workspace so an unchanged OS window
    /// elsewhere never snaps focus back.
    pub(super) fn note_empty_output_selected(&mut self) {
        self.focus.last_observed_os_focus = Some(self.read_os_focus());
        self.focus.dirty_since = None;
        self.focus.pending_transition = None;
        self.focus.desktop_click_until = None;
    }

    fn focus_output_without_tree(&mut self, display_id: u32, desktop_click_until: Option<Instant>) {
        self.clear_switch_protection();
        self.focus.dirty_since = None;
        self.focus.pending_transition = None;
        self.focus.desktop_click_until = desktop_click_until;
        self.focus.last_observed_os_focus = Some(self.read_os_focus());
        self.displays.set_focused_output(display_id);
        self.publish_bar_state();
    }

    fn is_switch_protected(&self, now: Instant) -> bool {
        self.focus.switch_until.is_some_and(|u| now < u)
    }

    fn is_switch_previous_window(&self, window_id: WindowId) -> bool {
        self.focus
            .switch_previous_windows
            .contains(&Some(window_id))
    }

    fn is_hidden_workspace_member(&self, window_id: WindowId) -> bool {
        self.find_workspace_of_any(window_id)
            .is_some_and(|idx| !self.displays.is_visible(idx, &self.workspaces))
    }

    fn is_suppressed_during_switch(&self, window_id: WindowId, now: Instant) -> bool {
        self.is_switch_protected(now)
            && (self.is_switch_previous_window(window_id)
                || self.is_hidden_workspace_member(window_id)
                || self.store.is_parked(window_id))
    }

    fn is_finder_pid(&self, pid: i32) -> bool {
        self.os.app_identity(pid).bundle.as_deref() == Some("com.apple.finder")
    }

    /// Direct observations do not arm the quiet drain.
    pub fn on_window_focused(&mut self, window_id: WindowId) {
        self.accept_focus_at(window_id, Instant::now());
    }

    /// External notifications arm settling and attempt low-latency acceptance.
    pub fn on_window_focused_event(&mut self, window_id: WindowId) {
        self.on_window_focused_event_at(window_id, Instant::now());
    }

    pub(super) fn on_window_focused_event_at(&mut self, window_id: WindowId, now: Instant) {
        if self.is_suppressed_during_switch(window_id, now) {
            log::debug!(
                "on_window_focused_event: suppressing pre-switch/hidden window {} during switch protection",
                window_id
            );
            return;
        }
        if self.focus.desktop_click_until.is_some_and(|u| now < u)
            && self
                .store
                .pid_for(window_id)
                .is_some_and(|pid| self.is_finder_pid(pid))
        {
            log::debug!(
                "on_window_focused_event: ignoring Finder window {} during desktop-click grace",
                window_id
            );
            return;
        }
        self.focus.desktop_click_until = None;
        self.focus.dirty_since = Some(now);
        self.accept_focus_at(window_id, now);
    }

    pub(super) fn on_app_activated_at(&mut self, pid: i32, now: Instant) {
        log::debug!("App activated: pid={}", pid);
        if !self.excluded_pids.contains(&pid) {
            self.os.ensure_observer(pid);
        }
        // Fast path for tear-offs / incognito: the new window usually takes
        // focus, which fires AppActivated even when WindowCreated was missed.
        self.sync_untracked_windows_at([pid], now);
        let wid = self.os.focused_window_for_pid(pid);
        self.focus.last_observed_os_focus = Some((Some(pid), wid));
        if self.focus.desktop_click_until.is_some_and(|u| now < u) && self.is_finder_pid(pid) {
            log::debug!(
                "on_app_activated: ignoring Finder activation of pid={} (wid={:?}) during desktop-click grace",
                pid,
                wid
            );
            self.publish_bar_state();
            return;
        }
        self.focus.desktop_click_until = None;
        if let Some(window_id) = wid {
            if self.is_suppressed_during_switch(window_id, now) {
                log::debug!(
                    "on_app_activated: suppressing pre-switch/hidden window {} during switch protection",
                    window_id
                );
                self.publish_bar_state();
                return;
            }
        }
        self.focus.dirty_since = Some(now);
        if let Some(window_id) = wid {
            self.accept_focus_with_policy(window_id, now, true);
        } else {
            self.publish_bar_state();
        }
    }

    pub fn on_mouse_clicked(&mut self, x: f64, y: f64) {
        self.on_mouse_clicked_at(x, y, Instant::now());
    }

    pub(super) fn on_mouse_clicked_at(&mut self, x: f64, y: f64, now: Instant) {
        match self.os.classify_click(x, y) {
            ClickTarget::SystemUi => {}
            ClickTarget::Desktop { display_id } => {
                self.focus.last_window = None;
                self.focus_output_without_tree(display_id, Some(now + DESKTOP_CLICK_GRACE));
            }
            ClickTarget::Window {
                window_id,
                display_id,
            } => {
                if self.store.is_hidden(window_id) {
                    log::debug!(
                        "on_mouse_clicked: ignoring hidden-parked window {}",
                        window_id
                    );
                    return;
                }
                if !self.store.is_fullscreen_parked(window_id) {
                    if let Some(ws_idx) = self.find_workspace_of_any(window_id) {
                        if !self.displays.is_visible(ws_idx, &self.workspaces) {
                            log::debug!(
                                "on_mouse_clicked: ignoring hidden-workspace window {} (ws {})",
                                window_id,
                                ws_idx
                            );
                            return;
                        }
                        self.clear_switch_protection();
                        self.focus.desktop_click_until = None;
                        let pre_click_os = self.read_os_focus();
                        self.focus.last_observed_os_focus = Some(pre_click_os);
                        self.focus.pending_transition = Some(PendingFocusTransition {
                            previous_os: pre_click_os,
                            expected_window: Some(window_id),
                            until: now + FOCUS_QUIET_PERIOD,
                        });
                        self.workspaces[ws_idx].focus_window(window_id);
                        let mon_id = self.workspaces[ws_idx].monitor_id;
                        self.displays.set_focused_output(mon_id);
                        self.focus.dirty_since = Some(now);
                        self.publish_bar_state();
                        return;
                    }
                }
                self.focus_output_without_tree(display_id, None);
            }
        }
    }

    pub(super) fn reconcile_os_focus_for_command(&mut self, now: Instant) {
        self.reconcile_os_focus_at(now, true);
    }

    pub(super) fn reconcile_os_focus_periodic(&mut self, now: Instant) {
        self.reconcile_os_focus_at(now, false);
    }

    /// Delta-gated OS focus reconciliation (ADR-0013): read live OS focus
    /// and accept only when `(frontmost_pid, focused_window)` changed or
    /// command-time dirty settling is armed.
    fn reconcile_os_focus_at(&mut self, now: Instant, for_command: bool) {
        if !self.may_judge("focus reconcile") {
            return;
        }
        let current = self.read_os_focus();

        if let Some(pending) = self.focus.pending_transition {
            if now < pending.until {
                if current.1 == pending.expected_window && pending.expected_window.is_some() {
                    self.focus.pending_transition = None;
                    if !for_command || self.focus.dirty_since.is_none() {
                        self.focus.last_observed_os_focus = Some(current);
                        self.focus.last_window = current.1;
                        return;
                    }
                } else if current == pending.previous_os {
                    // macOS has not finished activating the clicked/WM-focused
                    // window yet — do not revert focus or clear `dirty_since`.
                    return;
                } else {
                    // A third window took focus; fall through and accept it.
                    self.focus.pending_transition = None;
                }
            } else {
                self.focus.pending_transition = None;
            }
        }

        if self.focus.desktop_click_until.is_some_and(|u| now < u) {
            if current.0.is_some_and(|pid| self.is_finder_pid(pid)) {
                self.focus.last_observed_os_focus = Some(current);
                if for_command {
                    self.focus.dirty_since = None;
                }
                return;
            }
            if self.focus.last_observed_os_focus != Some(current) && current.1.is_some() {
                self.focus.desktop_click_until = None;
            }
        } else {
            self.focus.desktop_click_until = None;
        }

        let changed = self.focus.last_observed_os_focus != Some(current);
        let dirty = self.focus.dirty_since.is_some();
        if !(changed || for_command && dirty) {
            return;
        }
        self.focus.last_observed_os_focus = Some(current);
        if for_command && dirty {
            self.focus.dirty_since = None;
        }
        if let Some(window_id) = current.1 {
            self.focus.last_window = Some(window_id);
            self.accept_focus_with_policy(window_id, now, true);
        }
    }

    /// Called after a successful selection's placement/focus/stacking effects.
    #[cfg(test)]
    pub(super) fn protect_workspace_switch(&mut self, now: Instant) {
        self.protect_workspace_switch_from(now, None);
    }

    pub(super) fn protect_workspace_switch_from(
        &mut self,
        now: Instant,
        previous_window: Option<WindowId>,
    ) {
        if self.is_switch_protected(now) {
            let first = self.focus.switch_previous_windows[0].or(previous_window);
            let second = if previous_window.is_some() && previous_window != first {
                previous_window
            } else {
                self.focus.switch_previous_windows[1]
            };
            self.focus.switch_previous_windows = [first, second];
        } else {
            self.focus.switch_previous_windows = [previous_window, None];
        }
        self.focus.switch_until = Some(now + SWITCH_PROTECTION);
        self.focus.desktop_click_until = None;
    }

    fn clear_switch_protection(&mut self) {
        self.focus.switch_until = None;
        self.focus.switch_previous_windows = [None, None];
    }

    /// Inspect whether a settle remains armed, including across wake blackout.
    #[cfg(test)]
    pub(super) fn focus_settle_dirty(&self) -> bool {
        self.focus.dirty_since.is_some()
    }

    pub(super) fn accept_focus_at(&mut self, window_id: WindowId, now: Instant) {
        self.accept_focus_with_policy(window_id, now, false);
    }

    fn accept_focus_with_policy(
        &mut self,
        window_id: WindowId,
        now: Instant,
        supersede_switch: bool,
    ) {
        // Ignore focus from parked windows (hidden parks steal focus via
        // clamped title bars; fullscreen parks have no tree slot to focus).
        if self.store.is_parked(window_id) {
            log::debug!("on_window_focused: ignoring parked window {}", window_id);
            return;
        }
        // Fullscreen enter usually re-fires focused-window-changed — the
        // cheap fast path into parking, which decides with its own probe.
        // Cheap even when idle: focused events are rare, and the gate
        // answers "no" in one AX read.
        if self.try_park_fullscreen(window_id) {
            return;
        }
        if let Some(i) = self.find_workspace_of_any(window_id) {
            // A hidden workspace cannot become visible through focus observations.
            if !self.displays.is_visible(i, &self.workspaces) {
                log::debug!(
                    "on_window_focused: ignoring hidden-workspace window {} (ws {})",
                    window_id,
                    i
                );
                return;
            }
            self.workspaces[i].focus_window(window_id);
            let mon_id = self.workspaces[i].monitor_id;
            self.apply_output_focus_with_switch_guard(window_id, mon_id, now, supersede_switch);
            self.publish_bar_state();
            return;
        }

        if self.store.is_cross_workspace_overlay(window_id) {
            if let Some(rect) = self.os.window_rect(window_id) {
                let displays = self.os.active_displays();
                if let Some(mon_id) =
                    crate::state::untracked::display_containing_point(&displays, rect)
                {
                    self.apply_output_focus_with_switch_guard(
                        window_id,
                        mon_id,
                        now,
                        supersede_switch,
                    );
                    self.publish_bar_state();
                }
            }
        }
    }

    fn apply_output_focus_with_switch_guard(
        &mut self,
        window_id: WindowId,
        mon_id: u32,
        now: Instant,
        supersede_switch: bool,
    ) {
        // Workspace focus has already changed. Switch protection holds
        // only the focused-output seat; visibility independently rejects
        // hidden members, even after this deadline has expired.
        if let Some(until) = self.focus.switch_until {
            if now < until {
                let is_previous = self.is_switch_previous_window(window_id);
                if supersede_switch && !is_previous {
                    self.clear_switch_protection();
                } else {
                    return;
                }
            } else {
                self.clear_switch_protection();
            }
        }
        self.displays.set_focused_output(mon_id);
    }

    /// Re-read OS focus after the quiet period (docs/specs/0005-focus-timing.md).
    /// OS observation outranks notification arrival order. With OS None, try
    /// settled memory if it is still visible; otherwise leave the seat alone.
    ///
    /// Suppressed while a wake resync is pending: the drain's answer is an
    /// AX read (`frontmost_pid` / the focused-window ask), and through the
    /// blackout it reads None → ladder (b) would use settled focus memory
    /// on blackout evidence while the resync is still probing. The settle
    /// stays armed (not consumed) and commits on the first post-commit
    /// tick — the resync commit itself refreshes the OS focus baseline, so
    /// the settle's inputs are healthy by then.
    pub(in crate::state) fn commit_settled_focus(&mut self, now: Instant) {
        let Some(since) = self.focus.dirty_since else {
            return;
        };
        if !self.may_judge("focus settle") {
            // Armed, not consumed: the settle window resumed after wake.
            return;
        }
        if now.duration_since(since) < FOCUS_QUIET_PERIOD {
            return;
        }
        // An explicit switch owns this stretch of focus truth; keep quiet
        // settling armed so it settles once switch protection expires.
        if let Some(until) = self.focus.switch_until {
            if now < until {
                return;
            }
        }
        self.focus.dirty_since = None;
        let current = self.read_os_focus();
        let active_ws_empty = self
            .workspaces
            .get(self.active_workspace_idx())
            .is_some_and(|ws| ws.all_owned().is_empty());
        let had_pending_transition = self.focus.pending_transition.take().is_some();
        if self.focus.last_observed_os_focus == Some(current)
            && !had_pending_transition
            && active_ws_empty
        {
            return;
        }
        self.focus.last_observed_os_focus = Some(current);
        match current.1 {
            Some(window_id) => {
                // Memory records OS observation before acceptance, including a
                // hidden/parked/unknown candidate. Only OS None uses fallback.
                self.focus.last_window = Some(window_id);
                self.accept_focus_at(window_id, now);
            }
            None => {
                // Ladder (b): no OS focus (desktop clicked, keyboardless,
                // focus claims nothing) → the last focused window, if it
                // is still a visible tree member.
                if let Some(wid) = self.focus.last_window {
                    let member_of = self.find_workspace_of_any(wid);
                    if let Some(idx) = member_of {
                        if self.displays.is_visible(idx, &self.workspaces) {
                            log::debug!(
                                "focus settle: no OS focus — falling back to last focused window {}",
                                wid
                            );
                            self.accept_focus_at(wid, now);
                            return;
                        }
                    }
                }
                // Ladder (c): no windows visible (or the last focus went
                // hidden) — the focused workspace *seat* is the memory:
                // nothing to change, nothing to cross-check.
                log::debug!(
                    "focus settle: no OS focus and no visible last window — workspace seat stands"
                );
            }
        }
    }
}

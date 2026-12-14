use std::collections::HashSet;
use std::time::{Duration, Instant};

use pengwm_core::tree::WindowId;

use super::drag::DragTickAction;
use super::StateManager;

/// Replace observers attached longer than this (ADR-0010). Window
/// retirement omits `AXObserverRemoveNotification` RPCs to avoid synchronous
/// mach stalls on the event-loop thread, so age-bounded replacement bounds
/// target-app-side observer state regardless of whether the machine ever
/// sleeps.
const OBSERVER_MAX_AGE: Duration = Duration::from_secs(15 * 60);

const WINDOW_SWEEP_INTERVAL: Duration = Duration::from_secs(2);

pub(super) fn immediate_sweep_timestamp(now: Instant) -> Instant {
    now.checked_sub(WINDOW_SWEEP_INTERVAL).unwrap_or(now)
}

impl StateManager {
    pub fn on_tick(&mut self) {
        self.on_tick_at(Instant::now());
    }

    pub(super) fn on_tick_at(&mut self, now: Instant) {
        self.refresh_space_gate(now, false);
        self.drive_wake_resync(now);
        self.commit_settled_focus(now);
        self.save_session_if_dirty(now);

        if self.store.should_reconcile(now) {
            self.reconcile_hidden_windows();
            self.reconcile_fullscreen_windows();
            self.reconcile_dead_pids();
            self.reconcile_aged_observers();
        }

        if now.saturating_duration_since(self.last_window_sweep) >= WINDOW_SWEEP_INTERVAL {
            self.last_window_sweep = now;
            self.run_topology_sync_at(now);
            self.reconcile_new_windows_at(now);
            self.reconcile_misplaced_windows(now);
            self.prune_untracked_elements();
            self.reconcile_os_focus_periodic(now);
            self.reap_autostart_children();
        }

        match self
            .drag
            .on_tick(now, &self.workspaces, self.active_workspace_idx())
        {
            DragTickAction::Swap {
                workspace_idx,
                drag,
                target,
            } => {
                // A drag straddling a Space change must not keep swapping
                // tiles on the desktop the user just left.
                if self.workspace_may_act(workspace_idx) {
                    let ws = &mut self.workspaces[workspace_idx];
                    if ws.swap_windows_by_id(drag, target) {
                        self.apply_layout_at(workspace_idx, now);
                    }
                }
            }
            DragTickAction::SnapBack { workspace_idx } => {
                self.apply_layout_at(workspace_idx, now);
            }
            DragTickAction::None => {}
        }
    }

    /// Recover from missed `AppTerminated` notifications using OS liveness.
    fn reconcile_dead_pids(&mut self) {
        if !self.may_judge("dead-pid sweep") {
            return;
        }
        let mut suspect: HashSet<i32> = self.os.cached_pids().into_iter().collect();
        suspect.extend(self.store.all_pids().keys().copied());
        suspect.extend(self.persistence.seatbelt_pids());
        let dead: Vec<i32> = suspect
            .into_iter()
            .filter(|&pid| !self.os.is_pid_alive(pid))
            .collect();
        for pid in dead {
            log::info!(
                "dead-pid sweep: pid {} no longer running (termination missed) — running cleanup",
                pid
            );
            self.on_app_terminated(pid);
        }
    }

    fn reconcile_aged_observers(&mut self) {
        if !self.may_judge("observer age refresh") {
            return;
        }
        self.os.refresh_aged_observers(OBSERVER_MAX_AGE);
    }

    fn prune_untracked_elements(&self) {
        let evicted = self
            .os
            .prune_untracked_elements(&|wid| self.store.contains(wid));
        if evicted > 0 {
            log::debug!(
                "prune: released {} cached element(s) for windows the store doesn't track",
                evicted
            );
        }
    }

    /// Reconcile OS hidden/minimized state against workspace membership.
    /// Suppressed during wake blackout: AX reads "not hidden" for everything
    /// while blacked out, which would mass-reveal parked windows.
    fn reconcile_hidden_windows(&mut self) {
        if !self.may_judge("hidden reconcile") {
            return;
        }
        // Only poll current members and Hide-parked windows (skipping
        // fullscreen-parked windows and untracked overlays).
        let members: HashSet<WindowId> = self
            .workspaces
            .iter()
            .flat_map(|ws| ws.owned_iter())
            .collect();
        let mut read_set: Vec<WindowId> = members.iter().copied().collect();
        for wid in self.store.hide_parked() {
            if !members.contains(&wid) {
                read_set.push(wid);
            }
        }
        let hidden = self.os.windows_are_hidden(&read_set);
        let (to_hide, to_show) = self
            .store
            .pending_for_reconcile_with_members(&members, &hidden);
        // Hide first to free tile capacity before showing.
        for wid in to_hide {
            if self.window_may_act(wid) && self.find_workspace_of_any(wid).is_some() {
                self.on_window_hidden(wid);
            }
        }
        for wid in to_show {
            if self.window_may_act(wid) && self.store.is_hidden(wid) {
                self.on_window_shown(wid);
            }
        }
    }

    /// Reveal fullscreen-parked windows once `AXFullScreen` clears.
    /// Suppressed during wake blackout because unreadable attributes read `false`.
    fn reconcile_fullscreen_windows(&mut self) {
        if !self.may_judge("fullscreen reconcile") {
            return;
        }
        for window_id in self.store.fullscreen_parked() {
            if !self.os.window_is_fullscreen(window_id) {
                self.on_fullscreen_exit(window_id);
            }
        }
    }

    /// Poll observed/tracked PIDs every 2 s (and all running PIDs every 10 s)
    /// to catch windows that missed `WindowCreated` (e.g. Firefox tear-offs).
    fn reconcile_new_windows_at(&mut self, now: Instant) {
        if !self.may_judge("discovery sweep") {
            return;
        }
        const FULL_PID_DISCOVERY_INTERVAL: Duration = Duration::from_secs(10);
        let mut pids = self.os.observed_pids();
        pids.extend(self.store.all_pids().keys().copied());
        if now.saturating_duration_since(self.last_full_pid_discovery)
            >= FULL_PID_DISCOVERY_INTERVAL
        {
            self.last_full_pid_discovery = now;
            pids.extend(self.os.running_app_pids());
        }
        pids.sort_unstable();
        pids.dedup();
        pids.retain(|pid| !self.excluded_pids.contains(pid));
        for &pid in &pids {
            self.os.ensure_observer(pid);
        }
        self.sync_untracked_windows_filtered(&pids, now);
    }

    /// Re-assert tracked windows whose OS rect disagrees with the tiled
    /// target (login-time Firefox drift / failed first write).
    ///
    /// Suppressed while a wake resync is pending; visible workspaces only;
    /// displacement detection, backoff skipping, and read minimization live in
    /// `LayoutWriter::sweep_misplaced`.
    fn reconcile_misplaced_windows(&mut self, now: Instant) {
        if !self.may_judge("misplaced sweep") {
            return;
        }
        let drag_window = self.drag.drag_window();
        let visible: Vec<usize> = self.displays.active().values().copied().collect();
        let mut affected: Vec<usize> = Vec::new();
        for idx in visible {
            if idx >= self.workspaces.len() {
                continue;
            }
            if !self.workspace_may_act(idx) {
                continue;
            }
            let ws = &self.workspaces[idx];
            let targets = ws.layout(self.gap_inner, self.gap_outer);
            let is_skipped = |wid: WindowId| {
                Some(wid) == drag_window || self.store.is_hidden(wid) || ws.is_popup(wid)
            };
            if self
                .layout_writer
                .sweep_misplaced(&targets, &*self.os, now, is_skipped)
            {
                affected.push(idx);
            }
        }
        for idx in affected {
            self.apply_layout_at(idx, now);
        }
    }

    /// Reap any exited autostart and detached menubar child processes without blocking thread 0.
    pub(super) fn reap_autostart_children(&mut self) {
        self.autostart_children.reap_exited();
        crate::child_reaper::reap_exited();
    }

    #[cfg(test)]
    pub(super) fn force_window_sweep_for_test(&mut self) {
        self.last_window_sweep = immediate_sweep_timestamp(Instant::now());
    }

    #[cfg(test)]
    pub(super) fn push_autostart_child_for_test(&mut self, child: std::process::Child) {
        self.autostart_children.track(child);
    }

    #[cfg(test)]
    pub(super) fn autostart_child_count(&self) -> usize {
        self.autostart_children.len()
    }
}

#[cfg(test)]
#[path = "tests/unit/reconcile.rs"]
mod autostart_reap_tests;

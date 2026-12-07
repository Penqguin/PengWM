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

/// Owns the tick path: the hidden-state reconcile (predicate-injected, no
/// downcast), the missed-window sweep, and the drag-to-swap tick. Shared
/// helpers stay `pub(super)` for the test harness.
impl StateManager {
    pub fn on_tick(&mut self) {
        self.on_tick_at(Instant::now());
    }

    pub(super) fn on_tick_at(&mut self, now: Instant) {
        // Native-Space gate first: every consumer below must see this
        // tick's limbo set. The poll is throttled inside; the
        // ActiveSpaceDidChange notification forces the prompt path.
        self.refresh_space_gate(now, false);

        // A wake resync waits here for AX to come back, ahead of every
        // consumer below: at commit it rebuilds the derived state the
        // sweeps and the focus settle read, and its pending state is
        // what each consumer's `may_judge` gate keys on. Driven first
        // so a commit in this tick frees every gate in the same tick.
        self.drive_wake_resync(now);

        // Focus-truth settle: after the click/bounce quiet window, commit
        // the OS's actually-focused window (or the fallback ladder).
        self.commit_settled_focus(now);

        // Placement persistence: a dirty session drains to disk at most
        // once per interval. The projection reads no OS state, so this
        // is safe mid-blackout and costs nothing when clean.
        self.save_session_if_dirty(now);

        // Fallback hidden reconcile via predicate — no downcast. The
        // fullscreen exit probe rides the same interval: one tick of
        // latency to catch a unfullscreen, guaranteed, because the parked
        // set is tiny and probed unconditionally.
        if self.store.should_reconcile(now) {
            self.reconcile_hidden_windows();
            self.reconcile_fullscreen_windows();
            self.reconcile_dead_pids();
            self.reconcile_aged_observers();
        }

        // Safety net for windows whose WindowCreated notification never
        // arrived (Firefox tear-offs / incognito often don't fire it, or
        // fire while transiently non-manageable so the observer drops it).
        // The poll classifies instead of dropping now: popups reach
        // `on_window_created` and land in their workspace's popup set.
        const WINDOW_SWEEP_INTERVAL: Duration = Duration::from_secs(2);
        if now.saturating_duration_since(self.last_window_sweep) >= WINDOW_SWEEP_INTERVAL {
            self.last_window_sweep = now;
            // Topology heals first: a missed/out-of-order display event used
            // to leave stale geometry that the misplaced sweep below would
            // then re-assert every 2s (writes into no-man's land, forever).
            // The poll is one cheap CG query; a no-op answer costs nothing.
            self.run_topology_sync_at(now);
            self.reconcile_new_windows_at(now);
            // Tracked-but-misplaced: login-time Firefox often drifts or fails
            // its first write (not-yet-resizable) and gets stuck — manual
            // re-tile is skipped via `applied_rects`, and the new-window
            // sweep above ignores tracked ids. Re-assert those here.
            self.reconcile_misplaced_windows(now);
            // Cache-vs-store diff: elements cached for windows the store
            // doesn't track have no eviction path of their own — released
            // here. Runs after the sweep so windows it just registered
            // keep their fresh elements.
            self.prune_untracked_elements();
            // Periodic delta-gated OS focus reconciliation catches silent
            // focus drift (including apps that omit AX focus notifications)
            // without overwriting explicit empty-output or desktop intent.
            self.reconcile_os_focus_periodic(now);
            // Non-blocking autostart child reaping (replaces per-child wait threads).
            self.reap_autostart_children();
        }

        match self.drag.on_tick(
            now,
            &self.workspaces,
            &self.last_layout_rects,
            self.active_workspace_idx(),
        ) {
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

    /// Recover from missed `AppTerminated` notifications: any pid we still
    /// observe or still track windows for, but that NSWorkspace no longer
    /// reports running, goes through the normal `on_app_terminated` funnel.
    ///
    /// NSWorkspace liveness is the one authoritative non-AX evidence for
    /// death: a dead app's own AX poll is *always* empty — the "zero
    /// listing is no judgment" blackout signature — so the listing sweep
    /// can never untrack it, and only this diff can. Runs `on_app_terminated`
    /// rather than a bespoke cleanup so the missed path and the notified
    /// path retire an app exactly the same way.
    ///
    /// Suppressed while a wake resync is pending, mirroring the listing
    /// sweep: the resync re-attaches and re-polls everything at commit, and
    /// the next sweep cleans up after it.
    fn reconcile_dead_pids(&mut self) {
        if !self.may_judge("dead-pid sweep") {
            return;
        }
        let running: HashSet<i32> = self.os.running_pids_any_policy().into_iter().collect();
        // Suspects: every pid with an attached observer (a stranded
        // observer is the leak) plus every pid whose windows we still
        // track (a stranded tree entry is the symptom).
        let mut suspect: HashSet<i32> = self.os.observed_pids().into_iter().collect();
        suspect.extend(self.store.all_pids().keys().copied());
        let dead: Vec<i32> = suspect
            .into_iter()
            .filter(|pid| !running.contains(pid))
            .collect();
        for pid in dead {
            log::info!(
                "dead-pid sweep: pid {} no longer running (termination missed) — running cleanup",
                pid
            );
            self.on_app_terminated(pid);
        }
    }

    /// Replace observers attached longer than `OBSERVER_MAX_AGE`.
    ///
    /// Suppressed while a wake resync is pending: during the post-wake AX
    /// blackout, observer rebuilds or immediate re-enrollments can fail or see
    /// stale state, and the wake resync's own commit pass already re-attaches
    /// and re-polls every running app.
    fn reconcile_aged_observers(&mut self) {
        if !self.may_judge("observer age refresh") {
            return;
        }
        self.os.refresh_aged_observers(OBSERVER_MAX_AGE);
    }

    /// Evict cached elements for windows the store doesn't track — the one
    /// rule that gives every cached ref a release path, no matter which
    /// notification was missed. The `keep` set is the store's tracked
    /// windows: parked and popup members stay tracked while they wait, so
    /// prunes never touch live state.
    fn prune_untracked_elements(&mut self) {
        let keep: HashSet<WindowId> = self.store.all_window_pids().keys().copied().collect();
        let evicted = self.os.prune_untracked_elements(&keep);
        if evicted > 0 {
            log::debug!(
                "prune: released {} cached element(s) for windows the store doesn't track",
                evicted
            );
        }
    }

    #[allow(dead_code)]
    fn clear_drag_state(&mut self) {
        self.drag.clear();
    }

    /// Re-check every tracked window's actual hidden/minimized state and bring
    /// the tree in line: untile windows the OS reports as hidden, and retile
    /// ones that became visible again. Uses predicate injection so tests don't
    /// need `as_any_mut` downcast.
    ///
    /// Suppressed while a wake resync is pending, like every other
    /// judgment sweep: this one is the most dangerous — the blackout
    /// signature here is "everything reads not-hidden," which would mass-
    /// reveal every Hide-parked window (consuming each park and re-tiling
    /// through dead elements) exactly as the machine wakes. The wake
    /// resync's own commit pass re-tiles every visible workspace, and the
    /// next post-commit sweep re-derives hidden state under healthy AX.
    fn reconcile_hidden_windows(&mut self) {
        if !self.may_judge("hidden reconcile") {
            return;
        }
        // One batched read for the whole sweep — but only for the windows
        // whose verdict this reconcile can act on: current tree/popup
        // members (hide candidates) and Hide-parked windows (show
        // candidates). Fullscreen-parked windows and Untracked overlays
        // are deliberately absent: `pending_for_reconcile` can only
        // discard their answers (fullscreen reveal is owned by the
        // probe, overlays have no reveal funnel), so polling them paid
        // up to two AX RPCs each per second for an unusable verdict.
        // The read set narrows with the verdicts; the adapter's
        // app-hidden resolution follows (one app element per pid that
        // still has a candidate).
        let members: HashSet<WindowId> = self
            .workspaces
            .iter()
            .flat_map(|ws| ws.all_owned())
            .collect();
        let mut read_set: Vec<WindowId> = members.iter().copied().collect();
        for wid in self.store.hide_parked() {
            if !members.contains(&wid) {
                read_set.push(wid);
            }
        }
        let hidden = self.os.windows_are_hidden(&read_set);
        let (to_hide, to_show) = self.store.pending_for_reconcile(&self.workspaces, &hidden);
        // Hide first, then show — order doesn't matter but hide frees capacity.
        for wid in to_hide {
            // Only hide if still a member (pending set already checked, but
            // window may have been destroyed between pending calc and now).
            if self.window_may_act(wid) && self.find_workspace_of_any(wid).is_some() {
                self.on_window_hidden(wid);
            }
        }
        for wid in to_show {
            // Only show if hidden-tracked; pending already checked.
            if self.window_may_act(wid) && self.store.is_hidden(wid) {
                self.on_window_shown(wid);
            }
        }
    }

    /// Per-tick fullscreen exit probe: every fullscreen-parked window that
    /// no longer reports `AXFullScreen` reveals through the normal funnel
    /// (remembered workspace, capacity overflow beyond). Probing the parked
    /// set — never the tree — is what makes unconditional probing cheap.
    ///
    /// Suppressed while a wake resync is pending: a blacked-out AX reports
    /// *every* attribute as unreadable (→ `false`), which would mass-reveal
    /// fullscreened windows into a dead layout pass. The gate is the
    /// blackout module's `may_judge` — the same funnel the listing sweep
    /// and the dead-pid sweep ask.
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

    /// Safety net for windows whose WindowCreated notification never
    /// arrived (Firefox tear-offs / incognito often don't fire it, or
    /// fire while transiently non-manageable so the observer drops it).
    /// Also heals missing/unsettled observers on running non-excluded apps.
    /// Delegates to the shared discovery loop; see `sync_untracked_windows`.
    fn reconcile_new_windows_at(&mut self, now: Instant) {
        if !self.may_judge("discovery sweep") {
            return;
        }
        let pids: Vec<i32> = self
            .os
            .running_app_pids()
            .into_iter()
            .filter(|pid| !self.excluded_pids.contains(pid))
            .collect();
        for &pid in &pids {
            self.os.ensure_observer(pid);
        }
        self.sync_untracked_windows_at(pids, now);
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
        let popups: HashSet<WindowId> = self
            .workspaces
            .iter()
            .flat_map(|ws| ws.popup_ids())
            .collect();
        let mut affected: Vec<usize> = Vec::new();
        for idx in visible {
            if idx >= self.workspaces.len() {
                continue;
            }
            if !self.workspace_may_act(idx) {
                continue;
            }
            let targets = self.workspaces[idx].layout(self.gap_inner, self.gap_outer);
            let is_skipped = |wid: WindowId| {
                Some(wid) == drag_window || self.store.is_hidden(wid) || popups.contains(&wid)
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

    /// Reap any exited autostart child processes without blocking thread 0.
    pub(super) fn reap_autostart_children(&mut self) {
        self.autostart_children
            .retain_mut(|child| match child.try_wait() {
                Ok(None) => true,
                Ok(Some(status)) => {
                    log::debug!("Autostart child {} exited ({})", child.id(), status);
                    false
                }
                Err(e) => {
                    log::debug!("Autostart child {} try_wait failed: {}", child.id(), e);
                    false
                }
            });
    }

    #[cfg(test)]
    pub(super) fn force_window_sweep_for_test(&mut self) {
        self.last_window_sweep = Instant::now() - Duration::from_secs(5);
    }

    #[cfg(test)]
    pub(super) fn push_autostart_child_for_test(&mut self, child: std::process::Child) {
        self.autostart_children.push(child);
    }

    #[cfg(test)]
    pub(super) fn autostart_child_count(&self) -> usize {
        self.autostart_children.len()
    }
}

#[cfg(test)]
mod autostart_reap_tests {
    use crate::state::tests::common::setup_with_handle;

    #[test]
    fn reap_autostart_children_drops_exited_and_retains_running() {
        let mut sm = setup_with_handle(1).0;
        let exited = std::process::Command::new("sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        let running = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        sm.push_autostart_child_for_test(exited);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while sm.autostart_child_count() > 0 && std::time::Instant::now() < deadline {
            sm.reap_autostart_children();
            if sm.autostart_child_count() > 0 {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        assert_eq!(sm.autostart_child_count(), 0, "exited child must be reaped");

        // Running child is retained until killed.
        let running_id = running.id();
        sm.push_autostart_child_for_test(running);
        sm.reap_autostart_children();
        assert_eq!(sm.autostart_child_count(), 1);
        let _ = std::process::Command::new("kill")
            .arg(running_id.to_string())
            .status();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while sm.autostart_child_count() > 0 && std::time::Instant::now() < deadline {
            sm.reap_autostart_children();
            if sm.autostart_child_count() > 0 {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        assert_eq!(sm.autostart_child_count(), 0);
    }
}

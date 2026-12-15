use std::collections::HashSet;
use std::time::{Duration, Instant};

use super::StateManager;
use pengwm_core::tree::WindowId;

/// Tracks post-sleep AX blackout state (arm → probe → commit) and settle timing.
pub(super) struct WakeState {
    phase: WakePhase,
    deferred_fullscreen_probes: HashSet<WindowId>,
}

#[derive(Clone, Copy)]
enum WakePhase {
    Normal,
    Pending(WakeResync),
    Settling { committed_at: Instant },
}

impl Default for WakeState {
    fn default() -> Self {
        Self {
            phase: WakePhase::Normal,
            deferred_fullscreen_probes: HashSet::new(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct WakeResync {
    since: Instant,
    last_probe: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WakeProbe {
    force: bool,
    elapsed: Duration,
}

enum TopologyHealMode {
    Incremental,
    Force,
    WakeCommit,
}

impl WakeState {
    /// How often `on_tick` re-probes AX while a wake resync is pending.
    pub(super) const PROBE_INTERVAL: Duration = Duration::from_millis(500);
    /// Deadline after which wake resync commits even if AX never answers.
    pub(super) const DEADLINE: Duration = Duration::from_secs(20);
    /// Write-path gone grace during normal operation.
    pub(super) const NORMAL_GONE_GRACE: Duration = Duration::from_millis(250);
    /// Patient gone grace while a wake resync is pending, and length of the
    /// post-commit settle window before unreadable elements count as dead.
    pub(super) const WAKE_GONE_GRACE: Duration = Duration::from_secs(10);

    /// Arm a wake resync if none is pending. Returns `false` on duplicate
    /// notifications for the same wake (`NSWorkspaceDidWake` + `ScreensDidWake`).
    /// Preserves any deferred fullscreen probes across overlapping wakes so a
    /// probe queued during an earlier settle still fires once recovery settles.
    pub(super) fn arm(&mut self, now: Instant) -> bool {
        if matches!(self.phase, WakePhase::Pending(_)) {
            return false;
        }
        self.phase = WakePhase::Pending(WakeResync {
            since: now,
            last_probe: None,
        });
        true
    }

    pub(super) fn next_probe(&mut self, now: Instant) -> Option<WakeProbe> {
        let WakePhase::Pending(pending) = self.phase else {
            return None;
        };
        if let Some(last) = pending.last_probe {
            if now.saturating_duration_since(last) < Self::PROBE_INTERVAL {
                return None;
            }
        }
        self.phase = WakePhase::Pending(WakeResync {
            last_probe: Some(now),
            ..pending
        });
        let elapsed = now.saturating_duration_since(pending.since);
        Some(WakeProbe {
            force: elapsed >= Self::DEADLINE,
            elapsed,
        })
    }

    pub(super) fn commit(&mut self, now: Instant) {
        self.phase = WakePhase::Settling { committed_at: now };
    }

    pub(super) fn is_pending(&self) -> bool {
        matches!(self.phase, WakePhase::Pending(_))
    }

    pub(super) fn may_recover(&self) -> bool {
        !self.is_pending()
    }

    pub(super) fn may_judge_ax(&self, now: Instant) -> bool {
        match self.phase {
            WakePhase::Normal => true,
            WakePhase::Pending(_) => false,
            WakePhase::Settling { committed_at } => {
                now.saturating_duration_since(committed_at) >= Self::WAKE_GONE_GRACE
            }
        }
    }

    pub(super) fn gone_grace_at(&self, now: Instant) -> Duration {
        if !self.may_judge_ax(now) {
            Self::WAKE_GONE_GRACE
        } else {
            Self::NORMAL_GONE_GRACE
        }
    }

    pub(super) fn record_deferred_fullscreen_probe(&mut self, wid: WindowId) {
        self.deferred_fullscreen_probes.insert(wid);
    }

    pub(super) fn forget_window(&mut self, wid: WindowId) {
        self.deferred_fullscreen_probes.remove(&wid);
    }

    pub(super) fn drain_deferred_fullscreen_probes_if_settled(
        &mut self,
        now: Instant,
    ) -> Vec<WindowId> {
        match self.phase {
            WakePhase::Pending(_) => return Vec::new(),
            WakePhase::Settling { committed_at }
                if now.saturating_duration_since(committed_at) < Self::WAKE_GONE_GRACE =>
            {
                return Vec::new()
            }
            WakePhase::Settling { .. } => self.phase = WakePhase::Normal,
            WakePhase::Normal => {}
        }
        let mut probes: Vec<_> = self.deferred_fullscreen_probes.drain().collect();
        probes.sort_unstable();
        probes
    }
}

impl StateManager {
    /// Machine woke from sleep: arms the resync without touching AX inline.
    pub fn on_system_woke(&mut self) {
        self.on_system_woke_at(Instant::now());
    }

    pub(super) fn on_system_woke_at(&mut self, now: Instant) {
        self.cancel_drag();
        if !self.wake.arm(now) {
            log::debug!("System woke — resync already pending");
            return;
        }
        log::info!("System woke — deferring resync until AX responds");
    }

    /// Tick hook: retry the pending wake resync until AX answers or the
    /// deadline expires, then commit. Returns the post-commit timestamp when
    /// a commit happened (from `post_poll_clock`, which captures the real
    /// post-poll instant in production so slow synchronous AX calls never
    /// consume the 10 s settle window, while remaining deterministic in tests).
    pub(super) fn drive_wake_resync_with_clock(
        &mut self,
        now: Instant,
        post_poll_clock: impl FnOnce() -> Instant,
    ) -> Instant {
        let Some(probe) = self.wake.next_probe(now) else {
            return now;
        };
        if let Some(commit_now) = self.try_wake_resync(probe.force, now, post_poll_clock) {
            log::info!("Wake resync committed {:?} after wake", probe.elapsed);
            commit_now
        } else {
            log::debug!("Wake resync: AX not answering yet, retrying");
            now
        }
    }

    #[cfg(test)]
    pub(super) fn drive_wake_resync(&mut self, now: Instant) -> Instant {
        self.drive_wake_resync_with_clock(now, || now)
    }

    #[cfg(test)]
    pub(super) fn wake_resync_pending(&self) -> bool {
        self.wake.is_pending()
    }

    pub(super) fn may_recover(&self, sweep: &str) -> bool {
        if self.wake.may_recover() {
            return true;
        }
        log::debug!("{}: skipped — wake resync pending", sweep);
        false
    }

    pub(super) fn may_judge_ax(&self, sweep: &str, now: Instant) -> bool {
        if self.wake.may_judge_ax(now) {
            return true;
        }
        log::debug!(
            "{}: skipped — wake resync or settle protection active",
            sweep
        );
        false
    }

    /// Shared topology heal for hotplug/tick sync and wake commit: preserves
    /// membership and manual moves (ADR-0006), keeps surviving workspace pills,
    /// clears the appropriate layout-write state, and hides newly-parked
    /// workspaces. Returns workspaces to re-layout when changes occurred (or
    /// always on wake commit).
    fn heal_topology(&mut self, mode: TopologyHealMode, now: Instant) -> Option<Vec<usize>> {
        let displays = match mode {
            TopologyHealMode::Incremental => self.os.sync_displays(),
            TopologyHealMode::Force | TopologyHealMode::WakeCommit => self.os.refresh_displays(),
        };
        let previous: Vec<_> = self.workspaces.iter().map(|ws| ws.monitor_id).collect();
        let primary = self.os.primary_display_id();
        let mut sync = self.displays.sync(&mut self.workspaces, &displays, primary);
        if let Some(target) = self.relocate_detached_overflow(&previous, &displays, primary) {
            if !sync.relayout.contains(&target) {
                sync.relayout.push(target);
            }
        }
        if !matches!(mode, TopologyHealMode::WakeCommit) && sync.is_noop() {
            return None;
        }
        self.cancel_drag();
        self.retain_workspace_pills();
        match mode {
            TopologyHealMode::Incremental | TopologyHealMode::Force => {
                log::info!(
                    "topology changed: shown {:?}, hidden {:?}, re-parked {:?}, re-laid {:?} — incremental heal",
                    sync.shown,
                    sync.hidden,
                    sync.repark,
                    sync.relayout
                );
                self.layout_writer.clear_topology();
            }
            TopologyHealMode::WakeCommit => {
                self.layout_writer.clear_on_wake();
            }
        }
        for idx in sync.hidden {
            self.hide_workspace_at(idx, now);
        }
        for idx in sync.repark {
            if idx < self.workspaces.len() {
                self.hide_workspace_at(idx, now);
            }
        }
        Some(sync.relayout)
    }

    #[cfg(test)]
    pub(super) fn run_topology_sync(&mut self) {
        self.run_topology_sync_at(Instant::now());
    }

    pub(super) fn run_topology_sync_at(&mut self, now: Instant) {
        self.run_topology_sync_with_mode(TopologyHealMode::Incremental, now);
    }

    fn run_topology_sync_forced(&mut self) {
        self.run_topology_sync_with_mode(TopologyHealMode::Force, Instant::now());
    }

    fn run_topology_sync_with_mode(&mut self, mode: TopologyHealMode, now: Instant) {
        if !self.may_recover("topology sync") {
            return;
        }
        let Some(relayout) = self.heal_topology(mode, now) else {
            return;
        };
        for idx in relayout {
            if idx < self.workspaces.len() {
                self.apply_layout_at(idx, now);
            }
        }
        self.publish_bar_state();
    }

    pub fn on_monitor_added(&mut self, _display_id: u32) {
        self.run_topology_sync_forced();
    }

    pub fn on_monitor_removed(&mut self, _display_id: u32) {
        self.run_topology_sync_forced();
    }

    pub fn on_monitor_resized(&mut self, _display_id: u32) {
        self.run_topology_sync_forced();
    }

    pub fn on_display_reconfigured(&mut self) {
        self.run_topology_sync_forced();
    }

    fn try_wake_resync(
        &mut self,
        force: bool,
        now: Instant,
        post_poll_clock: impl FnOnce() -> Instant,
    ) -> Option<Instant> {
        let pids: Vec<i32> = self
            .os
            .running_app_pids()
            .into_iter()
            .filter(|pid| !self.excluded_pids.contains(pid))
            .collect();
        if !force && !self.os.probe_ax_ready(&pids) {
            return None;
        }
        for pid in &pids {
            self.os.attach_observer(*pid);
        }
        let polled = self.os.poll_windows_for_pids(&pids);

        // Anchor Wake settle after synchronous observer replacement and
        // authoritative polling finish so slow apps cannot consume the 10 s
        // settle window before commit completes.
        let commit_now = post_poll_clock().max(now);
        self.wake.commit(commit_now);
        self.cancel_drag();

        log::info!("System woke — resyncing windows and displays");
        self.refresh_space_gate(commit_now, true);
        let _ = self.heal_topology(TopologyHealMode::WakeCommit, commit_now);
        self.last_window_sweep = super::reconcile::immediate_sweep_timestamp(commit_now);
        self.last_full_pid_discovery = commit_now;
        self.refresh_os_focus_baseline();
        self.discover_listed_windows_at(polled, "wake resync", commit_now);

        let visible: Vec<usize> = self.displays.active().values().copied().collect();
        for idx in visible {
            if idx < self.workspaces.len() {
                self.apply_layout_at(idx, commit_now);
            }
        }
        self.reveal_stack(None);
        self.publish_bar_state();
        Some(commit_now)
    }
}

#[cfg(test)]
#[path = "tests/unit/blackout.rs"]
mod tests;

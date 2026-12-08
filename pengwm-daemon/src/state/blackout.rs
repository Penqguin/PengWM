use std::time::{Duration, Instant};

use super::StateManager;

/// Owns the AX blackout, wake resync lifecycle (arm → probe → commit),
/// judgment suppression while blacked out, and unified topology healing.
///
/// Two rules govern every structural sweep:
/// - **No structural judgment while a resync is pending.** Every sweep asks
///   `may_judge` instead of re-deriving suppression.
/// - **`NoAnswer` is no judgment.** Sweeps unwrap `WindowListing::as_answered`,
///   accepting empty `Answered` lists and stopping `NoAnswer` cold.
///
/// Wake state stays private in `WakeState`, passing `gone_grace()` one-way into
/// `LayoutWriter` and resolving all time checks against caller-supplied `now`.
#[derive(Default)]
pub(super) struct WakeState {
    pending: Option<WakeResync>,
    committed_at: Option<Instant>,
}

#[derive(Debug, Clone, Copy)]
struct WakeResync {
    since: Instant,
    last_probe: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WakeProbe {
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
    pub(super) fn arm(&mut self, now: Instant) -> bool {
        if self.pending.is_some() {
            return false;
        }
        self.pending = Some(WakeResync {
            since: now,
            last_probe: None,
        });
        true
    }

    fn next_probe(&mut self, now: Instant) -> Option<WakeProbe> {
        let pending = self.pending?;
        if let Some(last) = pending.last_probe {
            if now.saturating_duration_since(last) < Self::PROBE_INTERVAL {
                return None;
            }
        }
        self.pending = Some(WakeResync {
            last_probe: Some(now),
            ..pending
        });
        let elapsed = now.saturating_duration_since(pending.since);
        Some(WakeProbe {
            force: elapsed >= Self::DEADLINE,
            elapsed,
        })
    }

    fn commit(&mut self, now: Instant) {
        self.pending = None;
        self.committed_at = Some(now);
    }

    pub(super) fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn in_settle(&self, now: Instant) -> bool {
        self.committed_at
            .is_some_and(|t| now.saturating_duration_since(t) < Self::WAKE_GONE_GRACE)
    }

    pub(super) fn gone_grace(&self) -> Duration {
        if self.pending.is_some() {
            Self::WAKE_GONE_GRACE
        } else {
            Self::NORMAL_GONE_GRACE
        }
    }
}

impl StateManager {
    /// Machine woke from sleep: arms the resync without touching AX inline.
    pub fn on_system_woke(&mut self) {
        self.on_system_woke_at(Instant::now());
    }

    pub(super) fn on_system_woke_at(&mut self, now: Instant) {
        if !self.wake.arm(now) {
            log::debug!("System woke — resync already pending");
            return;
        }
        log::info!("System woke — deferring resync until AX responds");
    }

    /// True within the post-commit settle window where listings may answer
    /// before window-element reads do.
    pub(super) fn in_wake_settle(&self, now: Instant) -> bool {
        self.wake.in_settle(now)
    }

    /// Tick hook: retry the pending wake resync until AX answers or the
    /// deadline expires, then commit.
    pub(super) fn drive_wake_resync(&mut self, now: Instant) {
        let Some(probe) = self.wake.next_probe(now) else {
            return;
        };
        if self.try_wake_resync(probe.force, now) {
            log::info!("Wake resync committed {:?} after wake", probe.elapsed);
        } else {
            log::debug!("Wake resync: AX not answering yet, retrying");
        }
    }

    /// True while a wake resync is still waiting on AX.
    #[cfg(test)]
    pub(super) fn wake_resync_pending(&self) -> bool {
        self.wake.is_pending()
    }

    /// The one funnel every judgment sweep asks: "may I judge?"
    pub(super) fn may_judge(&self, sweep: &str) -> bool {
        if !self.wake.is_pending() {
            return true;
        }
        log::debug!("{}: skipped — wake resync pending", sweep);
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
        if !matches!(mode, TopologyHealMode::WakeCommit)
            && self.displays.is_in_sync(&self.workspaces, &displays)
        {
            return None;
        }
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

    /// Incremental topology heal for the 2 s tick poll (gated by C-level display snapshots).
    pub fn run_topology_sync(&mut self) {
        self.run_topology_sync_at(Instant::now());
    }

    pub(super) fn run_topology_sync_at(&mut self, now: Instant) {
        self.run_topology_sync_with_mode(TopologyHealMode::Incremental, now);
    }

    fn run_topology_sync_forced(&mut self) {
        self.run_topology_sync_with_mode(TopologyHealMode::Force, Instant::now());
    }

    fn run_topology_sync_with_mode(&mut self, mode: TopologyHealMode, now: Instant) {
        if !self.may_judge("topology sync") {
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

    fn try_wake_resync(&mut self, force: bool, now: Instant) -> bool {
        let pids: Vec<i32> = self
            .os
            .running_app_pids()
            .into_iter()
            .filter(|pid| !self.excluded_pids.contains(pid))
            .collect();
        for pid in &pids {
            self.os.attach_observer(*pid);
        }
        let polled = self.os.poll_windows_for_pids(&pids);
        let any_windows = polled
            .iter()
            .any(|(_, listing)| listing.as_answered().is_some_and(|wins| !wins.is_empty()));
        if !any_windows && !force {
            return false;
        }

        self.wake.commit(now);

        log::info!("System woke — resyncing windows and displays");
        self.refresh_space_gate(now, true);
        let _ = self.heal_topology(TopologyHealMode::WakeCommit, now);
        self.last_window_sweep = now.checked_sub(Duration::from_secs(5)).unwrap_or(now);
        self.last_full_pid_discovery = now;
        self.refresh_os_focus_baseline();
        self.discover_listed_windows(polled, "wake resync");

        let visible: Vec<usize> = self.displays.active().values().copied().collect();
        for idx in visible {
            if idx < self.workspaces.len() {
                self.apply_layout_at(idx, now);
            }
        }
        self.reveal_stack(None);
        self.publish_bar_state();
        true
    }
}

#[cfg(test)]
#[path = "tests/unit/blackout.rs"]
mod tests;

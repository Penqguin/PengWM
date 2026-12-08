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
        let previous: Vec<_> = self.workspaces.iter().map(|ws| ws.monitor_id).collect();
        let displays = self.os.refresh_displays();
        let primary = self.os.primary_display_id();
        let mut sync = self.displays.sync(&mut self.workspaces, &displays, primary);
        if let Some(target) = self.relocate_detached_overflow(&previous, &displays, primary) {
            if !sync.relayout.contains(&target) {
                sync.relayout.push(target);
            }
        }
        if matches!(mode, TopologyHealMode::Incremental) && sync.is_noop() {
            return None;
        }
        self.retain_workspace_pills();
        match mode {
            TopologyHealMode::Incremental => {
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

    /// Incremental topology heal for monitor events and tick polling.
    pub fn run_topology_sync(&mut self) {
        self.run_topology_sync_at(Instant::now());
    }

    pub(super) fn run_topology_sync_at(&mut self, now: Instant) {
        if !self.may_judge("topology sync") {
            return;
        }
        let Some(relayout) = self.heal_topology(TopologyHealMode::Incremental, now) else {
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
        self.run_topology_sync();
    }

    pub fn on_monitor_removed(&mut self, _display_id: u32) {
        self.run_topology_sync();
    }

    pub fn on_monitor_resized(&mut self, _display_id: u32) {
        self.run_topology_sync();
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
        let _ = self.heal_topology(TopologyHealMode::WakeCommit, now);
        self.last_window_sweep = now.checked_sub(Duration::from_secs(5)).unwrap_or(now);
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
mod tests {
    use super::*;
    use crate::adapter::WindowListing;
    use crate::adapter_test::Fault;
    use crate::state::tests::common::setup_with_handle;
    use pengwm_core::command::BarMessage;

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    #[test]
    fn wake_state_arms_once_paces_probes_and_enforces_deadline() {
        let mut wake = WakeState::default();
        let t0 = Instant::now();
        assert!(!wake.is_pending());
        assert_eq!(wake.gone_grace(), WakeState::NORMAL_GONE_GRACE);

        assert!(wake.arm(t0));
        assert!(!wake.arm(t0 + ms(10)), "duplicate wake stays one-shot");
        assert!(wake.is_pending());
        assert_eq!(wake.gone_grace(), WakeState::WAKE_GONE_GRACE);

        // First probe fires immediately; second inside 500ms is throttled.
        assert_eq!(
            wake.next_probe(t0),
            Some(WakeProbe {
                force: false,
                elapsed: Duration::ZERO
            })
        );
        assert_eq!(wake.next_probe(t0 + ms(499)), None);
        assert_eq!(
            wake.next_probe(t0 + ms(500)),
            Some(WakeProbe {
                force: false,
                elapsed: ms(500)
            })
        );

        // Just before deadline: not forced; at deadline: forced.
        assert_eq!(
            wake.next_probe(t0 + WakeState::DEADLINE - ms(1)),
            Some(WakeProbe {
                force: false,
                elapsed: WakeState::DEADLINE - ms(1)
            })
        );
        assert_eq!(
            wake.next_probe(t0 + WakeState::DEADLINE + ms(500)),
            Some(WakeProbe {
                force: true,
                elapsed: WakeState::DEADLINE + ms(500)
            })
        );

        let commit_t = t0 + WakeState::DEADLINE + ms(500);
        wake.commit(commit_t);
        assert!(!wake.is_pending());
        assert_eq!(wake.gone_grace(), WakeState::NORMAL_GONE_GRACE);
        assert!(wake.in_settle(commit_t));
        assert!(wake.in_settle(commit_t + WakeState::WAKE_GONE_GRACE - ms(1)));
        assert!(!wake.in_settle(commit_t + WakeState::WAKE_GONE_GRACE));
    }

    #[test]
    fn an_unreadable_element_inside_the_wake_settle_window_is_not_a_death() {
        let (mut sm, handle) = setup_with_handle(1);
        sm.on_window_created(100, 42);
        sm.on_window_created(200, 42);
        let mut now = Instant::now();

        sm.on_system_woke_at(now);
        now += WakeState::DEADLINE;
        sm.drive_wake_resync(now);
        assert!(!sm.wake_resync_pending(), "deadline forces commit");

        handle.set_fault(100, Fault::Gone);
        handle.unlist_window(42, 100);
        sm.force_window_sweep_for_test();
        sm.on_tick_at(now);
        assert!(
            sm.store.contains(100),
            "an unreadable element inside the wake settle window was judged dead"
        );

        now += WakeState::WAKE_GONE_GRACE + ms(1);
        sm.on_tick_at(now);
        assert!(
            !sm.store.contains(100),
            "outside the settle window the untrack must proceed"
        );
    }

    #[test]
    fn may_judge_gates_on_the_resync_state() {
        let (mut sm, _handle) = setup_with_handle(1);
        let mut now = Instant::now();
        assert!(sm.may_judge("test sweep"), "no blackout — judgment is free");
        sm.on_system_woke_at(now);
        assert!(
            !sm.may_judge("test sweep"),
            "while a resync is pending, no structural judgment"
        );
        now += WakeState::DEADLINE;
        sm.drive_wake_resync(now);
        assert!(sm.may_judge("test sweep"));
    }

    #[test]
    fn wake_resync_retains_pills_and_batches_app_identity_across_discovered_windows() {
        use std::sync::mpsc;
        use std::sync::{Arc, Mutex};

        let (tx, _) = mpsc::sync_channel(64);
        let dispatcher = Arc::new(Mutex::new(crate::key_dispatch::KeyDispatcher::new(
            crate::config::keybinds::KeybindConfig::default(),
            crate::key_dispatch::PrefixConfig::default(),
        )));
        let mut adapter = crate::adapter_test::TestAdapter::new();
        adapter.displays = vec![crate::adapter::DisplayInfo {
            id: 1,
            origin: (0, 0),
            size: (1920, 1080),
        }];
        adapter.frontmost = std::cell::Cell::new(Some(42));
        adapter.running_apps.borrow_mut().extend([42, 77]);
        adapter.windows.borrow_mut().insert(42, vec![100]);
        adapter.window_pids.borrow_mut().insert(100, 42);
        let handle = crate::adapter_test::TestHandle::new(adapter);
        let (bar_tx, bar_rx) = mpsc::sync_channel(64);
        let mut sm = StateManager::new(
            tx,
            crate::config::Settings::default(),
            dispatcher,
            Box::new(handle.shared()),
            crate::ui::UiHandle::from_channel(bar_tx),
            vec![],
        );
        sm.on_window_created(100, 42);
        while bar_rx.try_recv().is_ok() {}

        // Three new windows across two pids appear during sleep.
        handle.inject_window(42, 301);
        handle.inject_window(42, 302);
        handle.inject_window(77, 401);
        let calls_before = handle.app_identities_calls();

        let now = Instant::now();
        sm.on_system_woke_at(now);
        sm.drive_wake_resync(now);

        assert_eq!(
            handle.app_identities_calls() - calls_before,
            1,
            "wake resync must batch App identity into one call per pass"
        );
        let mut saw_pill_retain = false;
        while let Ok(msg) = bar_rx.try_recv() {
            if matches!(msg, BarMessage::PillRetain { .. }) {
                saw_pill_retain = true;
            }
        }
        assert!(
            saw_pill_retain,
            "wake resync must retain workspace pills like incremental topology heal"
        );
    }

    #[test]
    fn no_answer_is_never_evidence_but_an_answered_empty_listing_is() {
        assert!(WindowListing::NoAnswer.as_answered().is_none());
        assert!(WindowListing::Answered(vec![]).as_answered().is_some());
        assert!(WindowListing::Answered(vec![10, 20])
            .as_answered()
            .is_some());
    }
}

use crate::adapter::OsAdapter;
use crate::config::Settings;
use crate::event_loop::DaemonEvent;
use crate::key_dispatch::{KeyDispatcher, PrefixConfig};
use crate::ui::UiHandle;
use pengwm_core::command::{BarMessage, BarState, BarWorkspace};
use pengwm_core::layout::Rect;
use pengwm_core::tree::WindowId;
use pengwm_core::workspace::Workspace;
use std::collections::{HashMap, HashSet};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub mod blackout;
pub mod bootstrap;
pub mod commands;
pub mod display;
pub mod drag;
mod focus;
pub mod layout_writer;
pub mod lifecycle;
mod membership;
mod persistence;
mod pill;
pub mod reconcile;
pub mod session;
pub mod space_gate;
pub mod store;
#[cfg(test)]
mod tests;
pub mod untracked;
use self::display::DisplaySet;
use self::drag::DragState;
use self::layout_writer::LayoutWriter;
use self::store::WindowStore;

/// Propagate the popup overlay ratio from settings to every workspace.
/// One definition for the two callers: construction and config reload.
fn set_popup_ratio(workspaces: &mut [Workspace], ratio: f64) {
    for ws in workspaces.iter_mut() {
        ws.popup_ratio = ratio;
    }
}

fn set_magnify_ratio(workspaces: &mut [Workspace], ratio: f64) {
    for ws in workspaces.iter_mut() {
        ws.magnify_ratio = ratio;
    }
}

pub struct StateManager {
    workspaces: Vec<Workspace>,
    displays: DisplaySet,
    store: WindowStore,
    os: Box<dyn OsAdapter>,
    event_tx: mpsc::SyncSender<DaemonEvent>,
    gap_outer: f64,
    gap_inner: f64,
    dispatcher: Arc<Mutex<KeyDispatcher>>,
    /// Share of the split the first window takes in the `main-*` presets.
    main_ratio: f64,
    restricted_apps: Vec<String>,
    pub(crate) ui: UiHandle,
    /// Pids whose windows are never managed by the WM — notably our own
    /// daemon pid, whose transient HUD pill windows must not be tiled.
    excluded_pids: Vec<i32>,
    /// Bundles whose windows are untracked — never tiled, never parked, on
    /// top across workspace switches (ADR-0002). Matched like
    /// `restricted_apps` at creation time only.
    float_apps: Vec<String>,
    /// When false, the structural overlay gate is ignored at *routing*:
    /// windows that are untracked only because of a non-normal CG window
    /// level tile again. Cached classes persist (first-classification-
    /// wins), so this affects windows discovered after the change.
    float_level_overlays: bool,
    new_window_placement: crate::config::NewWindowPlacement,
    last_layout_rects: HashMap<WindowId, Rect>,
    /// pid → menubar app label, cached. Labels resolve over synchronous
    /// AX reads (each one drawing against the 250 ms message budget), so
    /// the bar snapshot's cost must not scale with window count ×
    /// publishes. Resolved answers are cached positively; an app the OS
    /// could not name is cached *negatively* for `LABEL_NEG_TTL` — a
    /// hiccup still retries (after the TTL), but a pid that never resolves
    /// costs at most one lookup per TTL instead of two O(apps) NSWorkspace
    /// scans on every publish. Entries live until the pid dies
    /// (`on_app_terminated`).
    app_labels: HashMap<i32, AppLabel>,
    /// Layout-write policy and the maps it reasons about (skip-if-unchanged,
    /// read-before-write, gone grace, pin backoff, hidden seeding). Owned by
    /// `LayoutWriter` — `StateManager` never touches the maps directly.
    layout_writer: LayoutWriter,
    drag: DragState,
    /// Native-Space gate (ADR-0007): limbo state, deferred hides, and poll
    /// throttle, owned privately in `space_gate.rs`.
    space_gate: space_gate::SpaceGate,
    /// Set when `Command::Quit` is handled; the event loop polls this and
    /// returns so the daemon process can exit.
    shutdown_requested: bool,
    cached_hidden_strategy: Option<crate::config::HiddenStrategy>,
    /// `[windows] fullscreen` strategy, cached from the last config load.
    /// `Park` untitles native-fullscreen windows (the probe + parking
    /// machinery); `Tile` disables every probe and parks nothing.
    cached_fullscreen_strategy: Option<crate::config::FullscreenStrategy>,
    focus_first_on_switch: bool,
    pill_enabled: bool,
    pill_duration_ms: u64,
    /// Last time `on_tick` swept `poll_windows_for_pid` for windows whose
    /// `WindowCreated` notification was missed (Firefox tear-offs / incognito:
    /// no AX notification, or a transient non-manageable subrole at creation).
    /// Throttled so the AX query storm doesn't run on every tick.
    last_window_sweep: Instant,
    /// AX blackout, wake resync lifecycle, and post-commit settle state.
    wake: blackout::WakeState,
    /// Placement seatbelt, diagnostic snapshot projection, live recovery,
    /// and throttled atomic session persistence.
    persistence: persistence::SessionPersistence,
    /// Quiet work, switch protection, and settled observation memory.
    focus: focus::FocusState,
    /// Spawned autostart child handles reaped non-blockingly via `try_wait` on
    /// the 2 s sweep (zero reaper threads).
    autostart_children: Vec<std::process::Child>,
}

use crate::adapter::AppIdentity;

/// A menubar app label: a resolved name, or a timestamped "could not
/// resolve" verdict. The negative side bounds the retry cost of a pid the
/// OS refuses to name without giving up on it — after `LABEL_NEG_TTL` the
/// pid is asked again, so an app that names itself late still gets its
/// real label.
#[derive(Debug, Clone)]
enum AppLabel {
    Pos(String),
    Neg(Instant),
}

/// How long a failed label resolution silences retries. Long enough to
/// absorb an AX hiccup spanning many publishes, short enough that a
/// late-naming app is relabeled within a bar refresh or two.
const LABEL_NEG_TTL: Duration = Duration::from_secs(30);

/// A per-manager harness session path: unique within the process so
/// parallel test threads never race on one file. Not `#[cfg(test)]`:
/// the `cfg!(test)` branch that calls it is a runtime `false` in prod
/// builds, not a cfg-stripped one — the function must exist everywhere
/// even though only the test build reaches it.
fn test_session_path() -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "pengwm-test-session-{}.toml",
        SEQ.fetch_add(1, Ordering::Relaxed)
    ))
}

impl StateManager {
    pub fn new(
        event_tx: mpsc::SyncSender<DaemonEvent>,
        settings: Settings,
        dispatcher: Arc<Mutex<KeyDispatcher>>,
        mut os: Box<dyn OsAdapter>,
        ui: UiHandle,
        excluded_pids: Vec<i32>,
    ) -> Self {
        let display_infos = os.active_displays();
        let mut store = WindowStore::new();
        // Try session restore (topology + active + gaps) when enabled.
        // Skipped in `cargo test` so unit tests start from a deterministic
        // fresh state; session restore is exercised via `session::tests`.
        let mut maybe_session = if settings.restore_last_session && !cfg!(test) {
            session::load_default()
        } else {
            None
        };
        if let Some(session) = maybe_session.as_mut() {
            crate::state::bootstrap::migrate_legacy_default_session(session, &settings);
        }

        let primary_id = os.primary_display_id();
        let assembled = crate::state::bootstrap::assemble(
            &display_infos,
            primary_id,
            &settings,
            maybe_session.as_ref(),
        );
        let workspaces = assembled.workspaces;
        let displays = assembled.displays;
        let use_session = assembled.use_session;
        let entries = assembled.entries;
        let (gap_outer, gap_inner) = (assembled.gap_outer, assembled.gap_inner);
        let mut workspaces = workspaces;
        set_popup_ratio(&mut workspaces, settings.windows.popup_ratio);
        set_magnify_ratio(&mut workspaces, settings.windows.magnify_ratio);

        let autostart_children = if !use_session && !cfg!(test) {
            crate::state::bootstrap::maybe_autostart(&entries, use_session)
        } else {
            Vec::new()
        };

        let mut boot_pids = os.running_app_pids();
        if let Some(session) = maybe_session.as_ref() {
            let running: HashSet<_> = os.running_pids_any_policy().into_iter().collect();
            boot_pids.extend(
                session
                    .live_windows
                    .iter()
                    .map(|record| record.identity.pid)
                    .filter(|pid| running.contains(pid)),
            );
        }
        boot_pids.sort_unstable();
        boot_pids.dedup();
        for &pid in &boot_pids {
            os.attach_observer(pid);
        }
        for (pid, listing) in os.poll_windows_for_pids(&boot_pids) {
            if let crate::adapter::WindowListing::Answered(windows) = listing {
                for window_id in windows {
                    store.register(window_id, pid);
                    let _ = event_tx.try_send(DaemonEvent::WindowCreated(window_id, pid));
                }
            }
        }

        let pill_enabled = settings.pill_enabled && !ui.is_headless();
        let mut state = Self {
            workspaces,
            displays,
            store,
            os,
            event_tx,
            gap_outer,
            gap_inner,
            dispatcher,
            main_ratio: pengwm_core::workspace::clamp_main_ratio(settings.main_ratio),
            restricted_apps: settings.restricted_apps,
            ui,
            excluded_pids,
            float_apps: settings.windows.float_apps.clone(),
            float_level_overlays: settings.windows.float_level_overlays,
            new_window_placement: settings.windows.new_window_placement,
            last_layout_rects: HashMap::new(),
            app_labels: HashMap::new(), // pid → AppLabel (positive or timestamped negative)
            layout_writer: LayoutWriter::new(),
            drag: DragState::new(),
            space_gate: space_gate::SpaceGate::default(),
            shutdown_requested: false,
            cached_hidden_strategy: Some(settings.windows.hidden_strategy),
            cached_fullscreen_strategy: Some(settings.windows.fullscreen),
            focus_first_on_switch: settings.focus_first_on_switch,
            pill_enabled,
            pill_duration_ms: settings.pill_duration_ms,
            // Force an immediate background sweep on the first tick: login-time
            // Firefox is often still transient (not manageable / not resizable)
            // during the bootstrap poll, and apps launching concurrently may
            // miss early notifications — the first sweep + misplaced reconcile
            // is the startup second pass.
            last_window_sweep: Instant::now() - Duration::from_secs(5),
            wake: blackout::WakeState::default(),
            persistence: persistence::SessionPersistence::new(
                if cfg!(test) {
                    // Tests exercise the real save funnel against a harness
                    // path, never the user's file (mirrors the
                    // deterministic-fresh-state rule for restore above).
                    // Unique per manager: tests run in parallel threads
                    // within one process and must not race on one file.
                    test_session_path()
                } else {
                    session::session_file_path()
                },
                Instant::now(),
            ),
            focus: focus::FocusState::default(),
            autostart_children,
        };

        // Arm the native-space gate before the first hide/layout: starting
        // the daemon while a display shows Desktop 2 must not tile or hide
        // anything there.
        state.refresh_space_gate(Instant::now(), true);

        if let Some(session) = maybe_session.as_ref().filter(|_| use_session) {
            state.restore_live_windows(&session.live_windows);
        }

        // Hide every workspace that isn't the active one for its monitor.
        // On fresh init that's all i != 0; on session restore it's the saved active set.
        let active_set: std::collections::HashSet<usize> =
            state.displays.active().values().copied().collect();
        for i in 0..state.workspaces.len() {
            if !active_set.contains(&i) {
                state.hide_workspace(i);
            }
        }

        state.init_focus_state();
        state.publish_bar_state();
        state
    }

    fn active_workspace_idx(&self) -> usize {
        self.displays.active_workspace_idx(&self.workspaces)
    }

    /// The identity reads for one pid (see `AppIdentity`): one memoized
    /// adapter ask, not two `runningApplications` scans.
    pub(super) fn app_identity(&self, pid: i32) -> AppIdentity {
        self.os.app_identity(pid)
    }

    /// Global workspace a window of `pid` routes to per the app routing
    /// config — the one ask with the `OsAdapter` identity reads; the
    /// planner stays pure over the already-fetched bundle/name options.
    /// The options come from the caller's `AppIdentity` so a pass pays
    /// the NSWorkspace scans once per pid, not once per window.
    pub(super) fn routed_workspace_for(&self, identity: &AppIdentity) -> Option<usize> {
        if self.new_window_placement != crate::config::NewWindowPlacement::AppRules {
            return None;
        }
        self.displays.routed_workspace_idx(
            &self.workspaces,
            identity.bundle.as_deref(),
            identity.name.as_deref(),
        )
    }

    /// True once `Command::Quit` has been handled; the event loop polls this
    /// to know when to stop running.
    pub fn shutdown_requested(&self) -> bool {
        self.shutdown_requested
    }

    fn reload_config(&mut self) {
        self.reload_config_from(&crate::config::config_file_path());
    }

    pub(super) fn reload_config_from(&mut self, path: &std::path::Path) {
        log::info!("Reloading config...");
        let (updated_settings, updated_keybinds) = match crate::config::loader::load_from(path) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("Failed to reload config: {}. Keeping previous config.", e);
                return;
            }
        };
        self.apply_reloaded_config(updated_settings, updated_keybinds);
    }

    pub(super) fn apply_reloaded_config(
        &mut self,
        updated_settings: Settings,
        updated_keybinds: crate::config::keybinds::KeybindConfig,
    ) {
        match self.dispatcher.lock() {
            Ok(mut dispatcher) => {
                let count = dispatcher.reload(
                    updated_keybinds,
                    PrefixConfig::parse_or_default(
                        &updated_settings.prefix,
                        updated_settings.prefix_timeout_ms,
                    ),
                );
                log::info!("Config reloaded ({count} bindings)");
            }
            Err(_) => log::warn!("Key dispatcher mutex poisoned during reload"),
        }
        if self.ui.is_headless() {
            if updated_settings.menubar.enabled || updated_settings.pill_enabled {
                log::warn!(
                    "PengWM started in Headless mode (menubar and workspace pills disabled); restart pengwm to enable UI surfaces"
                );
                eprintln!(
                    "warning: PengWM started in Headless mode; restart pengwm to enable the menubar or workspace pills."
                );
            }
            self.configure_pills(false, updated_settings.pill_duration_ms);
        } else {
            self.configure_pills(
                updated_settings.pill_enabled,
                updated_settings.pill_duration_ms,
            );
            self.ui
                .set_menubar_enabled(updated_settings.menubar.enabled);
        }
        self.gap_outer = updated_settings.gap_outer.max(0) as f64;
        self.gap_inner = updated_settings.gap_inner.max(0) as f64;
        self.main_ratio = pengwm_core::workspace::clamp_main_ratio(updated_settings.main_ratio);
        self.displays.set_max_tiles(updated_settings.max_tiles);
        self.restricted_apps = updated_settings.restricted_apps;
        self.cached_hidden_strategy = Some(updated_settings.windows.hidden_strategy);
        self.cached_fullscreen_strategy = Some(updated_settings.windows.fullscreen);
        self.float_apps = updated_settings.windows.float_apps.clone();
        self.float_level_overlays = updated_settings.windows.float_level_overlays;
        self.new_window_placement = updated_settings.windows.new_window_placement;
        set_popup_ratio(&mut self.workspaces, updated_settings.windows.popup_ratio);
        set_magnify_ratio(&mut self.workspaces, updated_settings.windows.magnify_ratio);
        self.focus_first_on_switch = updated_settings.focus_first_on_switch;
        self.displays
            .set_entries(if updated_settings.workspaces.is_empty() {
                crate::config::default_workspaces()
            } else {
                updated_settings.workspaces.clone()
            });
        for idx in 0..self.workspaces.len() {
            self.fill_workspace_slots(idx);
            if self.displays.is_visible(idx, &self.workspaces) {
                self.apply_layout(idx);
            }
        }
        self.publish_bar_state();
        log::info!(
            "Config reloaded (gaps: {}/{})",
            self.gap_outer,
            self.gap_inner
        );
    }

    fn hide_workspace(&mut self, workspace_idx: usize) {
        self.hide_workspace_at(workspace_idx, Instant::now());
    }

    pub(super) fn hide_workspace_at(&mut self, workspace_idx: usize, now: Instant) {
        let window_ids = self.workspaces[workspace_idx].all_owned();
        self.hide_windows_for_workspace(workspace_idx, &window_ids, now);
    }

    /// Hide any subset of windows assigned to `workspace_idx` — shared by
    /// workspace-wide switches/topology heals and per-window routing/deferred
    /// hide drains. Defers cleanly while the workspace's display sits in Space
    /// limbo.
    pub(super) fn hide_windows_for_workspace(
        &mut self,
        workspace_idx: usize,
        window_ids: &[WindowId],
        now: Instant,
    ) {
        if window_ids.is_empty() {
            return;
        }
        if !self.workspace_may_act(workspace_idx) {
            log::debug!(
                "hide_windows_for_workspace idx={} deferred — display {} on a non-first native desktop",
                workspace_idx,
                self.workspaces[workspace_idx].monitor_id
            );
            for &window_id in window_ids {
                self.space_gate.defer_hide(window_id, workspace_idx);
            }
            return;
        }
        let placement = self.hidden_placement_for_workspace(workspace_idx);
        let placements: HashMap<WindowId, pengwm_core::layout::HidePlacement> =
            window_ids.iter().map(|&wid| (wid, placement)).collect();
        log::debug!(
            "hide_windows_for_workspace idx={} mon={} strategy={:?} placement={:?} windows={:?}",
            workspace_idx,
            self.workspaces[workspace_idx].monitor_id,
            self.windows_hidden_strategy(),
            placement,
            placements.keys()
        );
        self.os.hide_windows(&placements);
        self.layout_writer
            .seed_hidden(placement.rect(), placements.keys().copied(), now);
    }

    /// The hide placement for tree windows of one workspace — shared across all
    /// workspace and single-window hide paths.
    fn hidden_placement_for_workspace(
        &self,
        workspace_idx: usize,
    ) -> pengwm_core::layout::HidePlacement {
        let ws = &self.workspaces[workspace_idx];
        match self.windows_hidden_strategy() {
            crate::config::HiddenStrategy::BottomEdge => {
                // The park corner must be universally offscreen. With
                // displays side by side, the workspace's OWN monitor corner
                // is not: a monitor with a neighbor to its right has the
                // neighbor's screenspace continue exactly where its frame
                // ends, so the parked window's body spills onto the neighbor
                // (observed: Sidecar-parked windows sprawled across the
                // built-in display). Park at the bottom-right corner of the
                // globally rightmost live display — the only edge nothing
                // continues past.
                let park = self
                    .os
                    .active_displays()
                    .into_iter()
                    .max_by_key(|d| d.origin.0 as i64 + d.size.0 as i64)
                    .map(|d| pengwm_core::layout::hidden_rect(d.origin, d.size))
                    .unwrap_or_else(|| {
                        pengwm_core::layout::hidden_rect(ws.monitor_origin(), ws.monitor_size())
                    });
                pengwm_core::layout::HidePlacement::BottomEdge(park)
            }
            crate::config::HiddenStrategy::FarOffscreen => {
                pengwm_core::layout::HidePlacement::FarOffscreen
            }
        }
    }

    fn windows_hidden_strategy(&self) -> crate::config::HiddenStrategy {
        self.cached_hidden_strategy.unwrap_or_default()
    }

    /// True when native-fullscreen windows should park (leave the tree).
    /// Fullscreen-parked entries can outlive a config switch to `tile`; the
    /// exit probe keeps servicing them regardless (they only drain through
    /// a genuine unfullscreen).
    pub(super) fn fullscreen_parking_enabled(&self) -> bool {
        matches!(
            self.cached_fullscreen_strategy.unwrap_or_default(),
            crate::config::FullscreenStrategy::Park
        )
    }

    /// Re-tile every window currently tracked as hidden back into its
    /// remembered (or routed) workspace, then restore stacking and publish.
    /// Membership and placement execute through the transition module.
    fn reveal_all(&mut self) {
        if self.return_all_members() {
            self.reveal_stack(None);
            self.publish_bar_state();
        }
        #[cfg(test)]
        self.assert_identity_invariant();
    }

    #[cfg(test)]
    fn set_hidden_strategy_for_test(&mut self, s: crate::config::HiddenStrategy) {
        self.cached_hidden_strategy = Some(s);
    }

    #[cfg(test)]
    pub(super) fn set_fullscreen_strategy_for_test(
        &mut self,
        s: crate::config::FullscreenStrategy,
    ) {
        self.cached_fullscreen_strategy = Some(s);
    }

    #[cfg(test)]
    fn set_restricted_apps_for_test(&mut self, apps: Vec<String>) {
        self.restricted_apps = apps;
    }

    #[cfg(test)]
    pub(super) fn set_float_apps_for_test(&mut self, apps: Vec<String>) {
        self.float_apps = apps;
    }

    #[cfg(test)]
    pub(super) fn set_float_level_overlays_for_test(&mut self, on: bool) {
        self.float_level_overlays = on;
    }

    #[cfg(test)]
    #[allow(dead_code)]
    fn set_focus_first_for_test(&mut self, v: bool) {
        self.focus_first_on_switch = v;
    }

    /// Apply the tiled layout for one workspace: compute targets, delegate
    /// read/write/policy execution to [`LayoutWriter`], and handle fullscreen
    /// probes and expired-gone untracks.
    pub(super) fn apply_layout(&mut self, workspace_idx: usize) {
        self.apply_layout_at(workspace_idx, Instant::now());
    }

    pub(super) fn apply_layout_at(&mut self, workspace_idx: usize, now: Instant) {
        self.fill_workspace_slots(workspace_idx);
        let rects = self.workspaces[workspace_idx].layout(self.gap_inner, self.gap_outer);
        let top_edge_tiles = self.workspaces[workspace_idx].top_edge_tiles(&rects);
        // Drag hit-testing must never target a popup: popups are not tree
        // members, and swapping a tile with an overlay is meaningless. The
        // write plan below still sees the full map (popups ride it).
        let popup_ids = self.workspaces[workspace_idx].overlay_ids();
        self.last_layout_rects = rects
            .iter()
            .filter(|(wid, _)| !popup_ids.contains(wid))
            .map(|(&wid, &rect)| (wid, rect))
            .collect();

        log::debug!(
            "apply_layout ws={} gaps_in={} out={}:",
            workspace_idx,
            self.gap_inner,
            self.gap_outer
        );
        for (&window_id, rect) in &rects {
            log::debug!(
                "  win={} -> ({:.0},{:.0}) {}x{}",
                window_id,
                rect.x,
                rect.y,
                rect.width,
                rect.height
            );
        }

        let monitor = self.workspaces[workspace_idx].monitor_id;
        if !self.display_may_act(monitor) {
            log::debug!(
                "apply_layout ws={} mon={} deferred — display on a non-first native desktop",
                workspace_idx,
                monitor
            );
            return;
        }

        let effects = self.layout_writer.apply(
            &rects,
            &top_edge_tiles,
            &*self.os,
            self.wake.gone_grace(),
            now,
        );
        for window_id in effects.probe_fullscreen {
            self.try_park_fullscreen(window_id);
        }
        for window_id in effects.untrack {
            self.on_window_unlisted(window_id);
        }
    }

    /// Push the current UI state snapshot to the menubar.
    /// Primary-only bar over the global pool (#4/Q14): every workspace is
    /// listed, each output's visible workspace carries the active marker
    /// (`is_visible`, so two outputs → two markers); `active_workspace`
    /// is the focused one.
    fn publish_bar_state(&mut self) {
        if self.ui.is_headless() {
            return;
        }
        let active_idx = self.active_workspace_idx();
        let split_direction = self.workspaces[active_idx].focused_split_direction();

        // One label resolution per pid, not per window × publish: the
        // cache holds every pid represented in the bar (positive answers,
        // plus negative verdicts for LABEL_NEG_TTL — an unnamed pid falls
        // back to "unknown" and retries after the TTL, not next publish).
        let mut pids: Vec<i32> = self
            .workspaces
            .iter()
            .flat_map(|ws| ws.all_owned())
            .filter_map(|wid| self.store.pid_for(wid))
            .collect();
        pids.sort_unstable();
        pids.dedup();
        for pid in pids {
            match self.app_labels.get(&pid) {
                // Resolved, or negatively cached and still fresh: no lookups.
                Some(AppLabel::Pos(_)) => {}
                Some(AppLabel::Neg(when)) if when.elapsed() < LABEL_NEG_TTL => {}
                _ => {
                    if let Some(label) =
                        self.os.app_name(pid).or_else(|| self.os.app_bundle_id(pid))
                    {
                        self.app_labels.insert(pid, AppLabel::Pos(label));
                    } else {
                        self.app_labels.insert(pid, AppLabel::Neg(Instant::now()));
                    }
                }
            }
        }

        let workspaces: Vec<BarWorkspace> = self
            .workspaces
            .iter()
            .enumerate()
            .map(|(i, ws)| {
                let is_active = self.displays.is_visible(i, &self.workspaces);
                let windows = ws
                    .all_owned()
                    .into_iter()
                    .filter_map(|wid| self.store.pid_for(wid))
                    .map(|pid| match self.app_labels.get(&pid) {
                        Some(AppLabel::Pos(label)) => label.clone(),
                        // Unresolved (or awaiting retry): the bar shows the
                        // placeholder either way.
                        Some(AppLabel::Neg(_)) | None => "unknown".into(),
                    })
                    .collect();
                BarWorkspace {
                    name: ws.name.clone(),
                    monitor_id: ws.monitor_id,
                    window_count: ws.all_owned().len(),
                    active: is_active,
                    windows,
                }
            })
            .collect();

        self.ui.send(BarMessage::State(BarState {
            workspaces,
            active_workspace: active_idx,
            split_direction,
        }));
    }
}

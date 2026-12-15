use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::adapter::{
    AppIdentity, ClickTarget, DisplayInfo, ObserverRegistry, OsAdapter, SpaceDesktopStates,
    WindowClass, WindowListing,
};
use pengwm_core::layout::{HidePlacement, Rect, WriteOutcome};
use pengwm_core::tree::WindowId;

/// Fault injection vocabulary for tests. Mirrors the four failure modes of
/// `WriteOutcome` without the rect payloads: the fake stamps
/// `target` (the requested rect) and `actual` (the stored OS rect) live at
/// serve time, so tests name the mode, not the geometry.
#[derive(Debug, Clone)]
pub enum Fault {
    Gone,
    Transient(String),
    Drift,
    Pinned,
}

pub struct TestAdapter {
    pub running_apps: RefCell<Vec<i32>>,
    /// The frontmost pid (interior-mutable for the focus-settle tests,
    /// which toggle it mid-life through the shared `TestHandle`).
    pub frontmost: Cell<Option<i32>>,
    pub windows: RefCell<HashMap<i32, Vec<WindowId>>>,
    pub window_pids: RefCell<HashMap<WindowId, i32>>,
    pub window_rects: RefCell<HashMap<WindowId, Rect>>,
    pub displays: Vec<DisplayInfo>,
    /// `set_displays` override — topology tests swap the live snapshot
    /// mid-life without touching the construction-time field.
    pub display_override: RefCell<Option<Vec<DisplayInfo>>>,
    pub focused_windows: RefCell<HashMap<i32, WindowId>>,
    pub last_focused: Cell<Option<WindowId>>,
    pub observers: RefCell<HashSet<i32>>,
    /// Observer replacements performed through the fake adapter.
    pub observer_attach_calls: RefCell<Vec<i32>>,
    pub bundle_ids: RefCell<HashMap<i32, String>>,
    pub app_names: RefCell<HashMap<i32, String>>,
    pub hidden_windows: RefCell<HashSet<WindowId>>,
    pub hidden_apps: RefCell<HashSet<i32>>,
    /// The element-cache stand-in: window id → pid for every element the
    /// "observer callback or poll" cached. Mirrors `WindowObservation`'s
    /// cache so prune/forget funnels are observable: eviction removes from
    /// here (and records it) while listings stay untouched, exactly as
    /// prod releases the ref but the app keeps its window.
    pub cached_elements: RefCell<HashMap<WindowId, i32>>,
    /// Injected native-fullscreen set (missed-transition simulation for the
    /// fullscreen parking probe).
    pub fullscreen_windows: RefCell<HashSet<WindowId>>,
    /// Injected write faults per window. Served as the matching
    /// `WriteOutcome` without updating the OS rect — the fake and the seam
    /// share one failure language.
    pub faults: RefCell<HashMap<WindowId, Fault>>,
    /// Number of `set_window_rect` calls served. Lets tests observe whether
    /// `apply_layout` skipped redundant writes.
    pub set_rect_calls: Cell<usize>,
    /// Simulates the post-wake AX blackout: polls come back empty and
    /// rects are unreadable, exactly as a live app behaves in the seconds
    /// after `NSWorkspaceDidWake`, while the windows are still very much
    /// alive.
    pub ax_blackout: Cell<bool>,
    /// Injected per-window `WindowClass`. Uninjected windows classify as
    /// `None`, which routing reads as a standard tiled window — matching
    /// how the old binary gate treated every evented window.
    pub window_classes: RefCell<HashMap<WindowId, WindowClass>>,
    /// Injected per-window `AXTitle` — placement memory's window-identity
    /// evidence. Uninjected windows read as untitled.
    pub window_titles: RefCell<HashMap<WindowId, String>>,
    pub window_identities: RefCell<HashMap<WindowId, crate::adapter::LiveWindowIdentity>>,
    /// `raise_window` calls in order, so tests can assert the switch-back
    /// "popup comes back on top" invariant.
    pub raised: RefCell<Vec<WindowId>>,
    /// `forget_window` calls in order, so tests can assert every untrack
    /// path evicts the OS-side resources of the window it untracked.
    pub forgotten: RefCell<Vec<WindowId>>,
    /// `forget_pid` calls (pid, element count) in order, so tests can
    /// assert app termination releases cached-but-untracked elements too.
    pub forgotten_pids: RefCell<Vec<(i32, usize)>>,
    /// Window ids evicted by `prune_untracked_elements`, in order.
    pub pruned: RefCell<Vec<WindowId>>,
    /// Observer attach timestamps per pid (refresh-aging simulation).
    pub observer_age: RefCell<HashMap<i32, Instant>>,
    /// Number of `refresh_aged_observers` triggers (pid replacements).
    pub refreshes: Cell<usize>,
    /// Fresh-classification overrides (per window id) — the
    /// `window_class_fresh` seam's test side: a verdict here beats the
    /// `window_classes` cache, modeling "the app reported differently
    /// the moment routing asked".
    pub fresh_window_classes: RefCell<HashMap<WindowId, WindowClass>>,
    /// Number of `app_identities` calls served (verifies batched identity asks).
    pub app_identities_calls: Cell<usize>,
    /// Number of `refresh_displays` calls served (verifies single-fetch topology sync).
    pub refresh_displays_calls: Cell<usize>,
    /// Pids tested via `is_pid_alive` in order.
    pub pid_liveness_checks: RefCell<Vec<i32>>,
    /// Native-Space gate snapshot: `display id → on first user desktop`.
    /// `Some(empty)` (the default) = detector answered, all displays
    /// allowed; `None` = detector unavailable (fail-open path).
    pub first_desktop: RefCell<Option<HashMap<u32, bool>>>,
    /// Recorded `displays_on_first_desktop()` calls (SpaceGate poll count).
    pub displays_on_first_desktop_calls: Cell<usize>,
    /// Recorded `running_app_pids()` calls.
    pub running_app_pids_calls: Cell<usize>,
    /// Recorded `ensure_observer(pid)` calls in order.
    pub ensure_observer_calls: RefCell<Vec<i32>>,
    /// Pids with identity-only or app-element-only adapter cache entries
    /// (without an attached observer), surfaced through `cached_pids()`
    /// but excluded from `observed_pids()`.
    pub cached_identity_pids: RefCell<HashSet<i32>>,
    /// Recorded `poll_windows_for_pids` pids in order (verifies 2 s sweep
    /// never polls identity-only cached pids).
    pub polled_pids: RefCell<Vec<i32>>,
    /// Recorded `probe_ax_ready` pids in order (kept separate from
    /// authoritative `polled_pids` and never mutating `cached_elements`).
    pub probed_pids: RefCell<Vec<i32>>,
    /// Target returned by `classify_click` in tests.
    pub click_target: Cell<ClickTarget>,
    /// When true, `focus_window` records `last_focused` without updating
    /// `frontmost` or `focused_windows` yet (simulates async macOS activation).
    pub defer_focus_window: Cell<bool>,
}

impl Default for TestAdapter {
    fn default() -> Self {
        Self {
            running_apps: RefCell::new(Vec::new()),
            frontmost: Cell::new(None),
            windows: RefCell::new(HashMap::new()),
            window_pids: RefCell::new(HashMap::new()),
            window_rects: RefCell::new(HashMap::new()),
            displays: Vec::new(),
            display_override: RefCell::new(None),
            focused_windows: RefCell::new(HashMap::new()),
            last_focused: Cell::new(None),
            observers: RefCell::new(HashSet::new()),
            observer_attach_calls: RefCell::new(Vec::new()),
            bundle_ids: RefCell::new(HashMap::new()),
            app_names: RefCell::new(HashMap::new()),
            hidden_windows: RefCell::new(HashSet::new()),
            hidden_apps: RefCell::new(HashSet::new()),
            cached_elements: RefCell::new(HashMap::new()),
            fullscreen_windows: RefCell::new(HashSet::new()),
            faults: RefCell::new(HashMap::new()),
            set_rect_calls: Cell::new(0),
            ax_blackout: Cell::new(false),
            window_classes: RefCell::new(HashMap::new()),
            window_titles: RefCell::new(HashMap::new()),
            window_identities: RefCell::new(HashMap::new()),
            raised: RefCell::new(Vec::new()),
            forgotten: RefCell::new(Vec::new()),
            forgotten_pids: RefCell::new(Vec::new()),
            pruned: RefCell::new(Vec::new()),
            observer_age: RefCell::new(HashMap::new()),
            refreshes: Cell::new(0),
            fresh_window_classes: RefCell::new(HashMap::new()),
            app_identities_calls: Cell::new(0),
            refresh_displays_calls: Cell::new(0),
            pid_liveness_checks: RefCell::new(Vec::new()),
            first_desktop: RefCell::new(Some(HashMap::new())),
            displays_on_first_desktop_calls: Cell::new(0),
            running_app_pids_calls: Cell::new(0),
            ensure_observer_calls: RefCell::new(Vec::new()),
            cached_identity_pids: RefCell::new(HashSet::new()),
            polled_pids: RefCell::new(Vec::new()),
            probed_pids: RefCell::new(Vec::new()),
            click_target: Cell::new(ClickTarget::SystemUi),
            defer_focus_window: Cell::new(false),
        }
    }
}

impl TestAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Observer attach/detach with shared-friendly `&self` (interior
    /// mutability). Both the `ObserverRegistry` impl and the shared
    /// adapter delegate here.
    pub fn attach(&self, pid: i32) {
        self.observer_attach_calls.borrow_mut().push(pid);
        self.observers.borrow_mut().insert(pid);
        // Replace-on-attach resets the age, as prod re-attach does.
        self.observer_age
            .borrow_mut()
            .insert(pid, std::time::Instant::now());
    }

    pub fn ensure_observer_impl(&self, pid: i32) {
        self.ensure_observer_calls.borrow_mut().push(pid);
        if !self.observers.borrow().contains(&pid) {
            self.attach(pid);
        }
    }

    pub fn detach(&self, pid: i32) {
        self.observers.borrow_mut().remove(&pid);
        self.observer_age.borrow_mut().remove(&pid);
    }

    /// Age every attached observer by `secs` (refresh-aging simulation:
    /// time passes without an attach).
    pub fn age_observers_for_test(&self, secs: u64) {
        let shift = Duration::from_secs(secs);
        let mut ages = self.observer_age.borrow_mut();
        for timestamp in ages.values_mut() {
            *timestamp = timestamp
                .checked_sub(shift)
                .unwrap_or(Instant::now() - shift);
        }
    }

    /// Replace observers attached longer than `older_than`: detach +
    /// attach each, recording the replacement count. The mechanics prod's
    /// `WindowObservation::refresh_aged` performs under its AX FFI.
    pub fn refresh_aged_impl(&self, older_than: Duration) {
        let now = Instant::now();
        let aged: Vec<i32> = self
            .observer_age
            .borrow()
            .iter()
            .filter(|(_, at)| now.duration_since(**at) >= older_than)
            .map(|(&pid, _)| pid)
            .collect();
        if aged.is_empty() {
            return;
        }
        self.refreshes.set(self.refreshes.get() + aged.len());
        for pid in aged {
            self.detach(pid);
            self.attach(pid);
        }
    }

    pub fn cached_pids_impl(&self) -> Vec<i32> {
        let mut pids: Vec<i32> = self.observers.borrow().iter().copied().collect();
        pids.extend(self.cached_identity_pids.borrow().iter().copied());
        pids.sort_unstable();
        pids.dedup();
        pids
    }

    pub fn inject_cached_pid(&self, pid: i32) {
        self.cached_identity_pids.borrow_mut().insert(pid);
    }

    /// Number of aged-observer replacements served.
    pub fn refreshes(&self) -> usize {
        self.refreshes.get()
    }

    /// Pids pruned-for (forget_pid calls), with their eviction counts.
    pub fn forgotten_pids(&self) -> Vec<(i32, usize)> {
        self.forgotten_pids.borrow().clone()
    }

    /// Window ids evicted by the untracked cache prune, in order.
    pub fn pruned(&self) -> Vec<WindowId> {
        self.pruned.borrow().clone()
    }

    /// Simulate an app quitting without its `NSWorkspaceDidTerminate`
    /// notification reaching the daemon: the pid vanishes from the
    /// running list and its windows vanish from every listing and cache —
    /// but `WindowStore` keeps tracking them until the dead-pid sweep
    /// runs. This is exactly the state that stranded observers, leaked
    /// elements, and tree entries before the sweep existed.
    pub fn simulate_missed_termination(&self, pid: i32) {
        self.running_apps.borrow_mut().retain(|&p| p != pid);
        if let Some(windows) = self.windows.borrow_mut().get_mut(&pid) {
            windows.clear();
        }
        // Collect the pid's window ids first: the pid maps drop them below,
        // and the rects are keyed by window id.
        let pids_windows: Vec<WindowId> = self
            .window_pids
            .borrow()
            .iter()
            .filter(|(_, &p)| p == pid)
            .map(|(&wid, _)| wid)
            .collect();
        self.cached_elements
            .borrow_mut()
            .retain(|_, &mut p| p != pid);
        self.window_pids.borrow_mut().retain(|_, &mut p| p != pid);
        let mut rects = self.window_rects.borrow_mut();
        for wid in pids_windows {
            rects.remove(&wid);
        }
    }

    /// Inject a write fault: the next `set_window_rect` calls for
    /// `window_id` serve it without touching the OS rect.
    pub fn set_fault(&self, window_id: WindowId, fault: Fault) {
        self.faults.borrow_mut().insert(window_id, fault);
    }

    /// Clear the fault: the window writes cleanly again (same id) after a
    /// transient blackout. Lets tests exercise grace-then-heal without
    /// retiling as new.
    pub fn clear_fault(&self, window_id: WindowId) {
        self.faults.borrow_mut().remove(&window_id);
    }

    /// Externally displace a window's OS rect (user drag / app move
    /// simulation). Lets tests exercise the misplaced reconcile.
    pub fn displace(&self, window_id: WindowId, dx: f64, dy: f64) {
        let mut rects = self.window_rects.borrow_mut();
        if let Some(r) = rects.get_mut(&window_id) {
            r.x += dx;
            r.y += dy;
        }
    }

    /// Seed a window's OS rect directly (e.g. a popup the app drew at its
    /// own position before the WM saw it).
    pub fn inject_rect(&self, window_id: WindowId, rect: Rect) {
        self.window_rects.borrow_mut().insert(window_id, rect);
    }

    /// Mark a window minimized/hidden in the fake (missed-notification
    /// simulation for the hidden reconcile).
    pub fn inject_hidden_window(&self, window_id: WindowId) {
        self.hidden_windows.borrow_mut().insert(window_id);
    }

    /// Un-mark a hidden window (deminiaturize simulation).
    pub fn clear_hidden_window(&self, window_id: WindowId) {
        self.hidden_windows.borrow_mut().remove(&window_id);
    }

    /// Mark a window native-fullscreen in the fake (the probe's only
    /// transition channel — no dedicated AX notification exists in prod
    /// either, so the fake has no event to inject).
    pub fn inject_fullscreen_window(&self, window_id: WindowId) {
        self.fullscreen_windows.borrow_mut().insert(window_id);
    }

    /// Clear the fullscreen mark: simulates exiting fullscreen.
    pub fn clear_fullscreen_window(&self, window_id: WindowId) {
        self.fullscreen_windows.borrow_mut().remove(&window_id);
    }

    /// Black out AX: polls return no windows and rects are unreadable,
    /// while the windows stay alive in the fake. Mirrors the seconds after
    /// a wake notification.
    pub fn set_ax_blackout(&self, blacked_out: bool) {
        self.ax_blackout.set(blacked_out);
    }

    /// Number of `set_window_rect` calls served. Lets layout tests observe
    /// whether redundant writes were skipped.
    pub fn writes(&self) -> usize {
        self.set_rect_calls.get()
    }

    /// Current OS rect as the fake sees it.
    pub fn rect(&self, window_id: WindowId) -> Option<Rect> {
        self.window_rect(window_id)
    }

    pub fn inject_window(&self, pid: i32, window_id: WindowId) {
        self.windows
            .borrow_mut()
            .entry(pid)
            .or_default()
            .push(window_id);
        self.window_pids.borrow_mut().insert(window_id, pid);
        // The observer callback / poll would have cached this element.
        self.cached_elements.borrow_mut().insert(window_id, pid);
    }

    /// Put one display on a non-first native desktop (`on_first = false`)
    /// or back on its first. Seeds an empty answered snapshot on first use.
    pub fn set_first_desktop(&self, display_id: u32, on_first: bool) {
        let mut snapshot = self.first_desktop.borrow_mut();
        snapshot
            .get_or_insert_with(HashMap::new)
            .insert(display_id, on_first);
    }

    /// Simulate the SkyLight detector being unavailable (fail-open path).
    pub fn set_space_detector_unavailable(&self) {
        *self.first_desktop.borrow_mut() = None;
    }

    /// Remove a window from the fake's listing without any destroyed
    /// notification — simulates a close whose notification never arrives
    /// (the missed-notification path the sweep untrack exists for).
    pub fn unlist_window(&self, pid: i32, window_id: WindowId) {
        if let Some(windows) = self.windows.borrow_mut().get_mut(&pid) {
            windows.retain(|&w| w != window_id);
        }
        self.window_pids.borrow_mut().remove(&window_id);
        self.window_rects.borrow_mut().remove(&window_id);
    }

    pub fn inject_app_name(&self, pid: i32, name: String) {
        self.app_names.borrow_mut().insert(pid, name);
    }

    pub fn inject_bundle_id(&self, pid: i32, bundle: String) {
        self.bundle_ids.borrow_mut().insert(pid, bundle);
    }

    /// Inject a window's `WindowClass` (the fake's classification cell).
    pub fn inject_window_kind(&self, window_id: WindowId, class: WindowClass) {
        self.window_classes.borrow_mut().insert(window_id, class);
    }

    /// Inject a window's `AXTitle` (the fake's title cell).
    pub fn inject_title(&self, window_id: WindowId, title: String) {
        self.window_titles.borrow_mut().insert(window_id, title);
    }

    /// `raise_window` calls in order, so tests can assert on-top behavior.
    pub fn raised(&self) -> Vec<WindowId> {
        self.raised.borrow().clone()
    }

    /// `forget_window` calls in order, for the eviction-on-untrack tests.
    pub fn forgotten(&self) -> Vec<WindowId> {
        self.forgotten.borrow().clone()
    }

    /// The per-window hidden verdict the batched trait method maps over.
    fn window_is_hidden(&self, window_id: WindowId) -> bool {
        // Blackout parity with prod: an unreadable attribute reads
        // "not hidden" (the adapter's no-element answer), never an
        // inferred true — which is exactly the artifact that made the
        // hidden reconcile mass-reveal parks during a wake.
        if self.ax_blackout.get() {
            return false;
        }
        self.hidden_windows.borrow().contains(&window_id)
            || self
                .window_pids
                .borrow()
                .get(&window_id)
                .is_some_and(|pid| self.hidden_apps.borrow().contains(pid))
    }
}

/// Shared handle to a `TestAdapter` boxed into a `StateManager`. Tests hold
/// the handle and speak the test vocabulary (`set_fault`, `displace`,
/// `writes`, `rect`, `inject_*`); the boxed `SharedTestAdapter` speaks the
/// prod `OsAdapter` interface. One `Rc` underneath, so faults land in the
/// same cells the layout path reads.
#[derive(Clone)]
pub struct TestHandle(Rc<TestAdapter>);

impl TestHandle {
    pub fn new(adapter: TestAdapter) -> Self {
        Self(Rc::new(adapter))
    }

    /// The prod-facing adapter sharing this handle's state. Box it into
    /// `StateManager::new`.
    pub fn shared(&self) -> SharedTestAdapter {
        SharedTestAdapter(self.0.clone())
    }

    pub fn set_fault(&self, window_id: WindowId, fault: Fault) {
        self.0.set_fault(window_id, fault)
    }

    pub fn clear_fault(&self, window_id: WindowId) {
        self.0.clear_fault(window_id)
    }

    pub fn displace(&self, window_id: WindowId, dx: f64, dy: f64) {
        self.0.displace(window_id, dx, dy)
    }

    pub fn inject_rect(&self, window_id: WindowId, rect: Rect) {
        self.0.inject_rect(window_id, rect)
    }

    pub fn inject_hidden_window(&self, window_id: WindowId) {
        self.0.inject_hidden_window(window_id)
    }

    pub fn clear_hidden_window(&self, window_id: WindowId) {
        self.0.clear_hidden_window(window_id)
    }

    pub fn inject_fullscreen_window(&self, window_id: WindowId) {
        self.0.inject_fullscreen_window(window_id)
    }

    pub fn clear_fullscreen_window(&self, window_id: WindowId) {
        self.0.clear_fullscreen_window(window_id)
    }

    /// Replace the shared adapter's live display snapshot. Topology tests
    /// drive this to simulate "the display list changed without any
    /// `MonitorRemoved`/`MonitorAdded`/`MonitorResized` event reaching us" —
    /// exactly what a dropped hotplug event or a before-pass race produces.
    pub fn set_displays(&self, displays: Vec<DisplayInfo>) {
        *self.0.display_override.borrow_mut() = Some(displays);
    }

    /// Put one display on a non-first native desktop (the Space gate).
    pub fn set_first_desktop(&self, display_id: u32, on_first: bool) {
        self.0.set_first_desktop(display_id, on_first)
    }

    /// Simulate the SkyLight detector being unavailable (fail-open path).
    pub fn set_space_detector_unavailable(&self) {
        self.0.set_space_detector_unavailable()
    }

    pub fn last_focused(&self) -> Option<WindowId> {
        self.0.last_focused.get()
    }

    pub fn writes(&self) -> usize {
        self.0.writes()
    }

    pub fn set_ax_blackout(&self, blacked_out: bool) {
        self.0.set_ax_blackout(blacked_out)
    }

    pub fn rect(&self, window_id: WindowId) -> Option<Rect> {
        self.0.rect(window_id)
    }

    pub fn inject_window(&self, pid: i32, window_id: WindowId) {
        self.0.inject_window(pid, window_id)
    }

    pub fn inject_running_app(&self, pid: i32) {
        let mut apps = self.0.running_apps.borrow_mut();
        if !apps.contains(&pid) {
            apps.push(pid);
        }
    }

    pub fn unlist_window(&self, pid: i32, window_id: WindowId) {
        self.0.unlist_window(pid, window_id)
    }

    pub fn inject_app_name(&self, pid: i32, name: String) {
        self.0.inject_app_name(pid, name)
    }

    pub fn inject_bundle_id(&self, pid: i32, bundle: String) {
        self.0.inject_bundle_id(pid, bundle)
    }

    pub fn inject_window_kind(&self, window_id: WindowId, class: WindowClass) {
        self.0.inject_window_kind(window_id, class)
    }

    pub fn inject_identity(&self, identity: crate::adapter::LiveWindowIdentity) {
        self.0
            .window_identities
            .borrow_mut()
            .insert(identity.window_id, identity);
    }

    pub fn inject_title(&self, window_id: WindowId, title: String) {
        self.0.inject_title(window_id, title)
    }

    pub fn raised(&self) -> Vec<WindowId> {
        self.0.raised()
    }

    /// Seed the element-cache class (the first-read "frozen lie" stand-in).
    pub fn inject_cached_class(&self, window_id: WindowId, class: WindowClass) {
        self.0.window_classes.borrow_mut().insert(window_id, class);
    }

    /// Seed the routing-time fresh read (`window_class_fresh`).
    pub fn inject_fresh_class(&self, window_id: WindowId, class: Option<WindowClass>) {
        if let Some(class) = class {
            self.0
                .fresh_window_classes
                .borrow_mut()
                .insert(window_id, class);
        }
    }

    pub fn forgotten(&self) -> Vec<WindowId> {
        self.0.forgotten()
    }

    /// Pids pruned-for (forget_pid calls), with eviction counts.
    pub fn forgotten_pids(&self) -> Vec<(i32, usize)> {
        self.0.forgotten_pids()
    }

    /// Window ids evicted by the untracked cache prune, in order.
    pub fn pruned(&self) -> Vec<WindowId> {
        self.0.pruned()
    }

    /// Number of aged-observer replacements served.
    pub fn refreshes(&self) -> usize {
        self.0.refreshes()
    }

    /// Age every attached observer by `secs` (refresh-aging simulation).
    pub fn age_observers_for_test(&self, secs: u64) {
        self.0.age_observers_for_test(secs)
    }

    /// Simulate an app quitting without its termination notification.
    pub fn simulate_missed_termination(&self, pid: i32) {
        self.0.simulate_missed_termination(pid)
    }

    /// Attached observer pids (the refresh/dead-pid sweep subjects).
    pub fn observers(&self) -> Vec<i32> {
        self.0.observers.borrow().iter().copied().collect()
    }

    pub fn observer_attach_calls(&self) -> Vec<i32> {
        self.0.observer_attach_calls.borrow().clone()
    }

    pub fn clear_observer_attach_calls(&self) {
        self.0.observer_attach_calls.borrow_mut().clear();
    }

    /// Reset the eviction logs so a later episode starts empty.
    pub fn clear_forgotten_for_test(&self) {
        self.0.forgotten.borrow_mut().clear();
        self.0.forgotten_pids.borrow_mut().clear();
        self.0.pruned.borrow_mut().clear();
    }
}

/// Prod-facing view of a shared `TestAdapter`: implements only the prod
/// `OsAdapter` interface by delegating to the shared cells.
pub struct SharedTestAdapter(Rc<TestAdapter>);

impl ObserverRegistry for SharedTestAdapter {
    fn attach_observer(&mut self, pid: i32) {
        self.0.attach(pid);
    }

    fn ensure_observer(&mut self, pid: i32) {
        self.0.ensure_observer_impl(pid);
    }

    fn detach_observer(&mut self, pid: i32) {
        self.0.detach(pid);
    }

    fn observed_pids(&self) -> Vec<i32> {
        self.0.observers.borrow().iter().copied().collect()
    }

    fn refresh_aged_observers(&mut self, older_than: Duration) {
        self.0.refresh_aged_impl(older_than)
    }
}

impl OsAdapter for SharedTestAdapter {
    fn running_app_pids(&self) -> Vec<i32> {
        self.0.running_app_pids()
    }

    fn frontmost_pid(&self) -> Option<i32> {
        self.0.frontmost_pid()
    }

    fn poll_windows_for_pids(&self, pids: &[i32]) -> Vec<(i32, WindowListing)> {
        self.0.poll_windows_for_pids(pids)
    }

    fn probe_ax_ready(&self, pids: &[i32]) -> bool {
        self.0.probe_ax_ready(pids)
    }

    fn focused_window_for_pid(&self, pid: i32) -> Option<WindowId> {
        self.0.focused_window_for_pid(pid)
    }

    fn active_displays(&self) -> Vec<DisplayInfo> {
        self.0.active_displays()
    }

    fn refresh_displays(&self) -> Vec<DisplayInfo> {
        self.0.refresh_displays()
    }

    fn primary_display_id(&self) -> u32 {
        self.0.primary_display_id()
    }

    fn displays_on_first_desktop(&self) -> Option<SpaceDesktopStates> {
        self.0.displays_on_first_desktop()
    }

    fn set_window_rect(
        &self,
        window_id: WindowId,
        rect: Rect,
        _top_edge_tile: bool,
    ) -> WriteOutcome {
        self.0.set_window_rect(window_id, rect, false)
    }

    fn window_rect(&self, window_id: WindowId) -> Option<Rect> {
        self.0.window_rect(window_id)
    }

    fn window_kind(&self, window_id: WindowId) -> Option<WindowClass> {
        self.0.window_kind(window_id)
    }

    fn window_identity(&self, id: WindowId) -> Option<crate::adapter::LiveWindowIdentity> {
        self.0.window_identity(id)
    }

    fn window_title(&self, window_id: WindowId) -> Option<String> {
        self.0.window_title(window_id)
    }

    fn raise_window(&self, window_id: WindowId) {
        self.0.raise_window(window_id)
    }

    fn focus_window(&self, window_id: WindowId) {
        self.0.focus_window(window_id)
    }

    fn close_window(&self, window_id: WindowId) {
        self.0.close_window(window_id)
    }

    fn hide_windows(&self, placements: &HashMap<WindowId, HidePlacement>) {
        self.0.hide_windows(placements)
    }

    fn windows_are_hidden(&self, window_ids: &[WindowId]) -> HashMap<WindowId, bool> {
        self.0.windows_are_hidden(window_ids)
    }

    fn window_is_fullscreen(&self, window_id: WindowId) -> bool {
        self.0.window_is_fullscreen(window_id)
    }

    fn forget_window(&self, window_id: WindowId) {
        self.0.forget_window(window_id)
    }

    fn forget_pid(&self, pid: i32) -> usize {
        self.0.forget_pid(pid)
    }

    fn prune_untracked_elements(&self, is_tracked: &dyn Fn(WindowId) -> bool) -> usize {
        self.0.prune_untracked_elements(is_tracked)
    }

    fn is_pid_alive(&self, pid: i32) -> bool {
        self.0.is_pid_alive(pid)
    }

    fn cached_pids(&self) -> Vec<i32> {
        self.0.cached_pids_impl()
    }

    fn app_identities(&self, pids: &[i32]) -> HashMap<i32, AppIdentity> {
        self.0.app_identities(pids)
    }

    fn window_class_fresh(&self, window_id: WindowId) -> Option<WindowClass> {
        self.0.window_class_fresh(window_id)
    }

    fn classify_click(&self, x: f64, y: f64) -> ClickTarget {
        self.0.classify_click(x, y)
    }
}

impl ObserverRegistry for TestAdapter {
    fn attach_observer(&mut self, pid: i32) {
        self.attach(pid);
    }

    fn ensure_observer(&mut self, pid: i32) {
        self.ensure_observer_impl(pid);
    }

    fn detach_observer(&mut self, pid: i32) {
        self.detach(pid);
    }

    fn observed_pids(&self) -> Vec<i32> {
        self.observers.borrow().iter().copied().collect()
    }

    fn refresh_aged_observers(&mut self, older_than: Duration) {
        self.refresh_aged_impl(older_than)
    }
}

impl OsAdapter for TestAdapter {
    fn running_app_pids(&self) -> Vec<i32> {
        self.running_app_pids_calls
            .set(self.running_app_pids_calls.get() + 1);
        self.running_apps.borrow().clone()
    }

    fn frontmost_pid(&self) -> Option<i32> {
        self.frontmost.get()
    }

    fn poll_windows_for_pids(&self, pids: &[i32]) -> Vec<(i32, WindowListing)> {
        self.polled_pids.borrow_mut().extend(pids.iter().copied());
        pids.iter()
            .map(|&pid| {
                if self.ax_blackout.get() {
                    // AX answering nothing: the blackout signature, not death
                    // evidence.
                    return (pid, WindowListing::NoAnswer);
                }
                let windows = self.windows.borrow().get(&pid).cloned().unwrap_or_default();
                // Prod's poll re-caches every listed element (fresh AXUIElementRef
                // per window); the fake mirrors that so prune semantics match.
                {
                    let mut cached = self.cached_elements.borrow_mut();
                    for &wid in &windows {
                        cached.insert(wid, pid);
                    }
                }
                // Empty but answered: the closed-only-window signature (Preview /
                // 1Password after their one window closed).
                (pid, WindowListing::Answered(windows))
            })
            .collect()
    }

    fn probe_ax_ready(&self, pids: &[i32]) -> bool {
        self.probed_pids.borrow_mut().extend(pids.iter().copied());
        if self.ax_blackout.get() {
            return false;
        }
        let windows = self.windows.borrow();
        pids.iter()
            .any(|pid| windows.get(pid).is_some_and(|wins| !wins.is_empty()))
    }

    fn focused_window_for_pid(&self, pid: i32) -> Option<WindowId> {
        self.focused_windows.borrow().get(&pid).copied()
    }

    fn active_displays(&self) -> Vec<DisplayInfo> {
        // Topology tests swap the snapshot mid-life (`TestHandle::set_displays`)
        // — a lost hotplug event is simulated by what the *list* says.
        if let Some(over) = self.display_override.borrow().as_ref() {
            return over.clone();
        }
        self.displays.clone()
    }

    fn refresh_displays(&self) -> Vec<DisplayInfo> {
        self.refresh_displays_calls
            .set(self.refresh_displays_calls.get() + 1);
        self.active_displays()
    }

    fn primary_display_id(&self) -> u32 {
        self.active_displays().first().map(|d| d.id).unwrap_or(0)
    }

    fn displays_on_first_desktop(&self) -> Option<SpaceDesktopStates> {
        self.displays_on_first_desktop_calls
            .set(self.displays_on_first_desktop_calls.get() + 1);
        self.first_desktop
            .borrow()
            .as_ref()
            .map(|m| m.iter().map(|(&id, &v)| (id, v)).collect())
    }

    fn set_window_rect(
        &self,
        window_id: WindowId,
        rect: Rect,
        _top_edge_tile: bool,
    ) -> WriteOutcome {
        self.set_rect_calls.set(self.set_rect_calls.get() + 1);
        if let Some(fault) = self.faults.borrow().get(&window_id).cloned() {
            // Faults serve the matching outcome without touching the OS
            // rect. Drift/Pinned stamp target/actual live: the target is
            // what layout just asked for, the actual is what the OS holds.
            return match fault {
                Fault::Gone => WriteOutcome::Gone,
                Fault::Transient(msg) => WriteOutcome::Transient(msg),
                Fault::Drift => WriteOutcome::Drift {
                    target: rect,
                    actual: self.window_rect(window_id).unwrap_or(rect),
                },
                Fault::Pinned => WriteOutcome::Pinned {
                    target: rect,
                    actual: self.window_rect(window_id).unwrap_or(rect),
                },
            };
        }
        self.window_rects.borrow_mut().insert(window_id, rect);
        WriteOutcome::Ok
    }

    fn close_window(&self, window_id: WindowId) {
        self.window_rects.borrow_mut().remove(&window_id);
        if let Some(pid) = self.window_pids.borrow_mut().remove(&window_id) {
            if let Some(windows) = self.windows.borrow_mut().get_mut(&pid) {
                windows.retain(|w| *w != window_id);
            }
        }
    }

    fn window_rect(&self, window_id: WindowId) -> Option<Rect> {
        if self.ax_blackout.get() {
            return None;
        }
        self.window_rects.borrow().get(&window_id).copied()
    }

    fn window_kind(&self, window_id: WindowId) -> Option<WindowClass> {
        self.window_classes.borrow().get(&window_id).copied()
    }

    fn window_identity(&self, id: WindowId) -> Option<crate::adapter::LiveWindowIdentity> {
        self.window_identities.borrow().get(&id).cloned()
    }

    fn window_title(&self, window_id: WindowId) -> Option<String> {
        self.window_titles.borrow().get(&window_id).cloned()
    }

    fn raise_window(&self, window_id: WindowId) {
        self.raised.borrow_mut().push(window_id);
    }

    fn focus_window(&self, window_id: WindowId) {
        self.last_focused.set(Some(window_id));
        if self.defer_focus_window.get() {
            return;
        }
        if let Some(pid) = self
            .window_pids
            .borrow()
            .get(&window_id)
            .copied()
            .or_else(|| self.frontmost.get())
        {
            self.frontmost.set(Some(pid));
            self.focused_windows.borrow_mut().insert(pid, window_id);
        }
    }

    fn hide_windows(&self, placements: &HashMap<WindowId, HidePlacement>) {
        // Position-only like prod: move offscreen, keep size (no reflow).
        for (&wid, placement) in placements {
            let at = placement.rect();
            let mut rects = self.window_rects.borrow_mut();
            match rects.get(&wid).copied() {
                Some(cur) => {
                    rects.insert(
                        wid,
                        Rect {
                            x: at.x,
                            y: at.y,
                            width: cur.width,
                            height: cur.height,
                        },
                    );
                }
                None => {
                    rects.insert(wid, placement.rect());
                }
            }
        }
    }

    fn windows_are_hidden(&self, window_ids: &[WindowId]) -> HashMap<WindowId, bool> {
        window_ids
            .iter()
            .copied()
            .map(|wid| (wid, self.window_is_hidden(wid)))
            .collect()
    }

    fn window_is_fullscreen(&self, window_id: WindowId) -> bool {
        // Blackout parity with prod: `AXFullScreen` is unreadable during
        // the blackout — the probe must answer false, not stale true.
        if self.ax_blackout.get() {
            return false;
        }
        self.fullscreen_windows.borrow().contains(&window_id)
    }

    fn forget_window(&self, window_id: WindowId) {
        self.forgotten.borrow_mut().push(window_id);
        self.cached_elements.borrow_mut().remove(&window_id);
    }

    fn forget_pid(&self, pid: i32) -> usize {
        let mut evicted = 0usize;
        self.cached_elements.borrow_mut().retain(|_, &mut p| {
            if p == pid {
                evicted += 1;
                false
            } else {
                true
            }
        });
        self.cached_identity_pids.borrow_mut().remove(&pid);
        self.forgotten_pids.borrow_mut().push((pid, evicted));
        evicted
    }

    fn prune_untracked_elements(&self, is_tracked: &dyn Fn(WindowId) -> bool) -> usize {
        let mut pruned = self.pruned.borrow_mut();
        let previous_count = pruned.len();
        self.cached_elements.borrow_mut().retain(|&wid, _| {
            if is_tracked(wid) {
                true
            } else {
                pruned.push(wid);
                false
            }
        });
        pruned.len() - previous_count
    }
    fn is_pid_alive(&self, pid: i32) -> bool {
        self.pid_liveness_checks.borrow_mut().push(pid);
        self.running_apps.borrow().contains(&pid)
            || self.window_pids.borrow().values().any(|&p| p == pid)
    }

    fn cached_pids(&self) -> Vec<i32> {
        self.cached_pids_impl()
    }

    fn app_identities(&self, pids: &[i32]) -> HashMap<i32, AppIdentity> {
        self.app_identities_calls
            .set(self.app_identities_calls.get() + 1);
        // No memo: every ask reads the current injections, so tests that
        // inject after an ask still see the fresh answer.
        pids.iter()
            .map(|&pid| {
                let bundle = self
                    .bundle_ids
                    .borrow()
                    .get(&pid)
                    .map(|s| Arc::<str>::from(s.as_str()));
                let name = self
                    .app_names
                    .borrow()
                    .get(&pid)
                    .map(|s| Arc::<str>::from(s.as_str()))
                    .or_else(|| bundle.clone());
                (pid, AppIdentity { bundle, name })
            })
            .collect()
    }

    fn window_class_fresh(&self, window_id: WindowId) -> Option<WindowClass> {
        // Injection in one place: a fresh read is the override — an
        // injected verdict answers fresh; an unset id falls through to
        // the injected per-window class (the same answer the cached
        // path returns), which is exactly the no-override behavior.
        if let Some(c) = self.fresh_window_classes.borrow().get(&window_id) {
            return Some(*c);
        }
        self.window_classes.borrow().get(&window_id).copied()
    }

    fn classify_click(&self, _x: f64, _y: f64) -> ClickTarget {
        self.click_target.get()
    }
}

impl TestHandle {
    pub fn set_defer_focus_window(&self, defer: bool) {
        self.0.defer_focus_window.set(defer);
    }

    pub fn set_click_target(&self, target: ClickTarget) {
        self.0.click_target.set(target);
    }

    pub fn ensure_observer_calls(&self) -> Vec<i32> {
        self.0.ensure_observer_calls.borrow().clone()
    }

    pub fn inject_cached_pid(&self, pid: i32) {
        self.0.inject_cached_pid(pid);
    }

    pub fn cached_pids(&self) -> Vec<i32> {
        self.0.cached_pids_impl()
    }

    pub fn polled_pids(&self) -> Vec<i32> {
        self.0.polled_pids.borrow().clone()
    }

    pub fn clear_polled_pids(&self) {
        self.0.polled_pids.borrow_mut().clear();
    }

    pub fn probed_pids(&self) -> Vec<i32> {
        self.0.probed_pids.borrow().clone()
    }

    pub fn clear_probed_pids(&self) {
        self.0.probed_pids.borrow_mut().clear();
    }

    pub fn app_identities_calls(&self) -> usize {
        self.0.app_identities_calls.get()
    }

    pub fn refresh_displays_calls(&self) -> usize {
        self.0.refresh_displays_calls.get()
    }

    pub fn displays_on_first_desktop_calls(&self) -> usize {
        self.0.displays_on_first_desktop_calls.get()
    }

    pub fn running_app_pids_calls(&self) -> usize {
        self.0.running_app_pids_calls.get()
    }

    pub fn pid_liveness_checks(&self) -> Vec<i32> {
        self.0.pid_liveness_checks.borrow().clone()
    }

    pub fn clear_pid_liveness_checks(&self) {
        self.0.pid_liveness_checks.borrow_mut().clear();
    }

    /// Toggle the frontmost app mid-life (the focus-settle tests).
    pub fn set_frontmost(&self, pid: Option<i32>) {
        self.0.frontmost.set(pid);
    }

    /// Inject the focused window of a pid — what `focused_window_for_pid`
    /// answers (the OS-truth seam the settle drain commits from).
    pub fn set_focused_window(&self, pid: i32, window_id: Option<WindowId>) {
        match window_id {
            Some(wid) => {
                self.0.focused_windows.borrow_mut().insert(pid, wid);
            }
            None => {
                self.0.focused_windows.borrow_mut().remove(&pid);
            }
        }
    }

    /// The per-pid focused-window ask on the shared adapter's fake.
    pub fn focused_pid_window(&self, pid: i32) -> Option<WindowId> {
        self.0.focused_windows.borrow().get(&pid).copied()
    }
}

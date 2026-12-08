use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::time::{Duration, Instant};

use crate::adapter::{
    AppIdentity, ClickTarget, DisplayInfo, ObserverRegistry as AdapterObserverRegistry, OsAdapter,
    SpaceDesktopStates, WindowClass, WindowListing,
};
use crate::event_loop::DaemonEvent;
use crate::macos::ax_element;
use crate::macos::ax_observer::WindowObservation;
use crate::macos::cf::CFRef;
use crate::macos::cg_display;
use crate::macos::cg_window_level::{self, window_cg_frame};
use crate::macos::ns_workspace;
use crate::macos::window_writer::{self, WindowWriteBackend};
use accessibility_sys::*;
use pengwm_core::layout::{HidePlacement, Rect, WriteOutcome};
use pengwm_core::tree::WindowId;

/// The window's native-fullscreen flag. Not in `accessibility_sys`'s
/// constant set (only the green button's `AXFullScreenButton`
/// attribute/subrole are), so it lives here like `ax_element.rs` handles
/// its own out-of-set constants.
const AX_FULLSCREEN_ATTRIBUTE: &str = "AXFullScreen";

/// How long a memoized identity stays authoritative without re-asking.
/// App identity (bundle id, display name) never changes while a process
/// lives, so this is purely the pid-reuse backstop on top of the
/// snapshot-driven GC, which is the correctness path.
const IDENTITY_TTL: Duration = Duration::from_secs(60);

pub struct MacOsAdapter {
    observation: WindowObservation,
    /// Per-pid identity memo behind every bundle/name ask — the batched
    /// sweep ask (`app_identities`) and the per-event ask
    /// (`app_identity`) share it, so A pids cost one running-apps scan
    /// instead of two scans per pid (and every later ask reads the memo).
    identities: RefCell<IdentityMemo>,
    /// Per-pid app-level AX element memo behind the `EnhancedUiGuard`:
    /// creating an app element per layout write cost a mach RPC per
    /// window per pass for one flag read. Entries evict with the pid
    /// (`forget_pid` — notification or dead-pid sweep), so an app
    /// relaunch never writes through a dead app's element.
    app_elements: RefCell<HashMap<i32, CFRef<AXUIElementRef>>>,
    /// Per-adapter display geometry and confirmed top-band state (no globals).
    display_geometry: RefCell<cg_display::DisplayGeometryTracker>,
    /// Memoized display geometry (`active_displays()`), invalidated on topology
    /// refresh and top-band geometry changes.
    cached_displays: RefCell<Option<Vec<DisplayInfo>>>,
}

/// The identity memo: one resolved `AppIdentity` per pid, timestamped.
/// Entries expire via the TTL and are garbage-collected against the
/// live-pid snapshot at every miss resolution.
struct IdentityMemo {
    entries: HashMap<i32, (AppIdentity, Instant)>,
}

impl MacOsAdapter {
    pub fn with_callback(callback: Box<dyn Fn(DaemonEvent) + Send>) -> Self {
        Self {
            observation: WindowObservation::new(callback),
            identities: RefCell::new(IdentityMemo {
                entries: HashMap::new(),
            }),
            app_elements: RefCell::new(HashMap::new()),
            display_geometry: RefCell::new(cg_display::DisplayGeometryTracker::new()),
            cached_displays: RefCell::new(None),
        }
    }

    /// The memoized app element for `pid`, borrowed raw — ownership stays
    /// in the memo; the entry is evicted only via `forget_pid`, which
    /// cannot run while a write is in flight (single-threaded event
    /// loop, no reentrancy through the synchronous AX calls).
    fn app_element_for(&self, pid: i32) -> Option<AXUIElementRef> {
        let mut memo = self.app_elements.borrow_mut();
        if let Some(app) = memo.get(&pid) {
            return Some(app.ptr());
        }
        let app = unsafe { ax_element::create_app_element(pid)? };
        let ptr = app.ptr();
        memo.insert(pid, app);
        Some(ptr)
    }

    /// The Enhanced-UI guard for one write: one app-element resolution
    /// per pid per process, one flag read per write.
    fn enhanced_ui_guard(&self, pid: i32) -> ax_element::EnhancedUiGuard {
        match self.app_element_for(pid) {
            Some(app) => unsafe { ax_element::EnhancedUiGuard::suspend(app) },
            None => ax_element::EnhancedUiGuard::inactive(),
        }
    }

    /// Resolve missing pids into `memo`. Small miss sets (`<= 4`) query
    /// `NSRunningApplication::runningApplicationWithProcessIdentifier`
    /// directly; larger batches run one `runningApplications` scan and GC
    /// vanished pids from the memo.
    fn resolve_missing_identities(&self, memo: &mut IdentityMemo, missing: &[i32], now: Instant) {
        if missing.is_empty() {
            return;
        }
        if missing.len() <= 4 {
            for (pid, identity) in ns_workspace::app_identities_for_pids(missing) {
                memo.entries.insert(pid, (identity, now));
            }
        } else {
            let live = ns_workspace::running_app_identities();
            for &pid in missing {
                let identity = live.get(&pid).cloned().unwrap_or_default();
                memo.entries.insert(pid, (identity, now));
            }
            memo.entries.retain(|pid, _| live.contains_key(pid));
        }
    }

    fn resolved_identities(&self, pids: &[i32]) -> HashMap<i32, AppIdentity> {
        let now = Instant::now();
        let mut memo = self.identities.borrow_mut();
        let mut missing: Vec<i32> = Vec::new();
        for &pid in pids {
            match memo.entries.get(&pid) {
                Some((_, at)) if now.duration_since(*at) < IDENTITY_TTL => {}
                _ => missing.push(pid),
            }
        }
        self.resolve_missing_identities(&mut memo, &missing, now);
        pids.iter()
            .filter_map(|&pid| {
                memo.entries
                    .get(&pid)
                    .map(|(identity, _)| (pid, identity.clone()))
            })
            .collect()
    }

    fn cache_get_element(&self, window_id: WindowId) -> Option<(CFRef<AXUIElementRef>, i32)> {
        self.observation.cached_element(window_id)
    }

    fn windows_for_pid_memoized(&self, pid: i32) -> Option<Vec<(CFRef<AXUIElementRef>, WindowId)>> {
        let app = self.app_element_for(pid)?;
        unsafe { ax_element::windows_for_app_element(app) }
    }

    /// Search for a fresh AXUIElementRef for `window_id` by re-querying the app.
    /// Returns the owned fresh element (`CFRef`, +1); every non-matching and
    /// duplicate-matching candidate it drops itself — the duplicate-window-id
    /// overwrite that used to leak one ref is fixed by construction.
    fn refresh_element(&self, window_id: WindowId, pid: i32) -> Option<CFRef<AXUIElementRef>> {
        let windows = self.windows_for_pid_memoized(pid);
        // No answer is the same as no match: the caller's stale-ref
        // handling owns what happens next.
        let mut result = None;
        for (elem, wid) in windows.unwrap_or_default() {
            if wid == window_id {
                // Reassignment drops any earlier duplicate match — and the
                // reassignment itself is released by the next one.
                result = Some(elem);
            }
            // Non-matches fall out of scope here: dropped, released.
        }
        result
    }

    /// Resolve `window_id` to a live owned `(element, pid)`: cache hit, else
    /// a full discover scan. One definition for every path that touches an
    /// element (tile, hide, focus) — no caller re-implements cache-then-discover.
    fn resolve_element(&self, window_id: WindowId) -> Option<(CFRef<AXUIElementRef>, i32)> {
        match self.cache_get_element(window_id) {
            Some(v) => Some(v),
            None => self.discover_window(window_id),
        }
    }

    /// Re-resolve after a stale-element failure: re-poll the owning app,
    /// replace the cached element + re-enroll all 4 notifications on hit,
    /// retire the window on miss. Returns the fresh element for one retry.
    fn refresh_after_stale(&self, window_id: WindowId, pid: i32) -> Option<CFRef<AXUIElementRef>> {
        if let Some(new_elem) = self.refresh_element(window_id, pid) {
            // First-classification-wins (ADR-0003): `replace_window_element`
            // keeps the cached class when present and calls the closure only
            // if absent, then clears old dedupe records and enrolls all 4
            // notifications on the fresh element.
            self.observation
                .replace_window_element(window_id, pid, new_elem.clone(), || {
                    WindowClass::apply_level_gate(
                        unsafe { ax_element::classify(new_elem.ptr()) },
                        cg_window_level::window_level(window_id),
                    )
                });
            return Some(new_elem);
        }
        self.evict_element(window_id);
        None
    }

    /// Retire a dead window from cache and registration dedupe without
    /// issuing `AXObserverRemoveNotification` (ADR-0010). One eviction rule
    /// for every path — tile, hide, close, and `forget_window`.
    fn evict_element(&self, window_id: WindowId) {
        self.observation.retire_window(window_id);
    }

    /// Position-only write with stale-element refresh. Hide never resizes:
    /// moving offscreen is sufficient and avoids the Firefox reflow storm
    /// (plus the 3x verify loop in `set_window_rect`). Resolution, refresh,
    /// and eviction all run through the shared funnel — only the attempt op
    /// is position-only.
    fn set_position_refreshed(&self, window_id: WindowId, x: f64, y: f64) -> Result<(), String> {
        let (element, pid) = match self.resolve_element(window_id) {
            Some(v) => v,
            None => {
                return Err(format!(
                    "element not found in cache for window {}",
                    window_id
                ));
            }
        };
        // Hiding animates under enhanced UI just like tiling does; see
        // `set_window_rect`.
        let _enhanced_ui = self.enhanced_ui_guard(pid);
        match unsafe { ax_element::set_window_position_raw(element.ptr(), x, y) } {
            Ok(()) => Ok(()),
            Err(e) if window_writer::is_stale_element_message(&e) => {
                log::warn!("stale element for window {}, re-discovering", window_id);
                match self.refresh_after_stale(window_id, pid) {
                    Some(new_elem) => unsafe {
                        ax_element::set_window_position_raw(new_elem.ptr(), x, y)
                    },
                    None => Err(e),
                }
            }
            Err(e) => Err(e),
        }
    }

    /// Fallback scan: try to discover `window_id` by polling every running app.
    /// Used when the cache has no entry (e.g., window created before daemon start
    /// but poll missed, or cache was evicted on stale element). Returns the owned
    /// element and its pid, and caches it.
    fn discover_window(&self, window_id: WindowId) -> Option<(CFRef<AXUIElementRef>, i32)> {
        for pid in ns_workspace::running_app_pids() {
            let windows = self.windows_for_pid_memoized(pid);
            let mut found: Option<CFRef<AXUIElementRef>> = None;
            for (elem, wid) in windows.unwrap_or_default() {
                if wid == window_id {
                    found = Some(elem);
                }
                // Non-matches drop in scope — released, no manual loop.
            }
            if let Some(elem) = found {
                log::debug!("discover_window hit {} pid {}", window_id, pid);
                // Discovery saw the window but not its class; preserve any
                // cached class (first-classification-wins) or classify through
                // the ADR-0002 level gate, then cache + enroll all 4
                // notifications immediately via `observe_window`.
                let class = self
                    .observation
                    .cached_class_for_pid(window_id, pid)
                    .unwrap_or_else(|| {
                        WindowClass::apply_level_gate(
                            unsafe { ax_element::classify(elem.ptr()) },
                            cg_window_level::window_level(window_id),
                        )
                    });
                self.observation
                    .observe_window(window_id, elem.clone(), pid, class);
                return Some((elem, pid));
            }
        }
        None
    }
}

struct MacOsWriteBackend<'a> {
    adapter: &'a MacOsAdapter,
    window_id: WindowId,
    pid: i32,
    element: CFRef<AXUIElementRef>,
}

impl WindowWriteBackend for MacOsWriteBackend<'_> {
    fn set_position(&mut self, x: f64, y: f64) -> Result<(), String> {
        unsafe { ax_element::set_window_position_raw(self.element.ptr(), x, y) }
            .map_err(|e| e.to_string())
    }

    fn set_size(&mut self, width: f64, height: f64) -> Result<(), String> {
        unsafe { ax_element::set_window_size_raw(self.element.ptr(), width, height) }
            .map_err(|e| e.to_string())
    }

    fn ax_rect(&self) -> Option<Rect> {
        unsafe { ax_element::get_window_rect(self.element.ptr()) }
    }

    fn is_geometry_settable(&self) -> (bool, bool) {
        unsafe {
            (
                ax_element::is_attribute_settable(self.element.ptr(), kAXPositionAttribute),
                ax_element::is_attribute_settable(self.element.ptr(), kAXSizeAttribute),
            )
        }
    }

    fn cg_frame(&self) -> Option<Rect> {
        window_cg_frame(self.window_id)
    }

    fn refresh_element(&mut self) -> bool {
        let Some(new_elem) = self.adapter.refresh_after_stale(self.window_id, self.pid) else {
            return false;
        };
        self.element = new_elem;
        true
    }

    fn log_write_diagnostics(&self, target: Rect, outcome: &WriteOutcome) {
        log_write_diagnostics(
            self.adapter,
            self.window_id,
            self.pid,
            self.element.ptr(),
            target,
            outcome,
        );
    }

    fn log_refresh_miss(&self, target: Rect) {
        if log::log_enabled!(log::Level::Debug) {
            let listed = self.adapter.windows_for_pid_memoized(self.pid);
            let ids: Vec<WindowId> = listed
                .unwrap_or_default()
                .iter()
                .map(|(_, wid)| *wid)
                .collect();
            let app_name = self.adapter.app_identity(self.pid).name;
            log::debug!(
                "write_diag win={} outcome=Gone target={:?}\n  refresh_element found no match\n  app: {:?} pid {}\n  app still lists {} window(s): {:?}",
                self.window_id,
                target,
                app_name,
                self.pid,
                ids.len(),
                ids,
            );
        }
        self.adapter.evict_element(self.window_id);
    }
}

/// One line describing the element a failed write actually landed on.
///
/// A write that never converges has three plausible causes and the rect
/// numbers alone cannot tell them apart: the cached element belongs to a
/// different window than its key (aliasing), the window refuses geometry
/// writes (fullscreen / zoomed / fixed-size / off on an inactive Space),
/// or the app is simply too busy to service the write. This answers all
/// three at once — `elem_wid` vs `window_id` is the aliasing check,
/// `settable` is the refusal check, and the app name says who to blame.
///
/// Only called on a non-`Ok` outcome, which the pin backoff already rate
/// limits to roughly one per window per `PIN_BACKOFF`.
fn log_write_diagnostics(
    adapter: &MacOsAdapter,
    window_id: WindowId,
    pid: i32,
    element: AXUIElementRef,
    target: Rect,
    outcome: &WriteOutcome,
) {
    if !log::log_enabled!(log::Level::Debug) {
        return;
    }
    let app_name = adapter.app_identity(pid).name;
    unsafe {
        let elem_wid = ax_element::ax_window_id_from_element(element);
        log::debug!(
            "write_diag win={} outcome={:?} target={:?}\n  element reports window id {:?} (aliased: {})\n  app: {:?} pid {}\n  settable: position={} size={}\n  state: minimized={} hidden={} subrole={:?}",
            window_id,
            outcome,
            target,
            elem_wid,
            elem_wid.is_some_and(|w| w != window_id),
            app_name,
            pid,
            ax_element::is_attribute_settable(element, kAXPositionAttribute),
            ax_element::is_attribute_settable(element, kAXSizeAttribute),
            ax_element::bool_attribute(element, kAXMinimizedAttribute),
            ax_element::bool_attribute(element, kAXHiddenAttribute),
            ax_element::string_attribute(element, kAXSubroleAttribute),
        );
    }
}

impl MacOsAdapter {
    fn active_displays_with(
        &self,
        fetch_snapshots: impl FnOnce() -> Vec<cg_display::RawDisplaySnapshot>,
    ) -> Vec<DisplayInfo> {
        if let Some(cached) = self.cached_displays.borrow().as_ref() {
            return cached.clone();
        }
        self.refresh_displays_with(fetch_snapshots)
    }

    fn refresh_displays_with(
        &self,
        fetch_snapshots: impl FnOnce() -> Vec<cg_display::RawDisplaySnapshot>,
    ) -> Vec<DisplayInfo> {
        let snapshots = fetch_snapshots();
        let resolved = self.display_geometry.borrow_mut().resolve(&snapshots);
        let mut cache = self.cached_displays.borrow_mut();
        let ids_changed = cache.as_ref().is_none_or(|prev| {
            prev.len() != resolved.len()
                || prev.iter().zip(resolved.iter()).any(|(a, b)| a.id != b.id)
        });
        if ids_changed {
            crate::macos::spaces::invalidate_uuid_cache();
        }
        *cache = Some(resolved.clone());
        resolved
    }

    /// The per-pid poll body, batched under a lazily-populated CG snapshot.
    /// Classification is owned here, at the element cache: an id already
    /// cached keeps its class (first-classification-wins — the sweep
    /// never re-reads role/subrole for it); a fresh id classifies now,
    /// fetching `cg_window_level::window_levels()` lazily on the first miss.
    /// Unmanageable classes (sheets, unknowns) are filtered here — never
    /// cached, never listed.
    fn poll_one_pid(&self, pid: i32, levels: &mut Option<HashMap<WindowId, i32>>) -> WindowListing {
        let Some(windows) = self.windows_for_pid_memoized(pid) else {
            // AX errored or the app element would not answer: the blackout
            // signature, not death evidence.
            return WindowListing::NoAnswer;
        };
        let mut result = Vec::new();
        for (element, window_id) in windows {
            let class = match self.observation.cached_class_for_pid(window_id, pid) {
                Some(cached) => cached,
                None => {
                    let gated = resolve_uncached_class(
                        window_id,
                        levels,
                        cg_window_level::window_levels,
                        || unsafe { ax_element::classify(element.ptr()) },
                    );
                    if gated.is_manageable() {
                        log::info!("classified win={} pid={} class={:?}", window_id, pid, gated);
                    } else {
                        log::debug!(
                            "classified win={} pid={} class={:?} (unmanageable, uncached)",
                            window_id,
                            pid,
                            gated
                        );
                    }
                    if !gated.is_manageable() {
                        continue;
                    }
                    gated
                }
            };
            // Uniform 4-notification enrollment + dedupe via `WindowObservation`:
            // windows already enrolled on `WindowCreated` are skipped with zero
            // duplicate AX calls; newly discovered or retryable ones enroll now.
            self.observation
                .observe_window(window_id, element, pid, class);
            result.push(window_id);
        }
        WindowListing::Answered(result)
    }
}

fn resolve_uncached_class(
    window_id: WindowId,
    levels: &mut Option<HashMap<WindowId, i32>>,
    fetch_levels: impl FnOnce() -> HashMap<WindowId, i32>,
    classify_fresh: impl FnOnce() -> WindowClass,
) -> WindowClass {
    let lowered = classify_fresh();
    let levels_map = levels.get_or_insert_with(fetch_levels);
    WindowClass::apply_level_gate(lowered, levels_map.get(&window_id).copied())
}

impl OsAdapter for MacOsAdapter {
    fn running_app_pids(&self) -> Vec<i32> {
        ns_workspace::running_app_pids()
    }

    fn is_pid_alive(&self, pid: i32) -> bool {
        if pid <= 0 {
            return false;
        }
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
        let read = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            )
        };
        if read == size {
            return info.pbi_status != libc::SZOMB;
        }
        // `EPERM` means the process exists under another UID (e.g. SecurityAgent).
        std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }

    fn frontmost_pid(&self) -> Option<i32> {
        ax_element::frontmost_pid()
    }

    fn poll_windows_for_pids(&self, pids: &[i32]) -> Vec<(i32, WindowListing)> {
        // Lazily populated CG level snapshot: fetched only on the first
        // uncached window classification, so steady-state sweeps pay 0
        // WindowServer IPCs when all windows are already cached.
        let mut levels: Option<HashMap<WindowId, i32>> = None;
        pids.iter()
            .map(|&pid| (pid, self.poll_one_pid(pid, &mut levels)))
            .collect()
    }

    fn focused_window_for_pid(&self, pid: i32) -> Option<WindowId> {
        let app = self.app_element_for(pid)?;
        unsafe { ax_element::focused_window_for_app_element(app) }
    }

    fn active_displays(&self) -> Vec<DisplayInfo> {
        self.active_displays_with(cg_display::raw_display_snapshots)
    }

    fn refresh_displays(&self) -> Vec<DisplayInfo> {
        self.refresh_displays_with(cg_display::raw_display_snapshots)
    }

    fn primary_display_id(&self) -> u32 {
        cg_display::primary_display_id()
    }

    fn displays_on_first_desktop(&self) -> Option<SpaceDesktopStates> {
        let mut out = SpaceDesktopStates::new();
        crate::macos::spaces::try_visit_states(|state| {
            out.push(state.display_id, state.on_first_desktop());
        })?;
        // An empty answer on a GUI session means every display entry was
        // skipped (UUID→id mapping or dictionary shape): treat it as the
        // detector being unavailable so the state layer warns and fails
        // open instead of silently deciding there is nothing to gate.
        if out.is_empty() {
            return None;
        }
        Some(out)
    }

    fn set_window_rect(
        &self,
        window_id: WindowId,
        rect: Rect,
        top_edge_tile: bool,
    ) -> WriteOutcome {
        let (element, pid) = match self.resolve_element(window_id) {
            Some(v) => v,
            None => {
                log::debug!(
                    "set_window_rect cache miss for {} rect {:?}",
                    window_id,
                    rect
                );
                return WriteOutcome::Gone;
            }
        };
        // Suspend `AXEnhancedUserInterface` for the duration of the write.
        // With it on, Chromium- and Gecko-based apps animate every AX frame
        // change, so a workspace switch visibly crawls the window into place
        // — and the writer's readback lands mid-animation, reads as drift,
        // and re-writes, restarting the animation. yabai, Rectangle and
        // Amethyst all toggle it off around frame writes for this reason.
        // Restored on drop, since assistive tech (VoiceOver) relies on it.
        let started = std::time::Instant::now();
        let enhanced_ui = self.enhanced_ui_guard(pid);
        let mut backend = MacOsWriteBackend {
            adapter: self,
            window_id,
            pid,
            element,
        };
        let outcome = window_writer::write_window_rect(&mut backend, rect);
        let enhanced_was_on = enhanced_ui.was_enabled();
        drop(enhanced_ui);
        // A failed top-row tile write may contribute WindowServer-grounded
        // evidence for an extra enforced inset. Skip the display snapshot read
        // on clean `Ok` writes when no pending evidence sequence is open.
        if top_edge_tile {
            let is_clamp_outcome = matches!(
                &outcome,
                WriteOutcome::Pinned { .. } | WriteOutcome::Drift { .. }
            );
            let has_pending = self.display_geometry.borrow().has_pending_evidence();
            if is_clamp_outcome || has_pending {
                let snapshots = cg_display::raw_display_snapshots();
                let mut tracker = self.display_geometry.borrow_mut();
                let geometry_changed = if is_clamp_outcome {
                    if let Some(actual) = window_cg_frame(window_id) {
                        tracker.record_top_row_clamp(&snapshots, rect, actual)
                    } else {
                        tracker.clear_pending_at(&snapshots, rect);
                        false
                    }
                } else {
                    tracker.clear_pending_at(&snapshots, rect);
                    false
                };
                drop(tracker);
                if geometry_changed {
                    self.cached_displays.borrow_mut().take();
                }
            }
        }
        log::debug!(
            "set_window_rect win={} pid={} took {:?} outcome={} enhanced_ui={}",
            window_id,
            pid,
            started.elapsed(),
            if outcome.is_ok() { "Ok" } else { "failed" },
            if enhanced_was_on {
                "ON (suspended for write)"
            } else {
                "off"
            },
        );
        outcome
    }

    fn window_rect(&self, window_id: WindowId) -> Option<Rect> {
        let (element, _) = self.cache_get_element(window_id)?;
        unsafe { ax_element::get_window_rect(element.ptr()) }
    }

    fn window_kind(&self, window_id: WindowId) -> Option<WindowClass> {
        self.observation.cached_class(window_id)
    }

    fn window_title(&self, window_id: WindowId) -> Option<String> {
        let (element, _) = self.cache_get_element(window_id)?;
        unsafe { ax_element::string_attribute(element.ptr(), kAXTitleAttribute) }
    }

    fn window_identity(&self, window_id: WindowId) -> Option<crate::adapter::LiveWindowIdentity> {
        let (element, pid) = self.cache_get_element(window_id)?;
        // AXIdentifier is optional. Refuse generic/repeated identifiers rather
        // than letting two windows in one app inherit each other's homes.
        let identifier = unsafe { ax_element::string_attribute(element.ptr(), "AXIdentifier") }?;
        if identifier.trim().is_empty() {
            return None;
        }
        let windows = self.windows_for_pid_memoized(pid)?;
        let matching: Vec<_> = windows
            .iter()
            .filter(|(window, _)| unsafe {
                ax_element::string_attribute(window.ptr(), "AXIdentifier").as_ref()
                    == Some(&identifier)
            })
            .collect();
        if matching.len() != 1 || matching[0].1 != window_id {
            return None;
        }
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of_val(&info) as i32;
        let read = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                &mut info as *mut _ as *mut c_void,
                size,
            )
        };
        if read != size || info.pbi_pid != pid as u32 {
            return None;
        }
        let mut boot = [0u8; 128];
        let mut len = boot.len();
        let result = unsafe {
            libc::sysctlbyname(
                c"kern.bootsessionuuid".as_ptr(),
                boot.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if result != 0 || len == 0 || len > boot.len() {
            return None;
        }
        let boot = std::str::from_utf8(&boot[..len])
            .ok()?
            .trim_end_matches('\0')
            .to_owned();
        if boot.is_empty() {
            return None;
        }
        Some(crate::adapter::LiveWindowIdentity {
            boot,
            process_start: (info.pbi_start_tvsec, info.pbi_start_tvusec),
            pid,
            window_id,
            accessibility_id: identifier,
        })
    }

    fn raise_window(&self, window_id: WindowId) {
        if let Some((element, _pid)) = self.cache_get_element(window_id) {
            unsafe { ax_element::raise_window(element.ptr()) };
        }
    }

    fn focus_window(&self, window_id: WindowId) {
        let (element, pid) = match self.resolve_element(window_id) {
            Some(v) => v,
            None => {
                log::warn!(
                    "focus_window: element not found in cache for window {}",
                    window_id
                );
                return;
            }
        };
        let app = self.app_element_for(pid);
        unsafe { ax_element::focus_window_with_app(element.ptr(), app, pid) };
    }

    fn close_window(&self, window_id: WindowId) {
        if let Some((element, _pid)) = self.cache_get_element(window_id) {
            unsafe { ax_element::close_window(element.ptr()) };
            // Remove from cache regardless — the element is no longer valid
            self.evict_element(window_id);
        }
    }

    fn hide_windows(&self, placements: &std::collections::HashMap<WindowId, HidePlacement>) {
        // Position-only, always: hiding moves the window offscreen, size is
        // irrelevant. Any size write triggers Firefox reflow (and the 3x
        // verify loop in `set_window_rect`), so hide never resizes.
        for (&wid, placement) in placements {
            let rect = placement.rect();
            if let Err(e) = self.set_position_refreshed(wid, rect.x, rect.y) {
                log::warn!(
                    "hide_windows: failed to hide window {} at {:?}: {}",
                    wid,
                    placement,
                    e
                );
            }
        }
    }

    fn windows_are_hidden(&self, window_ids: &[WindowId]) -> HashMap<WindowId, bool> {
        let mut result: HashMap<WindowId, bool> = HashMap::with_capacity(window_ids.len());
        // Windows whose own attributes say visible, keyed by pid, awaiting
        // the app-hidden verdict.
        let mut app_check: HashMap<i32, Vec<WindowId>> = HashMap::new();
        for &window_id in window_ids {
            let Some((element, pid)) = self.cache_get_element(window_id) else {
                // Same answer the per-window probe gave: no element, no
                // hidden verdict.
                result.insert(window_id, false);
                continue;
            };
            unsafe {
                // Per-window state: minimized to the Dock or hidden in place.
                if ax_element::bool_attribute(element.ptr(), kAXMinimizedAttribute)
                    || ax_element::bool_attribute(element.ptr(), kAXHiddenAttribute)
                {
                    result.insert(window_id, true);
                    continue;
                }
            }
            app_check.entry(pid).or_default().push(window_id);
        }
        // The whole app hidden (Cmd-H) hides every window too — one app
        // element and one `kAXHidden` read per pid covers all of them.
        // An app element that would not build reads as not hidden.
        for (pid, ids) in app_check {
            let app_hidden = self
                .app_element_for(pid)
                .is_some_and(|app| unsafe { ax_element::bool_attribute(app, kAXHiddenAttribute) });
            for window_id in ids {
                result.insert(window_id, app_hidden);
            }
        }
        result
    }

    fn window_is_fullscreen(&self, window_id: WindowId) -> bool {
        let Some((element, _pid)) = self.cache_get_element(window_id) else {
            return false;
        };
        unsafe { ax_element::bool_attribute(element.ptr(), AX_FULLSCREEN_ATTRIBUTE) }
    }

    /// Release every OS-side resource cached for `window_id`. The trait
    /// doc describes the prod contract; the fake records the call so state
    /// tests can assert every untrack path evicts exactly once.
    fn forget_window(&self, window_id: WindowId) {
        self.evict_element(window_id);
    }

    /// Termination funnel for cached-but-untracked members of `pid`. The
    /// per-window untrack loop in `on_app_terminated` covers store-tracked
    /// windows; this releases what the observer cached beyond that set.
    fn forget_pid(&self, pid: i32) -> usize {
        let evicted = self.observation.retire_pid(pid);
        // Both the app-element memo and identity memo die with the pid so
        // a relaunch never observes stale entries before TTL expiry.
        self.app_elements.borrow_mut().remove(&pid);
        self.identities.borrow_mut().entries.remove(&pid);
        if evicted > 0 {
            log::debug!(
                "forget_pid: released {} cached element(s) for pid {}",
                evicted,
                pid
            );
        }
        evicted
    }

    /// Tick-sweep cache-vs-store diff: cached elements the store no longer
    /// tracks (excluded apps' post-bootstrap windows, missed terminations,
    /// windows that closed between resync and untrack) are evicted here —
    /// the funnel that gives every cached ref a release path.
    fn prune_untracked_elements(&self, keep: &std::collections::HashSet<WindowId>) -> usize {
        let evicted = self.observation.prune_untracked(keep);
        if evicted > 0 {
            log::debug!(
                "prune_untracked_elements: released {} element(s) not tracked by the store",
                evicted
            );
        }
        evicted
    }

    /// The memoized identity ask — one entry per pid, targeted lookup for
    /// small miss sets and one scan + GC for larger batches.
    fn app_identities(&self, pids: &[i32]) -> HashMap<i32, AppIdentity> {
        self.resolved_identities(pids)
    }

    fn app_identity(&self, pid: i32) -> AppIdentity {
        let now = Instant::now();
        let mut memo = self.identities.borrow_mut();
        if let Some((identity, at)) = memo.entries.get(&pid) {
            if now.duration_since(*at) < IDENTITY_TTL {
                return identity.clone();
            }
        }
        self.resolve_missing_identities(&mut memo, std::slice::from_ref(&pid), now);
        memo.entries
            .get(&pid)
            .map(|(identity, _)| identity.clone())
            .unwrap_or_default()
    }

    fn window_class_fresh(&self, window_id: WindowId) -> Option<WindowClass> {
        let (element, pid) = self.resolve_element(window_id)?;
        let classified = unsafe { ax_element::classify(element.ptr()) };
        let gated = WindowClass::apply_level_gate(
            classified,
            crate::macos::cg_window_level::window_level(window_id),
        );
        let _ = pid;
        Some(gated)
    }

    fn classify_click(&self, x: f64, y: f64) -> ClickTarget {
        cg_window_level::classify_click_at(x, y, &self.active_displays(), std::process::id() as i32)
    }
}

impl AdapterObserverRegistry for MacOsAdapter {
    fn attach_observer(&mut self, pid: i32) {
        self.observation.attach_app(pid);
    }

    fn ensure_observer(&mut self, pid: i32) {
        self.observation.ensure_app_observed(pid);
    }

    fn detach_observer(&mut self, pid: i32) {
        self.observation.detach_app(pid);
    }

    fn observed_pids(&self) -> Vec<i32> {
        let mut pids = self.observation.observed_pids();
        pids.extend(self.app_elements.borrow().keys().copied());
        pids.sort_unstable();
        pids.dedup();
        pids
    }

    fn refresh_aged_observers(&mut self, older_than: std::time::Duration) {
        self.observation.refresh_aged(older_than);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::Arc;

    use super::*;

    fn test_adapter() -> MacOsAdapter {
        MacOsAdapter::with_callback(Box::new(|_| {}))
    }

    #[test]
    fn is_pid_alive_reports_self_true_and_reaped_child_false() {
        let adapter = test_adapter();
        assert!(adapter.is_pid_alive(std::process::id() as i32));
        assert!(!adapter.is_pid_alive(0));
        assert!(!adapter.is_pid_alive(-1));

        let mut child = std::process::Command::new("sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        let child_pid = child.id() as i32;
        let _ = child.wait();
        assert!(!adapter.is_pid_alive(child_pid));
    }

    #[test]
    fn lazy_window_levels_fetches_once_on_miss_and_zero_when_cached() {
        let mut levels: Option<HashMap<WindowId, i32>> = None;
        let fetches = Cell::new(0usize);

        // Cached windows do not touch `resolve_uncached_class` / `fetch_levels`.
        let cached: Option<WindowClass> = Some(WindowClass::Standard);
        assert!(cached.is_some());
        assert_eq!(fetches.get(), 0);

        // First miss fetches levels once; second miss reuses the populated map.
        let c1 = resolve_uncached_class(
            101,
            &mut levels,
            || {
                fetches.set(fetches.get() + 1);
                HashMap::from([(101, 3), (102, 0)])
            },
            || WindowClass::Standard,
        );
        let c2 = resolve_uncached_class(
            102,
            &mut levels,
            || {
                fetches.set(fetches.get() + 1);
                HashMap::new()
            },
            || WindowClass::Standard,
        );
        assert_eq!(fetches.get(), 1);
        assert_eq!(c1, WindowClass::Untracked);
        assert_eq!(c2, WindowClass::Standard);
    }

    #[test]
    fn active_displays_caches_and_invalidates_on_refresh_and_top_band_clamp() {
        let adapter = test_adapter();
        let fetches = Cell::new(0usize);
        let snap = || {
            vec![cg_display::RawDisplaySnapshot {
                id: 1,
                raw_origin: (0, 0),
                raw_size: (1920, 1080),
                appkit_inset: 25.0,
            }]
        };

        let first = adapter.active_displays_with(|| {
            fetches.set(fetches.get() + 1);
            snap()
        });
        let second = adapter.active_displays_with(|| {
            fetches.set(fetches.get() + 1);
            snap()
        });
        assert_eq!(fetches.get(), 1, "second active_displays must hit memo");
        assert_eq!(first[0].origin, (0, 25));
        assert_eq!(second[0].origin, (0, 25));

        // Explicit refresh bypasses the cache.
        let _ = adapter.refresh_displays_with(|| {
            fetches.set(fetches.get() + 1);
            snap()
        });
        assert_eq!(fetches.get(), 2);

        // Two consistent top-row clamp observations promote a band and invalidate cache.
        let snaps = snap();
        let target = Rect::new(10.0, 25.0, 800.0, 600.0);
        let actual = Rect::new(10.0, 55.0, 800.0, 600.0);
        assert!(!adapter
            .display_geometry
            .borrow_mut()
            .record_top_row_clamp(&snaps, target, actual));
        assert!(adapter.cached_displays.borrow().is_some());
        assert!(adapter
            .display_geometry
            .borrow_mut()
            .record_top_row_clamp(&snaps, target, actual));
        adapter.cached_displays.borrow_mut().take();

        let third = adapter.active_displays_with(|| {
            fetches.set(fetches.get() + 1);
            snap()
        });
        assert_eq!(fetches.get(), 3);
        assert_eq!(third[0].origin, (0, 55));
    }

    #[test]
    fn forget_pid_evicts_identity_memo_entry() {
        let adapter = test_adapter();
        adapter.identities.borrow_mut().entries.insert(
            4242,
            (
                AppIdentity {
                    bundle: Some(Arc::from("com.example.test")),
                    name: Some(Arc::from("TestApp")),
                },
                Instant::now(),
            ),
        );
        assert_eq!(
            adapter.app_identity(4242).bundle.as_deref(),
            Some("com.example.test")
        );
        adapter.forget_pid(4242);
        assert!(!adapter.identities.borrow().entries.contains_key(&4242));
    }
}

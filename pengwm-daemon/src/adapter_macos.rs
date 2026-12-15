use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::adapter::{
    AppIdentity, ClickTarget, DisplayInfo, LiveWindowIdentity,
    ObserverRegistry as AdapterObserverRegistry, OsAdapter, SpaceDesktopStates, WindowClass,
    WindowListing,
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

/// How long a positive memoized identity stays authoritative without
/// re-asking. App identity (bundle id, display name) never changes while a
/// process lives, so this is purely the pid-reuse backstop on top of the
/// snapshot-driven GC, which is the correctness path.
const IDENTITY_TTL: Duration = Duration::from_secs(60);

/// How long an unresolved/negative identity (`bundle` and `name` both `None`)
/// stays cached before retrying or pruning. Short enough to pick up late-naming
/// apps while preventing repeated `NSRunningApplication` lookups for non-AppKit
/// processes.
const IDENTITY_NEG_TTL: Duration = Duration::from_secs(10);

/// Fallback interval for re-reading `NSScreen::screens()` top insets when
/// CoreGraphics display IDs and bounds have not changed (covers Headless mode
/// where `NSApplicationDidChangeScreenParametersNotification` may not fire).
const DISPLAY_INSET_REFRESH_INTERVAL: Duration = Duration::from_secs(30);

struct DisplayCache {
    resolved: Option<Vec<DisplayInfo>>,
    last_cg: Vec<cg_display::CgDisplaySnapshot>,
    last_inset_refresh: Option<Instant>,
}

impl DisplayCache {
    fn new() -> Self {
        Self {
            resolved: None,
            last_cg: Vec::new(),
            last_inset_refresh: None,
        }
    }
}

pub struct MacOsAdapter {
    observation: WindowObservation,
    /// Unified per-pid resource table owning both the memoized app-level
    /// `AXUIElementRef` (behind `EnhancedUiGuard`, window polling, and focus
    /// writes) and the memoized `AppIdentity` (behind `app_identities` and
    /// `app_identity`). Evicted atomically on `forget_pid`, with app-element
    /// invalidation on observer attach/renewal and TTL/GC eviction on identity
    /// miss resolution.
    pid_resources: RefCell<HashMap<i32, PidResources>>,
    /// Per-adapter display geometry and confirmed top-band state (no globals).
    display_geometry: RefCell<cg_display::DisplayGeometryTracker>,
    /// Memoized display geometry + C-level snapshot gate for 2 s periodic syncs.
    display_cache: RefCell<DisplayCache>,
}

#[derive(Clone)]
struct CachedIdentity {
    identity: AppIdentity,
    cached_at: Instant,
}

impl CachedIdentity {
    fn is_positive(&self) -> bool {
        self.identity.bundle.is_some() || self.identity.name.is_some()
    }

    fn ttl(&self) -> Duration {
        if self.is_positive() {
            IDENTITY_TTL
        } else {
            IDENTITY_NEG_TTL
        }
    }

    fn is_fresh(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.cached_at) < self.ttl()
    }
}

/// Per-pid adapter-side OS resources outside `WindowObservation`.
#[derive(Default)]
struct PidResources {
    app_element: Option<CFRef<AXUIElementRef>>,
    identity: Option<CachedIdentity>,
}

impl PidResources {
    fn is_empty(&self) -> bool {
        self.app_element.is_none() && self.identity.is_none()
    }
}

impl MacOsAdapter {
    pub fn with_callback(callback: Box<dyn Fn(DaemonEvent) + Send>) -> Self {
        Self {
            observation: WindowObservation::new(callback),
            pid_resources: RefCell::new(HashMap::new()),
            display_geometry: RefCell::new(cg_display::DisplayGeometryTracker::new()),
            display_cache: RefCell::new(DisplayCache::new()),
        }
    }

    /// Return a retained `CFRef<AXUIElementRef>` for `pid`, caching one per
    /// active pid in `pid_resources` until invalidated on observer renewal or
    /// evicted via `forget_pid`.
    fn app_element_for(&self, pid: i32) -> Option<CFRef<AXUIElementRef>> {
        if let Some(app) = self
            .pid_resources
            .borrow()
            .get(&pid)
            .and_then(|res| res.app_element.as_ref())
        {
            return Some(app.clone());
        }
        let app = unsafe { ax_element::create_app_element(pid)? };
        self.pid_resources
            .borrow_mut()
            .entry(pid)
            .or_default()
            .app_element = Some(app.clone());
        Some(app)
    }

    /// Clear any cached `app_element` for `pid` (dropping the `PidResources`
    /// entry if no identity remains) so post-wake and post-renewal writes/polls
    /// create a fresh `AXUIElementRef`.
    fn invalidate_app_element(&self, pid: i32) {
        let mut resources = self.pid_resources.borrow_mut();
        if let Some(entry) = resources.get_mut(&pid) {
            entry.app_element = None;
            if entry.is_empty() {
                resources.remove(&pid);
            }
        }
    }

    fn refresh_aged_observers_with(&self, refresh: impl FnOnce() -> Vec<i32>) {
        for pid in refresh() {
            self.invalidate_app_element(pid);
        }
    }

    /// The Enhanced-UI guard for one write: one app-element resolution
    /// per pid per process, one flag read per write.
    fn enhanced_ui_guard(&self, pid: i32) -> ax_element::EnhancedUiGuard {
        match self.app_element_for(pid) {
            Some(app) => unsafe { ax_element::EnhancedUiGuard::suspend(app) },
            None => ax_element::EnhancedUiGuard::inactive(),
        }
    }

    fn prune_expired_identities(resources: &mut HashMap<i32, PidResources>, now: Instant) {
        resources.retain(|_, entry| {
            if entry
                .identity
                .as_ref()
                .is_some_and(|cached| !cached.is_fresh(now))
            {
                entry.identity = None;
            }
            !entry.is_empty()
        });
    }

    /// Resolve missing pids into `resources`. Small miss sets (`<= 4`) query
    /// `NSRunningApplication::runningApplicationWithProcessIdentifier` directly;
    /// larger batches run one `runningApplications` scan and GC vanished positives.
    fn resolve_missing_identities_with(
        resources: &mut HashMap<i32, PidResources>,
        missing: &[i32],
        now: Instant,
        fetch_small: impl FnOnce(&[i32]) -> Vec<(i32, AppIdentity)>,
        fetch_all: impl FnOnce() -> HashMap<i32, AppIdentity>,
    ) {
        if missing.is_empty() {
            return;
        }
        if missing.len() <= 4 {
            for (pid, identity) in fetch_small(missing) {
                resources.entry(pid).or_default().identity = Some(CachedIdentity {
                    identity,
                    cached_at: now,
                });
            }
        } else {
            let live = fetch_all();
            for (pid, entry) in resources.iter_mut() {
                if !live.contains_key(pid)
                    && entry
                        .identity
                        .as_ref()
                        .is_some_and(CachedIdentity::is_positive)
                {
                    entry.identity = None;
                }
            }
            for &pid in missing {
                let identity = live.get(&pid).cloned().unwrap_or_default();
                resources.entry(pid).or_default().identity = Some(CachedIdentity {
                    identity,
                    cached_at: now,
                });
            }
        }
        Self::prune_expired_identities(resources, now);
    }

    fn resolved_identities_with(
        &self,
        pids: &[i32],
        now: Instant,
        fetch_small: impl FnOnce(&[i32]) -> Vec<(i32, AppIdentity)>,
        fetch_all: impl FnOnce() -> HashMap<i32, AppIdentity>,
    ) -> HashMap<i32, AppIdentity> {
        let mut resources = self.pid_resources.borrow_mut();
        let mut missing: Vec<i32> = Vec::new();
        for &pid in pids {
            let fresh = resources
                .get(&pid)
                .and_then(|entry| entry.identity.as_ref())
                .is_some_and(|cached| cached.is_fresh(now));
            if !fresh && !missing.contains(&pid) {
                missing.push(pid);
            }
        }
        Self::resolve_missing_identities_with(
            &mut resources,
            &missing,
            now,
            fetch_small,
            fetch_all,
        );
        pids.iter()
            .filter_map(|&pid| {
                resources
                    .get(&pid)
                    .and_then(|entry| entry.identity.as_ref())
                    .map(|cached| (pid, cached.identity.clone()))
            })
            .collect()
    }

    fn windows_for_pid_memoized(&self, pid: i32) -> Option<Vec<(CFRef<AXUIElementRef>, WindowId)>> {
        let app = self.app_element_for(pid)?;
        unsafe { ax_element::windows_for_app_element(app.ptr()) }
    }

    fn windows_for_pid_memoized_raw(
        &self,
        pid: i32,
    ) -> Option<Vec<(CFRef<AXUIElementRef>, WindowId)>> {
        let app = self.app_element_for(pid)?;
        unsafe { ax_element::windows_for_app_element_raw(app.ptr()) }
    }

    /// Re-query `pid` for a fresh `AXUIElementRef` matching `window_id`.
    fn refresh_element(&self, window_id: WindowId, pid: i32) -> Option<CFRef<AXUIElementRef>> {
        let result = self
            .windows_for_pid_memoized_raw(pid)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(elem, wid)| (wid == window_id).then_some(elem))
            .last();
        if let Some(ref elem) = result {
            unsafe { ax_element::apply_messaging_timeout(elem.ptr()) };
        }
        result
    }

    fn resolve_element(&self, window_id: WindowId) -> Option<(CFRef<AXUIElementRef>, i32)> {
        self.observation
            .cached_element(window_id)
            .or_else(|| self.discover_window(window_id))
    }

    /// Re-poll `pid` after a stale-element error, replacing the cached element
    /// and re-enrolling notifications on hit or retiring the window on miss.
    fn refresh_after_stale(&self, window_id: WindowId, pid: i32) -> Option<CFRef<AXUIElementRef>> {
        if let Some(new_elem) = self.refresh_element(window_id, pid) {
            // First-classification-wins (ADR-0003): keeps the cached class if
            // present and only classifies when absent.
            self.observation
                .replace_window_element(window_id, pid, new_elem.clone(), || unsafe {
                    ax_element::classify_with_level_gate(new_elem.ptr(), window_id)
                });
            return Some(new_elem);
        }
        self.observation.retire_window(window_id);
        None
    }

    /// Position-only write with stale-element refresh. Hide never resizes:
    /// moving offscreen avoids Firefox reflow storms and the 3x verify loop.
    fn set_position_refreshed(&self, window_id: WindowId, x: f64, y: f64) -> Result<(), String> {
        let (element, pid) = self
            .resolve_element(window_id)
            .ok_or_else(|| format!("element not found in cache for window {}", window_id))?;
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

    /// Fallback scan across running apps when `window_id` is absent from cache.
    fn discover_window(&self, window_id: WindowId) -> Option<(CFRef<AXUIElementRef>, i32)> {
        for pid in ns_workspace::running_app_pids() {
            let Some(elem) = self.refresh_element(window_id, pid) else {
                continue;
            };
            log::debug!("discover_window hit {} pid {}", window_id, pid);
            let class = self
                .observation
                .cached_class_for_pid(window_id, pid)
                .unwrap_or_else(|| unsafe {
                    ax_element::classify_with_level_gate(elem.ptr(), window_id)
                });
            self.observation
                .observe_window(window_id, elem.clone(), pid, class);
            return Some((elem, pid));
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
    }

    fn set_size(&mut self, width: f64, height: f64) -> Result<(), String> {
        unsafe { ax_element::set_window_size_raw(self.element.ptr(), width, height) }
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
        if !log::log_enabled!(log::Level::Debug) {
            return;
        }
        let listed = self.adapter.windows_for_pid_memoized_raw(self.pid);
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
}

/// Log element-aliasing, settability, and window state on a failed write.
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
        fetch_cg: impl FnOnce() -> Vec<cg_display::CgDisplaySnapshot>,
        fetch_insets: impl FnOnce() -> Vec<(u32, f64)>,
        now: Instant,
    ) -> Vec<DisplayInfo> {
        if let Some(cached) = self.display_cache.borrow().resolved.as_ref() {
            return cached.clone();
        }
        self.refresh_displays_with(fetch_cg, fetch_insets, now)
    }

    fn refresh_displays_with(
        &self,
        fetch_cg: impl FnOnce() -> Vec<cg_display::CgDisplaySnapshot>,
        fetch_insets: impl FnOnce() -> Vec<(u32, f64)>,
        now: Instant,
    ) -> Vec<DisplayInfo> {
        let cg = fetch_cg();
        self.resolve_and_cache_displays(cg, fetch_insets, now)
    }

    fn sync_displays_with(
        &self,
        fetch_cg: impl FnOnce() -> Vec<cg_display::CgDisplaySnapshot>,
        fetch_insets: impl FnOnce() -> Vec<(u32, f64)>,
        now: Instant,
    ) -> Vec<DisplayInfo> {
        let cg = fetch_cg();
        {
            let cache = self.display_cache.borrow();
            if let (Some(resolved), Some(last_refresh)) =
                (cache.resolved.as_ref(), cache.last_inset_refresh)
            {
                if cache.last_cg == cg
                    && now.saturating_duration_since(last_refresh) < DISPLAY_INSET_REFRESH_INTERVAL
                {
                    return resolved.clone();
                }
            }
        }
        self.resolve_and_cache_displays(cg, fetch_insets, now)
    }

    fn resolve_and_cache_displays(
        &self,
        cg: Vec<cg_display::CgDisplaySnapshot>,
        fetch_insets: impl FnOnce() -> Vec<(u32, f64)>,
        now: Instant,
    ) -> Vec<DisplayInfo> {
        let insets = if cg.is_empty() {
            Vec::new()
        } else {
            fetch_insets()
        };
        let snapshots = cg_display::complete_raw_snapshots(&cg, &insets);
        let resolved = self.display_geometry.borrow_mut().resolve(&snapshots);
        let mut cache = self.display_cache.borrow_mut();
        let ids_changed = cache.resolved.as_ref().is_none_or(|prev| {
            prev.len() != resolved.len()
                || prev.iter().zip(resolved.iter()).any(|(a, b)| a.id != b.id)
        });
        if ids_changed {
            crate::macos::spaces::invalidate_uuid_cache();
        }
        cache.resolved = Some(resolved.clone());
        cache.last_cg = cg;
        cache.last_inset_refresh = Some(now);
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
        let Some(windows) = self.windows_for_pid_memoized_raw(pid) else {
            // AX errored or the app element would not answer: the blackout
            // signature, not death evidence.
            return WindowListing::NoAnswer;
        };
        let mut result = Vec::new();
        for (element, window_id) in windows {
            let class = match self.observation.cached_class_status_for_pid(window_id, pid) {
                Some((cached, stale)) => {
                    if stale {
                        unsafe { ax_element::apply_messaging_timeout(element.ptr()) };
                    }
                    cached
                }
                None => {
                    unsafe { ax_element::apply_messaging_timeout(element.ptr()) };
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
    if !lowered.is_manageable() {
        return lowered;
    }
    let levels_map = levels.get_or_insert_with(fetch_levels);
    WindowClass::apply_level_gate(lowered, levels_map.get(&window_id).copied())
}

fn proc_bsdinfo(pid: i32) -> Result<libc::proc_bsdinfo, Option<i32>> {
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
        Ok(info)
    } else {
        Err(std::io::Error::last_os_error().raw_os_error())
    }
}

fn boot_session_uuid() -> Option<&'static str> {
    static BOOT_UUID: OnceLock<Option<String>> = OnceLock::new();
    BOOT_UUID
        .get_or_init(|| {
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
            let uuid = std::str::from_utf8(&boot[..len])
                .ok()?
                .trim_end_matches('\0');
            (!uuid.is_empty()).then(|| uuid.to_owned())
        })
        .as_deref()
}

impl OsAdapter for MacOsAdapter {
    fn running_app_pids(&self) -> Vec<i32> {
        ns_workspace::running_app_pids()
    }

    fn is_pid_alive(&self, pid: i32) -> bool {
        if pid <= 0 {
            return false;
        }
        match proc_bsdinfo(pid) {
            Ok(info) => info.pbi_status != libc::SZOMB,
            // `EPERM` means the process exists under another UID (e.g. SecurityAgent).
            Err(Some(libc::EPERM)) => true,
            Err(_) => false,
        }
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

    fn probe_ax_ready(&self, pids: &[i32]) -> bool {
        let mut levels: Option<HashMap<WindowId, i32>> = None;
        for &pid in pids {
            let Some(app) = (unsafe { ax_element::create_app_element(pid) }) else {
                continue;
            };
            let Some(windows) = (unsafe { ax_element::windows_for_app_element_raw(app.ptr()) })
            else {
                continue;
            };
            for (element, wid) in windows {
                let class = match self.observation.cached_class_status_for_pid(wid, pid) {
                    Some((class, _)) => class,
                    None => {
                        unsafe { ax_element::apply_messaging_timeout(element.ptr()) };
                        resolve_uncached_class(
                            wid,
                            &mut levels,
                            cg_window_level::window_levels,
                            || unsafe { ax_element::classify(element.ptr()) },
                        )
                    }
                };
                if class.is_manageable() {
                    return true;
                }
            }
        }
        false
    }

    fn focused_window_for_pid(&self, pid: i32) -> Option<WindowId> {
        let app = self.app_element_for(pid)?;
        unsafe { ax_element::focused_window_for_app_element(app.ptr()) }
    }

    fn active_displays(&self) -> Vec<DisplayInfo> {
        self.active_displays_with(
            cg_display::cg_display_snapshots,
            ns_workspace::screen_top_insets,
            Instant::now(),
        )
    }

    fn sync_displays(&self) -> Vec<DisplayInfo> {
        self.sync_displays_with(
            cg_display::cg_display_snapshots,
            ns_workspace::screen_top_insets,
            Instant::now(),
        )
    }

    fn refresh_displays(&self) -> Vec<DisplayInfo> {
        self.refresh_displays_with(
            cg_display::cg_display_snapshots,
            ns_workspace::screen_top_insets,
            Instant::now(),
        )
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
        let started = Instant::now();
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
                    self.display_cache.borrow_mut().resolved = None;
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
        let (element, _) = self.observation.cached_element(window_id)?;
        unsafe { ax_element::get_window_rect(element.ptr()) }
    }

    fn window_kind(&self, window_id: WindowId) -> Option<WindowClass> {
        self.observation.cached_class(window_id)
    }

    fn window_title(&self, window_id: WindowId) -> Option<String> {
        let (element, _) = self.observation.cached_element(window_id)?;
        unsafe { ax_element::string_attribute(element.ptr(), kAXTitleAttribute) }
    }

    fn window_identity(&self, window_id: WindowId) -> Option<LiveWindowIdentity> {
        let (element, pid) = self.observation.cached_element(window_id)?;
        // Refuse empty or duplicate AXIdentifiers so two windows in one app
        // never inherit each other's homes.
        let identifier = unsafe { ax_element::string_attribute(element.ptr(), "AXIdentifier") }?;
        if identifier.trim().is_empty() {
            return None;
        }
        let windows = self.windows_for_pid_memoized(pid)?;
        let mut matched_id = None;
        for (window, wid) in &windows {
            if unsafe { ax_element::string_attribute(window.ptr(), "AXIdentifier") }.as_deref()
                == Some(identifier.as_str())
            {
                if matched_id.is_some() {
                    return None;
                }
                matched_id = Some(*wid);
            }
        }
        if matched_id != Some(window_id) {
            return None;
        }
        let info = proc_bsdinfo(pid).ok()?;
        if info.pbi_pid != pid as u32 {
            return None;
        }
        let boot = boot_session_uuid()?.to_owned();
        Some(LiveWindowIdentity {
            boot,
            process_start: (info.pbi_start_tvsec, info.pbi_start_tvusec),
            pid,
            window_id,
            accessibility_id: identifier,
        })
    }

    fn raise_window(&self, window_id: WindowId) {
        if let Some((element, _pid)) = self.observation.cached_element(window_id) {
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
        unsafe {
            ax_element::focus_window_with_app(element.ptr(), app.as_ref().map(CFRef::ptr), pid)
        };
    }

    fn close_window(&self, window_id: WindowId) {
        if let Some((element, _pid)) = self.observation.cached_element(window_id) {
            unsafe { ax_element::close_window(element.ptr()) };
            self.observation.retire_window(window_id);
        }
    }

    fn hide_windows(&self, placements: &HashMap<WindowId, HidePlacement>) {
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
        let mut app_check: HashMap<i32, Vec<WindowId>> = HashMap::new();
        for &window_id in window_ids {
            let Some((element, pid)) = self.observation.cached_element(window_id) else {
                result.insert(window_id, false);
                continue;
            };
            unsafe {
                if ax_element::bool_attribute(element.ptr(), kAXMinimizedAttribute)
                    || ax_element::bool_attribute(element.ptr(), kAXHiddenAttribute)
                {
                    result.insert(window_id, true);
                    continue;
                }
            }
            app_check.entry(pid).or_default().push(window_id);
        }
        // App-level Cmd-H hides every window; read kAXHidden once per pid.
        for (pid, ids) in app_check {
            let app_hidden = self.app_element_for(pid).is_some_and(|app| unsafe {
                ax_element::bool_attribute(app.ptr(), kAXHiddenAttribute)
            });
            for window_id in ids {
                result.insert(window_id, app_hidden);
            }
        }
        result
    }

    fn window_is_fullscreen(&self, window_id: WindowId) -> bool {
        let Some((element, _pid)) = self.observation.cached_element(window_id) else {
            return false;
        };
        unsafe { ax_element::bool_attribute(element.ptr(), AX_FULLSCREEN_ATTRIBUTE) }
    }

    fn forget_window(&self, window_id: WindowId) {
        self.observation.retire_window(window_id);
    }

    fn forget_pid(&self, pid: i32) -> usize {
        let evicted = self.observation.retire_pid(pid);
        // Drop app-element and identity entries together so a relaunch never sees stale data.
        self.pid_resources.borrow_mut().remove(&pid);
        if evicted > 0 {
            log::debug!(
                "forget_pid: released {} cached element(s) for pid {}",
                evicted,
                pid
            );
        }
        evicted
    }

    fn prune_untracked_elements(&self, is_tracked: &dyn Fn(WindowId) -> bool) -> usize {
        let evicted = self.observation.prune_untracked(is_tracked);
        if evicted > 0 {
            log::debug!(
                "prune_untracked_elements: released {} element(s) not tracked by the store",
                evicted
            );
        }
        evicted
    }

    fn cached_pids(&self) -> Vec<i32> {
        let mut pids = self.observation.observed_pids();
        pids.extend(self.pid_resources.borrow().keys().copied());
        pids.sort_unstable();
        pids.dedup();
        pids
    }

    fn app_identities(&self, pids: &[i32]) -> HashMap<i32, AppIdentity> {
        self.resolved_identities_with(
            pids,
            Instant::now(),
            ns_workspace::app_identities_for_pids,
            ns_workspace::running_app_identities,
        )
    }

    fn app_identity(&self, pid: i32) -> AppIdentity {
        let now = Instant::now();
        let mut resources = self.pid_resources.borrow_mut();
        if let Some(cached) = resources
            .get(&pid)
            .and_then(|entry| entry.identity.as_ref())
            .filter(|cached| cached.is_fresh(now))
        {
            return cached.identity.clone();
        }
        for (fetched_pid, identity) in ns_workspace::app_identities_for_pids(&[pid]) {
            resources.entry(fetched_pid).or_default().identity = Some(CachedIdentity {
                identity,
                cached_at: now,
            });
        }
        Self::prune_expired_identities(&mut resources, now);
        resources
            .get(&pid)
            .and_then(|entry| entry.identity.as_ref())
            .map(|cached| cached.identity.clone())
            .unwrap_or_default()
    }

    fn window_class_fresh(&self, window_id: WindowId) -> Option<WindowClass> {
        let (element, _pid) = self.resolve_element(window_id)?;
        Some(unsafe { ax_element::classify_with_level_gate(element.ptr(), window_id) })
    }

    fn classify_click(&self, x: f64, y: f64) -> ClickTarget {
        if crate::macos::menubar::contains_recent_dropdown_point(x, y) {
            return ClickTarget::SystemUi;
        }
        cg_window_level::classify_click_at(x, y, &self.active_displays(), std::process::id() as i32)
    }
}

impl AdapterObserverRegistry for MacOsAdapter {
    fn attach_observer(&mut self, pid: i32) {
        self.observation.attach_app(pid);
        self.invalidate_app_element(pid);
    }

    fn ensure_observer(&mut self, pid: i32) {
        if self.observation.ensure_app_observed(pid) {
            self.invalidate_app_element(pid);
        }
    }

    fn detach_observer(&mut self, pid: i32) {
        self.observation.detach_app(pid);
    }

    fn observed_pids(&self) -> Vec<i32> {
        self.observation.observed_pids()
    }

    fn refresh_aged_observers(&mut self, older_than: Duration) {
        self.refresh_aged_observers_with(|| self.observation.refresh_aged(older_than));
    }
}

#[cfg(test)]
#[path = "tests/adapter_macos.rs"]
mod tests;

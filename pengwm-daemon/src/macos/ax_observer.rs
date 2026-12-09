use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::ptr;
use std::time::{Duration, Instant};

use accessibility_sys::*;
use core_foundation_sys::base::CFEqual;
use core_foundation_sys::runloop::{
    kCFRunLoopCommonModes, CFRunLoopAddSource, CFRunLoopGetCurrent, CFRunLoopRemoveSource,
};
use core_foundation_sys::string::CFStringRef;

use crate::adapter::WindowClass;
use crate::event_loop::DaemonEvent;
use crate::macos::ax_element;
use crate::macos::cf::{self, CFPtr, CFRef};
use crate::macos::cg_window_level;

use pengwm_core::tree::WindowId;

/// Uniform app-level AX notifications enrolled for every observed app.
/// Tracked per-notification with `AddNotificationOutcome` so a single
/// transient launch-time failure (e.g. `kAXErrorCannotComplete`) never
/// discards the observer and retries cleanly on `ensure_app_observed`.
pub(crate) const APP_NOTIFICATIONS: [&str; 5] = [
    kAXWindowCreatedNotification,
    kAXFocusedWindowChangedNotification,
    kAXMainWindowChangedNotification,
    kAXApplicationHiddenNotification,
    kAXApplicationShownNotification,
];

/// Uniform per-window AX notifications enrolled for every observed window
/// across all discovery, creation, refresh, and observer-renewal paths.
pub(crate) const WINDOW_NOTIFICATIONS: [&str; 4] = [
    kAXUIElementDestroyedNotification,
    kAXWindowMovedNotification,
    kAXWindowMiniaturizedNotification,
    kAXWindowDeminiaturizedNotification,
];

/// Classification of an `AXObserverAddNotification` result for dedupe policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AddNotificationOutcome {
    /// Registered now or already registered; do not retry on future polls.
    Settled,
    /// Target window/element does not support this notification; record so
    /// future polls do not repeat the failing RPC.
    Unsupported,
    /// Transient or element/observer state failure; leave unsettled so the
    /// next poll retries.
    Retryable(i32),
}

impl AddNotificationOutcome {
    pub(crate) fn from_ax_error(err: AXError) -> Self {
        #[allow(non_upper_case_globals)]
        match err {
            kAXErrorSuccess | kAXErrorNotificationAlreadyRegistered => Self::Settled,
            kAXErrorNotificationUnsupported
            | kAXErrorNotImplemented
            | kAXErrorActionUnsupported
            | kAXErrorAttributeUnsupported => Self::Unsupported,
            other => Self::Retryable(other),
        }
    }

    fn is_terminal(self) -> bool {
        matches!(self, Self::Settled | Self::Unsupported)
    }
}

/// FFI seam behind `WindowObservation`: owns observer creation/teardown,
/// per-window notification registration, and element identity comparison so
/// the observation lifecycle policy runs in-process across real and fake
/// backends.
pub(crate) trait AxObserverBackend {
    type Observer: Clone;
    type Element: Clone;

    fn create_observer(&self, pid: i32, refcon: *mut c_void) -> Option<Self::Observer>;
    fn destroy_observer(&self, observer: Self::Observer);
    fn add_app_notification(
        &self,
        observer: &Self::Observer,
        notification: &'static str,
        refcon: *mut c_void,
    ) -> AddNotificationOutcome;
    fn add_window_notification(
        &self,
        observer: &Self::Observer,
        element: &Self::Element,
        notification: &'static str,
        refcon: *mut c_void,
    ) -> AddNotificationOutcome;
    fn elements_equal(&self, a: &Self::Element, b: &Self::Element) -> bool;
}

#[derive(Clone)]
pub(crate) struct MacOsObserver {
    observer: CFRef<AXObserverRef>,
    /// Held for its lifetime: keeps the app element alive for as long as the
    /// observer lives and serves app-level notification enrollment/retries.
    app: CFRef<AXUIElementRef>,
}

pub(crate) struct MacOsObserverBackend;

impl AxObserverBackend for MacOsObserverBackend {
    type Observer = MacOsObserver;
    type Element = CFRef<AXUIElementRef>;

    fn create_observer(&self, pid: i32, _refcon: *mut c_void) -> Option<Self::Observer> {
        let app = unsafe { ax_element::create_app_element(pid) };
        let Some(app) = app else {
            log::warn!("AXUIElementCreateApplication returned null for pid {}", pid);
            return None;
        };

        let mut observer: AXObserverRef = ptr::null_mut();
        let err = unsafe { AXObserverCreate(pid, observer_callback, &mut observer) };
        if err != kAXErrorSuccess || observer.is_null() {
            log::warn!(
                "AXObserverCreate failed for pid {}: {}",
                pid,
                error_string(err)
            );
            return None;
        }
        let observer = unsafe { CFRef::from_create(observer) }.expect("non-null checked above");

        let run_loop_source = unsafe { AXObserverGetRunLoopSource(observer.ptr()) };
        if run_loop_source.is_null() {
            log::warn!("AXObserverGetRunLoopSource returned null for pid {}", pid);
            return None;
        }

        unsafe {
            let run_loop = CFRunLoopGetCurrent();
            CFRunLoopAddSource(run_loop, run_loop_source, kCFRunLoopCommonModes);
        }

        Some(MacOsObserver { observer, app })
    }

    fn destroy_observer(&self, observer: Self::Observer) {
        let run_loop = unsafe { CFRunLoopGetCurrent() };
        let run_loop_source = unsafe { AXObserverGetRunLoopSource(observer.observer.ptr()) };
        if !run_loop_source.is_null() {
            unsafe {
                CFRunLoopRemoveSource(run_loop, run_loop_source, kCFRunLoopCommonModes);
            }
        }
        drop(observer);
    }

    fn add_app_notification(
        &self,
        observer: &Self::Observer,
        notification: &'static str,
        refcon: *mut c_void,
    ) -> AddNotificationOutcome {
        let name = cf::intern(notification);
        let err = unsafe {
            AXObserverAddNotification(observer.observer.ptr(), observer.app.ptr(), name, refcon)
        };
        AddNotificationOutcome::from_ax_error(err)
    }

    fn add_window_notification(
        &self,
        observer: &Self::Observer,
        element: &Self::Element,
        notification: &'static str,
        refcon: *mut c_void,
    ) -> AddNotificationOutcome {
        let name = cf::intern(notification);
        let err = unsafe {
            AXObserverAddNotification(observer.observer.ptr(), element.ptr(), name, refcon)
        };
        AddNotificationOutcome::from_ax_error(err)
    }

    fn elements_equal(&self, a: &Self::Element, b: &Self::Element) -> bool {
        unsafe { CFEqual(a.ptr().as_cf_type(), b.ptr().as_cf_type()) != 0 }
    }
}

struct RegisteredObserver<O> {
    observer: O,
    attached_at: Instant,
    app_registered: HashSet<&'static str>,
    registered: HashSet<(WindowId, &'static str)>,
    generation: u64,
}

struct CachedElement<E> {
    element: E,
    pid: i32,
    class: WindowClass,
    /// Set when `attach_app_at` replaces an existing observer (wake resync),
    /// so the next `observe_window` poll replaces the stale pre-sleep ref
    /// while preserving `class`.
    stale: bool,
}

struct ObservationState<B: AxObserverBackend> {
    observers: HashMap<i32, RegisteredObserver<B::Observer>>,
    elements: HashMap<WindowId, CachedElement<B::Element>>,
    next_generation: u64,
}

fn clear_window_registrations(
    registered: &mut HashSet<(WindowId, &'static str)>,
    window_id: WindowId,
) {
    for notif in WINDOW_NOTIFICATIONS {
        registered.remove(&(window_id, notif));
    }
}

/// Heap-pinned observation core shared between the `AXObserver` callback and
/// `MacOsAdapter` via `WindowObservation`. Never hold a `RefCell` borrow across
/// `backend` FFI calls or `event_callback` invocations.
pub(crate) struct ObservationCore<B: AxObserverBackend> {
    backend: B,
    state: RefCell<ObservationState<B>>,
    event_callback: Box<dyn Fn(DaemonEvent) + Send>,
}

impl<B: AxObserverBackend> ObservationCore<B> {
    /// Allocate on the heap so `refcon` pointers handed to AX remain valid
    /// regardless of where the owning `WindowObservation` moves.
    pub(crate) fn new(backend: B, event_callback: Box<dyn Fn(DaemonEvent) + Send>) -> Box<Self> {
        Box::new(Self {
            backend,
            state: RefCell::new(ObservationState {
                observers: HashMap::new(),
                elements: HashMap::new(),
                next_generation: 1,
            }),
            event_callback,
        })
    }

    fn refcon(&self) -> *mut c_void {
        self as *const Self as *mut c_void
    }

    pub(crate) fn emit(&self, event: DaemonEvent) {
        (self.event_callback)(event);
    }

    pub(crate) fn attach_app(&self, pid: i32) {
        self.attach_app_at(pid, Instant::now());
    }

    /// Build a replacement observer first, then swap it in, destroy the old
    /// one, and enroll app-level notifications. Does not re-enroll pre-existing
    /// cached elements: wake resync calls `attach_app` while cached refs are
    /// stale, then immediately polls.
    pub(crate) fn attach_app_at(&self, pid: i32, now: Instant) {
        let Some(new_obs) = self.backend.create_observer(pid, self.refcon()) else {
            return;
        };
        let old_obs = {
            let mut state = self.state.borrow_mut();
            let generation = state.next_generation;
            state.next_generation += 1;
            let old_obs = state.observers.insert(
                pid,
                RegisteredObserver {
                    observer: new_obs,
                    attached_at: now,
                    app_registered: HashSet::new(),
                    registered: HashSet::new(),
                    generation,
                },
            );
            if old_obs.is_some() {
                for entry in state.elements.values_mut() {
                    if entry.pid == pid {
                        entry.stale = true;
                    }
                }
            }
            old_obs
        };
        if let Some(old) = old_obs {
            self.backend.destroy_observer(old.observer);
            log::info!("Detached AXObserver for pid {}", pid);
        }
        self.enroll_app_notifications(pid);
    }

    /// Idempotent self-healing observer attach: if `pid` already has an
    /// observer, retries only any unsettled app-level notifications (zero AX
    /// calls once all 5 are settled); if `pid` has no observer yet (e.g. a
    /// launch-time `AXObserverCreate` failure or startup race), attaches a new
    /// observer and enrolls both app-level and cached-window notifications.
    /// Returns `true` when a new observer was attached.
    pub(crate) fn ensure_app_observed(&self, pid: i32) -> bool {
        self.ensure_app_observed_at(pid, Instant::now())
    }

    pub(crate) fn ensure_app_observed_at(&self, pid: i32, now: Instant) -> bool {
        let already_observed = self.state.borrow().observers.contains_key(&pid);
        if already_observed {
            self.enroll_app_notifications(pid);
            return false;
        }
        self.attach_app_at(pid, now);
        let cached_windows: Vec<(WindowId, B::Element)> = {
            let state = self.state.borrow();
            if !state.observers.contains_key(&pid) {
                return false;
            }
            state
                .elements
                .iter()
                .filter(|(_, entry)| entry.pid == pid && !entry.stale)
                .map(|(&wid, entry)| (wid, entry.element.clone()))
                .collect()
        };
        for (wid, elem) in cached_windows {
            self.enroll_notifications(pid, wid, &elem);
        }
        true
    }

    pub(crate) fn detach_app(&self, pid: i32) {
        let old_obs = self.state.borrow_mut().observers.remove(&pid);
        if let Some(old) = old_obs {
            self.backend.destroy_observer(old.observer);
            log::info!("Detached AXObserver for pid {}", pid);
        }
    }

    /// Every pid with an attached observer (polled by the 2 s listing sweep;
    /// dead-pid sweeps use `OsAdapter::cached_pids()` to include non-observed
    /// cached resources too).
    pub(crate) fn observed_pids(&self) -> Vec<i32> {
        self.state.borrow().observers.keys().copied().collect()
    }

    pub(crate) fn refresh_aged(&self, older_than: Duration) -> Vec<i32> {
        self.refresh_aged_at(Instant::now(), older_than)
    }

    /// Replace observers attached at least `older_than` ago, keeping the old
    /// observer intact on rebuild failure and immediately re-enrolling all
    /// cached windows for `pid` on the fresh observer. Returns the pids whose
    /// observers were replaced.
    pub(crate) fn refresh_aged_at(&self, now: Instant, older_than: Duration) -> Vec<i32> {
        let aged: Vec<i32> = {
            let state = self.state.borrow();
            state
                .observers
                .iter()
                .filter(|(_, obs)| now.saturating_duration_since(obs.attached_at) >= older_than)
                .map(|(&pid, _)| pid)
                .collect()
        };

        let mut refreshed = Vec::new();
        for pid in aged {
            log::info!(
                "Refreshing observer for pid {} (attached >= {:?}, AX record bound)",
                pid,
                older_than
            );
            let Some(new_obs) = self.backend.create_observer(pid, self.refcon()) else {
                continue;
            };
            let (old_obs, cached_windows) = {
                let mut state = self.state.borrow_mut();
                let generation = state.next_generation;
                state.next_generation += 1;
                let old_obs = state.observers.insert(
                    pid,
                    RegisteredObserver {
                        observer: new_obs,
                        attached_at: now,
                        app_registered: HashSet::new(),
                        registered: HashSet::new(),
                        generation,
                    },
                );
                let cached_windows: Vec<(WindowId, B::Element)> = state
                    .elements
                    .iter()
                    .filter(|(_, entry)| entry.pid == pid && !entry.stale)
                    .map(|(&wid, entry)| (wid, entry.element.clone()))
                    .collect();
                (old_obs, cached_windows)
            };
            if let Some(old) = old_obs {
                self.backend.destroy_observer(old.observer);
            }
            self.enroll_app_notifications(pid);
            for (wid, elem) in cached_windows {
                self.enroll_notifications(pid, wid, &elem);
            }
            refreshed.push(pid);
        }
        refreshed
    }

    pub(crate) fn cached_element(&self, window_id: WindowId) -> Option<(B::Element, i32)> {
        self.state
            .borrow()
            .elements
            .get(&window_id)
            .map(|entry| (entry.element.clone(), entry.pid))
    }

    pub(crate) fn cached_class(&self, window_id: WindowId) -> Option<WindowClass> {
        self.state
            .borrow()
            .elements
            .get(&window_id)
            .map(|entry| entry.class)
    }

    pub(crate) fn cached_class_for_pid(
        &self,
        window_id: WindowId,
        pid: i32,
    ) -> Option<WindowClass> {
        self.state
            .borrow()
            .elements
            .get(&window_id)
            .and_then(|entry| (entry.pid == pid).then_some(entry.class))
    }

    pub(crate) fn cached_class_status_for_pid(
        &self,
        window_id: WindowId,
        pid: i32,
    ) -> Option<(WindowClass, bool)> {
        self.state
            .borrow()
            .elements
            .get(&window_id)
            .and_then(|entry| (entry.pid == pid).then_some((entry.class, entry.stale)))
    }

    pub(crate) fn window_ids_for_pid(&self, pid: i32) -> Vec<WindowId> {
        self.state
            .borrow()
            .elements
            .iter()
            .filter_map(|(&wid, entry)| (entry.pid == pid).then_some(wid))
            .collect()
    }

    pub(crate) fn find_window_id_by_element(&self, element: &B::Element) -> Option<WindowId> {
        let snapshot: Vec<(WindowId, B::Element)> = {
            let state = self.state.borrow();
            state
                .elements
                .iter()
                .map(|(&wid, entry)| (wid, entry.element.clone()))
                .collect()
        };
        for (wid, cached_elem) in snapshot {
            if self.backend.elements_equal(&cached_elem, element) {
                return Some(wid);
            }
        }
        None
    }

    /// Cache/update `(element, pid, class)` (preserving existing non-stale
    /// element and class for the same pid, clearing prior pid records if pid
    /// changed) and enroll any unsettled notifications among
    /// `WINDOW_NOTIFICATIONS` without redundant cloning when settled.
    pub(crate) fn observe_window(
        &self,
        window_id: WindowId,
        element: B::Element,
        pid: i32,
        class: WindowClass,
    ) {
        let enroll_elem: Option<B::Element> = {
            let mut state = self.state.borrow_mut();
            enum Action {
                KeepExisting,
                RefreshStale(WindowClass),
                Insert(WindowClass),
            }
            let action = match state.elements.get(&window_id) {
                Some(entry) if entry.pid == pid && !entry.stale => Action::KeepExisting,
                Some(entry) if entry.pid == pid => Action::RefreshStale(entry.class),
                Some(_) => {
                    clear_records_for_window(&mut state, window_id, Some(pid));
                    Action::Insert(class)
                }
                None => Action::Insert(class),
            };
            match action {
                Action::KeepExisting => {
                    let all_settled = state.observers.get(&pid).is_none_or(|obs| {
                        WINDOW_NOTIFICATIONS
                            .iter()
                            .all(|&notif| obs.registered.contains(&(window_id, notif)))
                    });
                    if all_settled {
                        None
                    } else {
                        state.elements.get(&window_id).map(|e| e.element.clone())
                    }
                }
                Action::RefreshStale(effective_class) => {
                    if let Some(obs) = state.observers.get_mut(&pid) {
                        clear_window_registrations(&mut obs.registered, window_id);
                    }
                    state.elements.insert(
                        window_id,
                        CachedElement {
                            element: element.clone(),
                            pid,
                            class: effective_class,
                            stale: false,
                        },
                    );
                    Some(element)
                }
                Action::Insert(effective_class) => {
                    state.elements.insert(
                        window_id,
                        CachedElement {
                            element: element.clone(),
                            pid,
                            class: effective_class,
                            stale: false,
                        },
                    );
                    Some(element)
                }
            }
        };
        if let Some(elem) = enroll_elem {
            self.enroll_notifications(pid, window_id, &elem);
        }
    }

    /// Cache a newly created window element, clearing any prior registration
    /// records for `window_id`, and enroll all 4 notifications.
    pub(crate) fn observe_fresh_window(
        &self,
        window_id: WindowId,
        element: B::Element,
        pid: i32,
        class: WindowClass,
    ) {
        {
            let mut state = self.state.borrow_mut();
            clear_records_for_window(&mut state, window_id, Some(pid));
            state.elements.insert(
                window_id,
                CachedElement {
                    element: element.clone(),
                    pid,
                    class,
                    stale: false,
                },
            );
        }
        self.enroll_notifications(pid, window_id, &element);
    }

    /// Handle a `kAXWindowCreatedNotification` element: cache + enroll all 4
    /// notifications, then emit `DaemonEvent::WindowCreated` with no borrow held.
    pub(crate) fn on_window_created_element(
        &self,
        window_id: WindowId,
        element: B::Element,
        pid: i32,
        class: WindowClass,
    ) {
        self.observe_fresh_window(window_id, element, pid, class);
        self.emit(DaemonEvent::WindowCreated(window_id, pid));
    }

    /// Replace a stale cached element while preserving its first-classification-wins
    /// `WindowClass` (calling `fallback_class` only when absent), clearing old
    /// registration records and enrolling all 4 notifications on the new element.
    pub(crate) fn replace_window_element<F>(
        &self,
        window_id: WindowId,
        pid: i32,
        element: B::Element,
        fallback_class: F,
    ) -> WindowClass
    where
        F: FnOnce() -> WindowClass,
    {
        let existing_class = self
            .state
            .borrow()
            .elements
            .get(&window_id)
            .map(|entry| entry.class);
        let class = existing_class.unwrap_or_else(fallback_class);
        {
            let mut state = self.state.borrow_mut();
            clear_records_for_window(&mut state, window_id, Some(pid));
            state.elements.insert(
                window_id,
                CachedElement {
                    element: element.clone(),
                    pid,
                    class,
                    stale: false,
                },
            );
        }
        self.enroll_notifications(pid, window_id, &element);
        class
    }

    /// Atomically remove `window_id` from the element cache and clear its
    /// dedupe records without issuing `AXObserverRemoveNotification` (ADR-0010).
    pub(crate) fn retire_window(&self, window_id: WindowId) {
        let mut state = self.state.borrow_mut();
        clear_records_for_window(&mut state, window_id, None);
    }

    /// Release all cached elements for `pid` and clear its observer's
    /// registration records, returning the eviction count.
    pub(crate) fn retire_pid(&self, pid: i32) -> usize {
        let mut state = self.state.borrow_mut();
        let mut evicted = 0usize;
        state.elements.retain(|_, entry| {
            if entry.pid == pid {
                evicted += 1;
                false
            } else {
                true
            }
        });
        if let Some(obs) = state.observers.get_mut(&pid) {
            obs.registered.clear();
        }
        evicted
    }

    /// Evict every untracked cached element and clear its observer registration
    /// records, returning the eviction count. `is_tracked` must not re-enter
    /// observation state.
    pub(crate) fn prune_untracked(&self, is_tracked: &dyn Fn(WindowId) -> bool) -> usize {
        let mut state = self.state.borrow_mut();
        let ObservationState {
            elements,
            observers,
            ..
        } = &mut *state;
        let mut evicted = 0;
        elements.retain(|&wid, entry| {
            if is_tracked(wid) {
                true
            } else {
                if let Some(obs) = observers.get_mut(&entry.pid) {
                    clear_window_registrations(&mut obs.registered, wid);
                }
                evicted += 1;
                false
            }
        });
        evicted
    }

    fn enroll_app_notifications(&self, pid: i32) {
        let (observer, generation, pending): (B::Observer, u64, Vec<&'static str>) = {
            let state = self.state.borrow();
            let Some(obs) = state.observers.get(&pid) else {
                return;
            };
            let pending: Vec<&'static str> = APP_NOTIFICATIONS
                .iter()
                .copied()
                .filter(|&notif| !obs.app_registered.contains(notif))
                .collect();
            if pending.is_empty() {
                return;
            }
            (obs.observer.clone(), obs.generation, pending)
        };

        let refcon = self.refcon();
        let mut terminal = Vec::new();
        for notif in pending {
            let outcome = self.backend.add_app_notification(&observer, notif, refcon);
            if outcome.is_terminal() {
                terminal.push(notif);
            } else if let AddNotificationOutcome::Retryable(err) = outcome {
                if notif == kAXWindowCreatedNotification
                    || notif == kAXFocusedWindowChangedNotification
                {
                    log::warn!(
                        "AXObserverAddNotification retryable failure for pid {} notif {}: {}",
                        pid,
                        notif,
                        error_string(err)
                    );
                } else {
                    log::debug!(
                        "AXObserverAddNotification retryable skip for pid {} notif {}: {}",
                        pid,
                        notif,
                        error_string(err)
                    );
                }
            }
        }

        if !terminal.is_empty() {
            let mut state = self.state.borrow_mut();
            if let Some(obs) = state.observers.get_mut(&pid) {
                if obs.generation == generation {
                    for notif in terminal {
                        obs.app_registered.insert(notif);
                    }
                }
            }
        }
    }

    fn enroll_notifications(&self, pid: i32, window_id: WindowId, element: &B::Element) {
        let (observer, generation, pending): (B::Observer, u64, Vec<&'static str>) = {
            let state = self.state.borrow();
            let Some(obs) = state.observers.get(&pid) else {
                return;
            };
            let pending: Vec<&'static str> = WINDOW_NOTIFICATIONS
                .iter()
                .copied()
                .filter(|&notif| !obs.registered.contains(&(window_id, notif)))
                .collect();
            if pending.is_empty() {
                return;
            }
            (obs.observer.clone(), obs.generation, pending)
        };

        let refcon = self.refcon();
        let mut terminal = Vec::new();
        let mut invalid_element = false;
        for notif in pending {
            let outcome = self
                .backend
                .add_window_notification(&observer, element, notif, refcon);
            if outcome.is_terminal() {
                terminal.push(notif);
            } else if let AddNotificationOutcome::Retryable(err) = outcome {
                if err == kAXErrorInvalidUIElement || err == kAXErrorInvalidUIElementObserver {
                    invalid_element = true;
                }
                if notif == kAXUIElementDestroyedNotification {
                    log::warn!(
                        "register {} failed for pid {} window {}: {}",
                        notif,
                        pid,
                        window_id,
                        error_string(err)
                    );
                } else {
                    log::debug!(
                        "register {} skipped for pid {} window {}: {}",
                        notif,
                        pid,
                        window_id,
                        error_string(err)
                    );
                }
            }
        }

        if !terminal.is_empty() || invalid_element {
            let mut state = self.state.borrow_mut();
            if !terminal.is_empty() {
                if let Some(obs) = state.observers.get_mut(&pid) {
                    if obs.generation == generation {
                        for notif in terminal {
                            obs.registered.insert((window_id, notif));
                        }
                    }
                }
            }
            if invalid_element {
                if let Some(entry) = state.elements.get_mut(&window_id) {
                    if entry.pid == pid {
                        entry.stale = true;
                    }
                }
            }
        }
    }
}

fn clear_records_for_window<B: AxObserverBackend>(
    state: &mut ObservationState<B>,
    window_id: WindowId,
    target_pid: Option<i32>,
) {
    if let Some(entry) = state.elements.remove(&window_id) {
        if let Some(old_obs) = state.observers.get_mut(&entry.pid) {
            clear_window_registrations(&mut old_obs.registered, window_id);
        }
    } else {
        for obs in state.observers.values_mut() {
            clear_window_registrations(&mut obs.registered, window_id);
        }
    }
    if let Some(pid) = target_pid {
        if let Some(obs) = state.observers.get_mut(&pid) {
            clear_window_registrations(&mut obs.registered, window_id);
        }
    }
}

impl<B: AxObserverBackend> Drop for ObservationCore<B> {
    fn drop(&mut self) {
        let state = self.state.get_mut();
        state.elements.clear();
        let observers: Vec<_> = state.observers.drain().map(|(_, obs)| obs).collect();
        for obs in observers {
            self.backend.destroy_observer(obs.observer);
        }
    }
}

/// Unified macOS Accessibility observation owner: per-app `AXObserver`s,
/// uniform per-window notification enrollment/dedupe, cached window elements,
/// atomic retirement without `AXObserverRemoveNotification` (ADR-0010), and
/// age-bounded observer renewal.
pub struct WindowObservation {
    core: Box<ObservationCore<MacOsObserverBackend>>,
}

impl WindowObservation {
    pub fn new(event_callback: Box<dyn Fn(DaemonEvent) + Send>) -> Self {
        Self {
            core: ObservationCore::new(MacOsObserverBackend, event_callback),
        }
    }

    pub fn attach_app(&self, pid: i32) {
        self.core.attach_app(pid);
    }

    pub fn ensure_app_observed(&self, pid: i32) -> bool {
        self.core.ensure_app_observed(pid)
    }

    pub fn detach_app(&self, pid: i32) {
        self.core.detach_app(pid);
    }

    pub fn observed_pids(&self) -> Vec<i32> {
        self.core.observed_pids()
    }

    pub fn refresh_aged(&self, older_than: Duration) -> Vec<i32> {
        self.core.refresh_aged(older_than)
    }

    pub(crate) fn cached_element(
        &self,
        window_id: WindowId,
    ) -> Option<(CFRef<AXUIElementRef>, i32)> {
        self.core.cached_element(window_id)
    }

    pub(crate) fn cached_class(&self, window_id: WindowId) -> Option<WindowClass> {
        self.core.cached_class(window_id)
    }

    pub(crate) fn cached_class_for_pid(
        &self,
        window_id: WindowId,
        pid: i32,
    ) -> Option<WindowClass> {
        self.core.cached_class_for_pid(window_id, pid)
    }

    pub(crate) fn cached_class_status_for_pid(
        &self,
        window_id: WindowId,
        pid: i32,
    ) -> Option<(WindowClass, bool)> {
        self.core.cached_class_status_for_pid(window_id, pid)
    }

    pub(crate) fn observe_window(
        &self,
        window_id: WindowId,
        element: CFRef<AXUIElementRef>,
        pid: i32,
        class: WindowClass,
    ) {
        self.core.observe_window(window_id, element, pid, class);
    }

    pub(crate) fn replace_window_element<F>(
        &self,
        window_id: WindowId,
        pid: i32,
        element: CFRef<AXUIElementRef>,
        fallback_class: F,
    ) -> WindowClass
    where
        F: FnOnce() -> WindowClass,
    {
        self.core
            .replace_window_element(window_id, pid, element, fallback_class)
    }

    pub(crate) fn retire_window(&self, window_id: WindowId) {
        self.core.retire_window(window_id);
    }

    pub(crate) fn retire_pid(&self, pid: i32) -> usize {
        self.core.retire_pid(pid)
    }

    pub(crate) fn prune_untracked(&self, is_tracked: &dyn Fn(WindowId) -> bool) -> usize {
        self.core.prune_untracked(is_tracked)
    }
}

impl ObservationCore<MacOsObserverBackend> {
    fn observer_app_element(&self, pid: i32) -> Option<CFRef<AXUIElementRef>> {
        self.state
            .borrow()
            .observers
            .get(&pid)
            .map(|obs| obs.observer.app.clone())
    }
}

unsafe extern "C" fn observer_callback(
    _observer: AXObserverRef,
    element: AXUIElementRef,
    notification: CFStringRef,
    refcon: *mut c_void,
) {
    let core = &*(refcon as *const ObservationCore<MacOsObserverBackend>);

    if notification.is_null() {
        return;
    }

    let mut pid: i32 = 0;
    AXUIElementGetPid(element, &mut pid);

    // Handle kAXUIElementDestroyedNotification early — the element is dead
    // so ax_window_id_from_element may fail. Fall back to cache lookup by
    // element pointer.
    #[allow(non_upper_case_globals)]
    if cf::cf_string_eq_interned(notification, kAXUIElementDestroyedNotification) {
        let window_id = match ax_element::ax_window_id_from_element(element) {
            Some(id) => id,
            None => match CFRef::from_get(element)
                .and_then(|owned| core.find_window_id_by_element(&owned))
            {
                Some(id) => id,
                None => {
                    log::warn!("WindowDestroyed: unknown element, probing pid {}", pid);
                    core.emit(DaemonEvent::UnknownWindowDestroyed(pid));
                    return;
                }
            },
        };
        log::debug!("WindowDestroyed: {}", window_id);
        core.retire_window(window_id);
        core.emit(DaemonEvent::WindowDestroyed(window_id));
        return;
    }

    // App-level hide/show (Cmd-H) fires on the application element, not a
    // window — there is no window id to extract.
    #[allow(non_upper_case_globals)]
    let app_hidden = cf::cf_string_eq_interned(notification, kAXApplicationHiddenNotification);
    #[allow(non_upper_case_globals)]
    if app_hidden || cf::cf_string_eq_interned(notification, kAXApplicationShownNotification) {
        log::debug!(
            "{} for pid {}",
            if app_hidden { "AppHidden" } else { "AppShown" },
            pid
        );
        for window_id in core.window_ids_for_pid(pid) {
            core.emit(if app_hidden {
                DaemonEvent::WindowHidden(window_id)
            } else {
                DaemonEvent::WindowShown(window_id)
            });
        }
        return;
    }

    // Focused/main window change notifications can fire with a non-window
    // element (or an element whose `_AXUIElementGetWindow` fails). Fall back
    // to reading the app's focused/main window before giving up.
    #[allow(non_upper_case_globals)]
    let is_focused_notif =
        cf::cf_string_eq_interned(notification, kAXFocusedWindowChangedNotification);
    #[allow(non_upper_case_globals)]
    let is_main_notif = cf::cf_string_eq_interned(notification, kAXMainWindowChangedNotification);
    if is_focused_notif || is_main_notif {
        if is_main_notif && ax_element::frontmost_pid() != Some(pid) {
            log::debug!("AXMainWindowChanged ignored for background app pid={}", pid);
            return;
        }
        let window_id = ax_element::ax_window_id_from_element(element).or_else(|| {
            if pid > 0 {
                if let Some(app) = core.observer_app_element(pid) {
                    ax_element::focused_window_for_app_element(app.ptr())
                } else {
                    ax_element::focused_window_for_pid(pid)
                }
            } else {
                None
            }
        });
        if let Some(window_id) = window_id {
            log::debug!("WindowFocused: {} (pid={})", window_id, pid);
            core.emit(DaemonEvent::WindowFocused(window_id));
        } else {
            log::debug!(
                "AX focus callback could not resolve window ID for pid {}",
                pid
            );
        }
        return;
    }

    let window_id = match ax_element::ax_window_id_from_element(element) {
        Some(id) => id,
        None => {
            log::debug!("AX callback could not extract window ID (likely app-level event)");
            return;
        }
    };

    #[allow(non_upper_case_globals)]
    if cf::cf_string_eq_interned(notification, kAXWindowCreatedNotification) {
        let classified = ax_element::classify(element);
        let class = if classified.is_manageable() {
            WindowClass::apply_level_gate(classified, cg_window_level::window_level(window_id))
        } else {
            classified
        };
        if !class.is_manageable() {
            log::debug!(
                "WindowCreated SKIPPED (class {:?}): {} pid={}",
                class,
                window_id,
                pid
            );
            return;
        }
        log::debug!("WindowCreated: {} pid={} class={:?}", window_id, pid, class);
        if let Some(owned) = CFRef::from_get(element) {
            ax_element::apply_messaging_timeout(owned.ptr());
            core.on_window_created_element(window_id, owned, pid, class);
        } else {
            core.emit(DaemonEvent::WindowCreated(window_id, pid));
        }
    } else if cf::cf_string_eq_interned(notification, kAXWindowMovedNotification) {
        if let Some(rect) = unsafe { ax_element::get_window_rect(element) } {
            core.emit(DaemonEvent::WindowMoved(window_id, rect));
        }
    } else if cf::cf_string_eq_interned(notification, kAXWindowMiniaturizedNotification) {
        log::debug!("WindowHidden (miniaturized): {}", window_id);
        core.emit(DaemonEvent::WindowHidden(window_id));
    } else if cf::cf_string_eq_interned(notification, kAXWindowDeminiaturizedNotification) {
        log::debug!("WindowShown (deminiaturized): {}", window_id);
        core.emit(DaemonEvent::WindowShown(window_id));
    }
}

#[cfg(test)]
#[path = "tests/ax_observer.rs"]
mod tests;

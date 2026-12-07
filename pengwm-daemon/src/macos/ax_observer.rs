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

type CachedElement<E> = (E, i32, WindowClass);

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
            state.observers.insert(
                pid,
                RegisteredObserver {
                    observer: new_obs,
                    attached_at: now,
                    app_registered: HashSet::new(),
                    registered: HashSet::new(),
                    generation,
                },
            )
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
    pub(crate) fn ensure_app_observed(&self, pid: i32) {
        self.ensure_app_observed_at(pid, Instant::now());
    }

    pub(crate) fn ensure_app_observed_at(&self, pid: i32, now: Instant) {
        let already_observed = self.state.borrow().observers.contains_key(&pid);
        if already_observed {
            self.enroll_app_notifications(pid);
            return;
        }
        self.attach_app_at(pid, now);
        let cached_windows: Vec<(WindowId, B::Element)> = {
            let state = self.state.borrow();
            if !state.observers.contains_key(&pid) {
                return;
            }
            state
                .elements
                .iter()
                .filter(|(_, (_, p, _))| *p == pid)
                .map(|(&wid, (elem, _, _))| (wid, elem.clone()))
                .collect()
        };
        for (wid, elem) in cached_windows {
            self.enroll_notifications(pid, wid, &elem);
        }
    }

    pub(crate) fn detach_app(&self, pid: i32) {
        let old_obs = self.state.borrow_mut().observers.remove(&pid);
        if let Some(old) = old_obs {
            self.backend.destroy_observer(old.observer);
            log::info!("Detached AXObserver for pid {}", pid);
        }
    }

    /// Every pid with an attached observer — the dead-pid sweep's suspect set.
    pub(crate) fn observed_pids(&self) -> Vec<i32> {
        self.state.borrow().observers.keys().copied().collect()
    }

    pub(crate) fn refresh_aged(&self, older_than: Duration) {
        self.refresh_aged_at(Instant::now(), older_than);
    }

    /// Replace observers attached at least `older_than` ago, keeping the old
    /// observer intact on rebuild failure and immediately re-enrolling all
    /// cached windows for `pid` on the fresh observer.
    pub(crate) fn refresh_aged_at(&self, now: Instant, older_than: Duration) {
        let aged: Vec<i32> = {
            let state = self.state.borrow();
            state
                .observers
                .iter()
                .filter(|(_, obs)| now.saturating_duration_since(obs.attached_at) >= older_than)
                .map(|(&pid, _)| pid)
                .collect()
        };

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
                    .filter(|(_, (_, p, _))| *p == pid)
                    .map(|(&wid, (elem, _, _))| (wid, elem.clone()))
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
        }
    }

    pub(crate) fn cached_element(&self, window_id: WindowId) -> Option<(B::Element, i32)> {
        self.state
            .borrow()
            .elements
            .get(&window_id)
            .map(|(elem, pid, _)| (elem.clone(), *pid))
    }

    pub(crate) fn cached_class(&self, window_id: WindowId) -> Option<WindowClass> {
        self.state
            .borrow()
            .elements
            .get(&window_id)
            .map(|(_, _, class)| *class)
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
            .and_then(|(_, cached_pid, class)| (*cached_pid == pid).then_some(*class))
    }

    pub(crate) fn window_ids_for_pid(&self, pid: i32) -> Vec<WindowId> {
        self.state
            .borrow()
            .elements
            .iter()
            .filter_map(|(&wid, &(_, p, _))| if p == pid { Some(wid) } else { None })
            .collect()
    }

    pub(crate) fn find_window_id_by_element(&self, element: &B::Element) -> Option<WindowId> {
        let snapshot: Vec<(WindowId, B::Element)> = {
            let state = self.state.borrow();
            state
                .elements
                .iter()
                .map(|(&wid, (cached_elem, _, _))| (wid, cached_elem.clone()))
                .collect()
        };
        for (wid, cached_elem) in snapshot {
            if self.backend.elements_equal(&cached_elem, element) {
                return Some(wid);
            }
        }
        None
    }

    /// Cache/update `(element, pid, class)` (preserving existing class for the
    /// same pid and clearing prior pid records if pid changed) and enroll any
    /// unsettled notifications among `WINDOW_NOTIFICATIONS`.
    pub(crate) fn observe_window(
        &self,
        window_id: WindowId,
        element: B::Element,
        pid: i32,
        class: WindowClass,
    ) {
        {
            let mut state = self.state.borrow_mut();
            let effective_class = match state.elements.get(&window_id) {
                Some((_, old_pid, old_class)) if *old_pid == pid => *old_class,
                Some(_) => {
                    clear_records_for_window(&mut state, window_id, Some(pid));
                    class
                }
                None => class,
            };
            state
                .elements
                .insert(window_id, (element.clone(), pid, effective_class));
        }
        self.enroll_notifications(pid, window_id, &element);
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
            state
                .elements
                .insert(window_id, (element.clone(), pid, class));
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
            .map(|(_, _, c)| *c);
        let class = existing_class.unwrap_or_else(fallback_class);
        {
            let mut state = self.state.borrow_mut();
            clear_records_for_window(&mut state, window_id, Some(pid));
            state
                .elements
                .insert(window_id, (element.clone(), pid, class));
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
        state.elements.retain(|_, (_, p, _)| {
            if *p == pid {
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

    /// Evict every cached element not in `keep` and clear its registration
    /// records from its observer, returning the eviction count.
    pub(crate) fn prune_untracked(&self, keep: &HashSet<WindowId>) -> usize {
        let mut state = self.state.borrow_mut();
        let mut evicted: Vec<(WindowId, i32)> = Vec::new();
        state.elements.retain(|&wid, (_, pid, _)| {
            if keep.contains(&wid) {
                true
            } else {
                evicted.push((wid, *pid));
                false
            }
        });
        let count = evicted.len();
        for (wid, pid) in evicted {
            if let Some(obs) = state.observers.get_mut(&pid) {
                clear_window_registrations(&mut obs.registered, wid);
            }
        }
        count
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
        for notif in pending {
            let outcome = self
                .backend
                .add_window_notification(&observer, element, notif, refcon);
            if outcome.is_terminal() {
                terminal.push(notif);
            } else if let AddNotificationOutcome::Retryable(err) = outcome {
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

        if !terminal.is_empty() {
            let mut state = self.state.borrow_mut();
            if let Some(obs) = state.observers.get_mut(&pid) {
                if obs.generation == generation {
                    for notif in terminal {
                        obs.registered.insert((window_id, notif));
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
    if let Some((_, old_pid, _)) = state.elements.remove(&window_id) {
        if let Some(old_obs) = state.observers.get_mut(&old_pid) {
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

    pub fn ensure_app_observed(&self, pid: i32) {
        self.core.ensure_app_observed(pid);
    }

    pub fn detach_app(&self, pid: i32) {
        self.core.detach_app(pid);
    }

    pub fn observed_pids(&self) -> Vec<i32> {
        self.core.observed_pids()
    }

    pub fn refresh_aged(&self, older_than: Duration) {
        self.core.refresh_aged(older_than);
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

    pub(crate) fn prune_untracked(&self, keep: &HashSet<WindowId>) -> usize {
        self.core.prune_untracked(keep)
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
                ax_element::focused_window_for_pid(pid)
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
        let class = WindowClass::apply_level_gate(
            ax_element::classify(element),
            cg_window_level::window_level(window_id),
        );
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
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct FakeObserver(u64);

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct FakeElement(u64);

    struct FakeBackendState {
        next_observer_id: u64,
        create_results: VecDeque<bool>,
        app_add_results: HashMap<(u64, &'static str), VecDeque<AddNotificationOutcome>>,
        add_results: HashMap<(u64, u64, &'static str), VecDeque<AddNotificationOutcome>>,
        created_observers: Vec<(i32, u64)>,
        destroyed_observers: Vec<u64>,
        app_add_calls: Vec<(u64, &'static str)>,
        add_calls: Vec<(u64, u64, &'static str)>,
    }

    impl FakeBackendState {
        fn new() -> Self {
            Self {
                next_observer_id: 1,
                create_results: VecDeque::new(),
                app_add_results: HashMap::new(),
                add_results: HashMap::new(),
                created_observers: Vec::new(),
                destroyed_observers: Vec::new(),
                app_add_calls: Vec::new(),
                add_calls: Vec::new(),
            }
        }
    }

    #[derive(Clone)]
    struct FakeBackend {
        inner: Rc<RefCell<FakeBackendState>>,
    }

    impl FakeBackend {
        fn new() -> Self {
            Self {
                inner: Rc::new(RefCell::new(FakeBackendState::new())),
            }
        }

        fn state(&self) -> std::cell::Ref<'_, FakeBackendState> {
            self.inner.borrow()
        }

        fn state_mut(&self) -> std::cell::RefMut<'_, FakeBackendState> {
            self.inner.borrow_mut()
        }
    }

    impl AxObserverBackend for FakeBackend {
        type Observer = FakeObserver;
        type Element = FakeElement;

        fn create_observer(&self, pid: i32, _refcon: *mut c_void) -> Option<Self::Observer> {
            let mut st = self.inner.borrow_mut();
            let succeed = st.create_results.pop_front().unwrap_or(true);
            if !succeed {
                return None;
            }
            let id = st.next_observer_id;
            st.next_observer_id += 1;
            st.created_observers.push((pid, id));
            Some(FakeObserver(id))
        }

        fn destroy_observer(&self, observer: Self::Observer) {
            self.inner.borrow_mut().destroyed_observers.push(observer.0);
        }

        fn add_app_notification(
            &self,
            observer: &Self::Observer,
            notification: &'static str,
            _refcon: *mut c_void,
        ) -> AddNotificationOutcome {
            let mut st = self.inner.borrow_mut();
            st.app_add_calls.push((observer.0, notification));
            st.app_add_results
                .get_mut(&(observer.0, notification))
                .and_then(|q| q.pop_front())
                .unwrap_or(AddNotificationOutcome::Settled)
        }

        fn add_window_notification(
            &self,
            observer: &Self::Observer,
            element: &Self::Element,
            notification: &'static str,
            _refcon: *mut c_void,
        ) -> AddNotificationOutcome {
            let mut st = self.inner.borrow_mut();
            st.add_calls.push((observer.0, element.0, notification));
            st.add_results
                .get_mut(&(observer.0, element.0, notification))
                .and_then(|q| q.pop_front())
                .unwrap_or(AddNotificationOutcome::Settled)
        }

        fn elements_equal(&self, a: &Self::Element, b: &Self::Element) -> bool {
            a.0 == b.0
        }
    }

    type EventLog = std::sync::Arc<std::sync::Mutex<Vec<DaemonEvent>>>;

    fn make_test_core() -> (Box<ObservationCore<FakeBackend>>, FakeBackend, EventLog) {
        let backend = FakeBackend::new();
        let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let events_cb = std::sync::Arc::clone(&events);
        let core = ObservationCore::new(
            backend.clone(),
            Box::new(move |ev| {
                events_cb.lock().unwrap().push(ev);
            }),
        );
        (core, backend, events)
    }

    #[test]
    fn observe_window_enrolls_all_four_notifications_and_dedupes_repeats() {
        let (core, backend, _events) = make_test_core();
        core.attach_app(42);

        core.observe_window(100, FakeElement(1), 42, WindowClass::Standard);
        assert_eq!(backend.state().add_calls.len(), 4);
        for notif in WINDOW_NOTIFICATIONS {
            assert!(
                backend.state().add_calls.contains(&(1, 1, notif)),
                "expected notification {notif}"
            );
        }

        // Duplicate observe_window makes zero additional AX calls.
        core.observe_window(100, FakeElement(1), 42, WindowClass::Standard);
        assert_eq!(backend.state().add_calls.len(), 4);
    }

    #[test]
    fn on_window_created_element_followed_by_poll_makes_zero_duplicate_ax_calls() {
        let (core, backend, events) = make_test_core();
        core.attach_app(42);

        core.on_window_created_element(100, FakeElement(10), 42, WindowClass::Standard);
        assert_eq!(backend.state().add_calls.len(), 4);
        assert!(matches!(
            events.lock().unwrap().as_slice(),
            [DaemonEvent::WindowCreated(100, 42)]
        ));

        // Subsequent 2s poll hits the same window: zero duplicate add calls.
        core.observe_window(100, FakeElement(11), 42, WindowClass::Standard);
        assert_eq!(backend.state().add_calls.len(), 4);
        assert_eq!(core.cached_element(100), Some((FakeElement(11), 42)));
    }

    #[test]
    fn retryable_error_retries_whereas_unsupported_stays_settled() {
        let (core, backend, _events) = make_test_core();
        core.attach_app(42);

        backend
            .state_mut()
            .add_results
            .entry((1, 1, kAXWindowMovedNotification))
            .or_default()
            .push_back(AddNotificationOutcome::Retryable(kAXErrorCannotComplete));
        backend
            .state_mut()
            .add_results
            .entry((1, 1, kAXWindowMiniaturizedNotification))
            .or_default()
            .push_back(AddNotificationOutcome::Unsupported);

        core.observe_window(100, FakeElement(1), 42, WindowClass::Standard);
        assert_eq!(backend.state().add_calls.len(), 4);

        // Next poll retries ONLY the retryable Moved notification, never Unsupported.
        core.observe_window(100, FakeElement(1), 42, WindowClass::Standard);
        assert_eq!(backend.state().add_calls.len(), 5);
        assert_eq!(
            backend.state().add_calls[4],
            (1, 1, kAXWindowMovedNotification)
        );

        // Once settled, a third poll makes zero calls.
        core.observe_window(100, FakeElement(1), 42, WindowClass::Standard);
        assert_eq!(backend.state().add_calls.len(), 5);
    }

    #[test]
    fn replace_window_element_preserves_class_clears_dedupe_and_enrolls_all_four() {
        let (core, backend, _events) = make_test_core();
        core.attach_app(42);
        core.observe_window(100, FakeElement(1), 42, WindowClass::Dialog);
        assert_eq!(backend.state().add_calls.len(), 4);

        let fallback_called = Cell::new(false);
        let class = core.replace_window_element(100, 42, FakeElement(2), || {
            fallback_called.set(true);
            WindowClass::Standard
        });

        assert_eq!(class, WindowClass::Dialog, "first-classification-wins");
        assert!(
            !fallback_called.get(),
            "cached class skips fallback closure"
        );
        assert_eq!(core.cached_class(100), Some(WindowClass::Dialog));
        assert_eq!(core.cached_element(100), Some((FakeElement(2), 42)));
        assert_eq!(
            backend.state().add_calls.len(),
            8,
            "fresh element re-enrolls all 4 notifications"
        );
        for notif in WINDOW_NOTIFICATIONS {
            assert!(backend.state().add_calls[4..].contains(&(1, 2, notif)));
        }
    }

    #[test]
    fn retire_window_clears_cache_and_dedupe_so_recycled_id_reenrolls() {
        let (core, backend, _events) = make_test_core();
        core.attach_app(42);
        core.observe_window(100, FakeElement(1), 42, WindowClass::Standard);
        assert_eq!(backend.state().add_calls.len(), 4);

        core.retire_window(100);
        assert!(core.cached_element(100).is_none());
        assert!(core.cached_class(100).is_none());

        // Recycled window ID re-enrolls all 4 notifications cleanly.
        core.observe_window(100, FakeElement(2), 42, WindowClass::Floating);
        assert_eq!(backend.state().add_calls.len(), 8);
        assert_eq!(core.cached_class(100), Some(WindowClass::Floating));
    }

    #[test]
    fn prune_untracked_clears_cache_and_dedupe_for_evicted_only() {
        let (core, backend, _events) = make_test_core();
        core.attach_app(42);
        core.observe_window(100, FakeElement(1), 42, WindowClass::Standard);
        core.observe_window(200, FakeElement(2), 42, WindowClass::Standard);
        assert_eq!(backend.state().add_calls.len(), 8);

        let keep: HashSet<WindowId> = [100].into_iter().collect();
        assert_eq!(core.prune_untracked(&keep), 1);
        assert!(core.cached_element(100).is_some());
        assert!(core.cached_element(200).is_none());

        // Tracked 100 stays deduped (0 calls); pruned 200 re-enrolls all 4.
        core.observe_window(100, FakeElement(1), 42, WindowClass::Standard);
        assert_eq!(backend.state().add_calls.len(), 8);
        core.observe_window(200, FakeElement(3), 42, WindowClass::Standard);
        assert_eq!(backend.state().add_calls.len(), 12);
    }

    #[test]
    fn retire_pid_clears_cached_elements_and_dedupe_for_that_pid_only() {
        let (core, backend, _events) = make_test_core();
        core.attach_app(42);
        core.attach_app(77);
        core.observe_window(100, FakeElement(1), 42, WindowClass::Standard);
        core.observe_window(200, FakeElement(2), 77, WindowClass::Standard);
        assert_eq!(backend.state().add_calls.len(), 8);

        assert_eq!(core.retire_pid(42), 1);
        assert!(core.cached_element(100).is_none());
        assert!(core.cached_element(200).is_some());

        // Pid 77 stays deduped (0 calls); pid 42 re-enrolls all 4.
        core.observe_window(200, FakeElement(2), 77, WindowClass::Standard);
        assert_eq!(backend.state().add_calls.len(), 8);
        core.observe_window(100, FakeElement(3), 42, WindowClass::Standard);
        assert_eq!(backend.state().add_calls.len(), 12);
    }

    #[test]
    fn refresh_aged_at_replaces_observer_destroys_old_and_reenrolls_cached_windows() {
        let (core, backend, _events) = make_test_core();
        let t0 = Instant::now();
        core.attach_app_at(42, t0);
        core.attach_app_at(77, t0 + Duration::from_secs(600));
        core.observe_window(100, FakeElement(1), 42, WindowClass::Standard);
        core.observe_window(200, FakeElement(2), 77, WindowClass::Standard);
        assert_eq!(backend.state().add_calls.len(), 8);

        let now = t0 + Duration::from_secs(15 * 60);
        core.refresh_aged_at(now, Duration::from_secs(15 * 60));

        // Only pid 42 (observer 1) was aged; replaced by observer 3 and destroyed.
        assert_eq!(backend.state().destroyed_observers, vec![1]);
        assert_eq!(
            backend.state().created_observers,
            vec![(42, 1), (77, 2), (42, 3)]
        );
        // Window 100 was immediately re-enrolled (all 4 notifications) on observer 3.
        assert_eq!(backend.state().add_calls.len(), 12);
        for notif in WINDOW_NOTIFICATIONS {
            assert!(backend.state().add_calls[8..].contains(&(3, 1, notif)));
        }

        // Subsequent poll makes zero duplicate calls on observer 3 or 2.
        core.observe_window(100, FakeElement(1), 42, WindowClass::Standard);
        core.observe_window(200, FakeElement(2), 77, WindowClass::Standard);
        assert_eq!(backend.state().add_calls.len(), 12);
    }

    #[test]
    fn refresh_aged_at_keeps_old_observer_and_dedupe_when_rebuild_fails() {
        let (core, backend, _events) = make_test_core();
        let t0 = Instant::now();
        core.attach_app_at(42, t0);
        core.observe_window(100, FakeElement(1), 42, WindowClass::Standard);
        assert_eq!(backend.state().add_calls.len(), 4);

        backend.state_mut().create_results.push_back(false);
        let now = t0 + Duration::from_secs(15 * 60);
        core.refresh_aged_at(now, Duration::from_secs(15 * 60));

        assert!(
            backend.state().destroyed_observers.is_empty(),
            "old observer stays attached on rebuild failure"
        );
        assert_eq!(core.observed_pids(), vec![42]);
        // Dedupe records on observer 1 are preserved.
        core.observe_window(100, FakeElement(1), 42, WindowClass::Standard);
        assert_eq!(backend.state().add_calls.len(), 4);
    }

    #[test]
    fn attach_app_replaces_observer_without_reenrolling_preexisting_elements() {
        let (core, backend, _events) = make_test_core();
        core.attach_app(42);
        core.observe_window(100, FakeElement(1), 42, WindowClass::Standard);
        assert_eq!(backend.state().add_calls.len(), 4);

        // Wake-resync contract: attach_app replaces observer without touching
        // stale pre-sleep cached elements; subsequent poll enrolls fresh refs.
        core.attach_app(42);
        assert_eq!(backend.state().destroyed_observers, vec![1]);
        assert_eq!(backend.state().add_calls.len(), 4);

        core.observe_window(100, FakeElement(2), 42, WindowClass::Standard);
        assert_eq!(backend.state().add_calls.len(), 8);
        for notif in WINDOW_NOTIFICATIONS {
            assert!(backend.state().add_calls[4..].contains(&(2, 2, notif)));
        }
    }

    #[test]
    fn observe_window_across_pid_change_updates_class_and_resets_dedupe() {
        let (core, backend, _events) = make_test_core();
        core.attach_app(42);
        core.attach_app(77);
        core.observe_window(100, FakeElement(1), 42, WindowClass::Dialog);
        assert_eq!(
            core.cached_class_for_pid(100, 42),
            Some(WindowClass::Dialog)
        );
        assert_eq!(core.cached_class_for_pid(100, 77), None);
        assert_eq!(backend.state().add_calls.len(), 4);

        // Recycled window_id owned by a different pid updates class, clears
        // old pid's dedupe, and enrolls all 4 on the new pid's observer.
        core.observe_window(100, FakeElement(2), 77, WindowClass::Standard);
        assert_eq!(
            core.cached_class_for_pid(100, 77),
            Some(WindowClass::Standard)
        );
        assert_eq!(backend.state().add_calls.len(), 8);
        for notif in WINDOW_NOTIFICATIONS {
            assert!(backend.state().add_calls[4..].contains(&(2, 2, notif)));
        }

        // Moving back to pid 42 also re-enrolls because pid 42's old dedupe
        // records were cleared when ownership moved to pid 77.
        core.observe_window(100, FakeElement(3), 42, WindowClass::Floating);
        assert_eq!(backend.state().add_calls.len(), 12);
        for notif in WINDOW_NOTIFICATIONS {
            assert!(backend.state().add_calls[8..].contains(&(1, 3, notif)));
        }
    }

    #[test]
    fn dropping_observation_destroys_all_attached_observers() {
        let (core, backend, _events) = make_test_core();
        core.attach_app(42);
        core.attach_app(77);
        core.observe_window(100, FakeElement(1), 42, WindowClass::Standard);
        assert!(backend.state().destroyed_observers.is_empty());

        drop(core);

        let mut destroyed = backend.state().destroyed_observers.clone();
        destroyed.sort_unstable();
        assert_eq!(destroyed, vec![1, 2]);
    }

    #[test]
    fn ensure_app_observed_heals_failed_create_and_enrolls_cached_windows() {
        let (core, backend, _events) = make_test_core();
        backend.state_mut().create_results.push_back(false);

        // Initial launch-time attach fails; a later poll still caches the window.
        core.attach_app(42);
        assert!(core.observed_pids().is_empty());
        core.observe_window(100, FakeElement(1), 42, WindowClass::Standard);
        assert!(backend.state().add_calls.is_empty());

        // Self-healing retry attaches observer, enrolls all 5 app notifications
        // (including MainWindowChanged), and enrolls the cached window.
        core.ensure_app_observed(42);
        assert_eq!(core.observed_pids(), vec![42]);
        assert_eq!(backend.state().app_add_calls.len(), APP_NOTIFICATIONS.len());
        for notif in APP_NOTIFICATIONS {
            assert!(
                backend.state().app_add_calls.contains(&(1, notif)),
                "expected app notification {notif}"
            );
        }
        assert_eq!(backend.state().add_calls.len(), 4);

        // Once settled, repeat ensure_app_observed makes zero additional AX calls.
        core.ensure_app_observed(42);
        assert_eq!(backend.state().app_add_calls.len(), APP_NOTIFICATIONS.len());
        assert_eq!(backend.state().add_calls.len(), 4);
    }

    #[test]
    fn app_notification_retryable_retries_while_unsupported_stays_settled() {
        let (core, backend, _events) = make_test_core();
        backend
            .state_mut()
            .app_add_results
            .entry((1, kAXFocusedWindowChangedNotification))
            .or_default()
            .push_back(AddNotificationOutcome::Retryable(kAXErrorCannotComplete));
        backend
            .state_mut()
            .app_add_results
            .entry((1, kAXApplicationHiddenNotification))
            .or_default()
            .push_back(AddNotificationOutcome::Unsupported);

        core.attach_app(42);
        assert_eq!(backend.state().app_add_calls.len(), APP_NOTIFICATIONS.len());

        // Healing retries ONLY the retryable FocusedWindowChanged notification.
        core.ensure_app_observed(42);
        assert_eq!(
            backend.state().app_add_calls.len(),
            APP_NOTIFICATIONS.len() + 1
        );
        assert_eq!(
            backend.state().app_add_calls.last(),
            Some(&(1, kAXFocusedWindowChangedNotification))
        );

        // Once settled, further calls make zero AX RPCs.
        core.ensure_app_observed(42);
        assert_eq!(
            backend.state().app_add_calls.len(),
            APP_NOTIFICATIONS.len() + 1
        );
    }
}

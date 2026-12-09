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

    // Subsequent 2s poll hits the same window: keeps existing element and
    // makes zero duplicate add calls.
    core.observe_window(100, FakeElement(11), 42, WindowClass::Standard);
    assert_eq!(backend.state().add_calls.len(), 4);
    assert_eq!(core.cached_element(100), Some((FakeElement(10), 42)));
}

#[test]
fn observe_window_keeps_cached_element_on_same_pid_poll_and_replaces_on_pid_change_or_fresh() {
    let (core, backend, _events) = make_test_core();
    core.attach_app(42);
    core.attach_app(77);

    // Retryable failure on Moved so enrollment stays unsettled initially.
    backend
        .state_mut()
        .add_results
        .entry((1, 10, kAXWindowMovedNotification))
        .or_default()
        .push_back(AddNotificationOutcome::Retryable(kAXErrorCannotComplete));

    core.observe_window(100, FakeElement(10), 42, WindowClass::Dialog);
    assert_eq!(core.cached_element(100), Some((FakeElement(10), 42)));
    assert_eq!(backend.state().add_calls.len(), 4);

    // Same (window_id, pid) poll keeps existing FakeElement(10) and retries
    // unsettled Moved notification using the existing element (10), not (11).
    core.observe_window(100, FakeElement(11), 42, WindowClass::Standard);
    assert_eq!(core.cached_element(100), Some((FakeElement(10), 42)));
    assert_eq!(core.cached_class(100), Some(WindowClass::Dialog));
    assert_eq!(backend.state().add_calls.len(), 5);
    assert_eq!(
        backend.state().add_calls[4],
        (1, 10, kAXWindowMovedNotification)
    );

    // Settled same-(window_id, pid) poll keeps element and makes zero calls.
    core.observe_window(100, FakeElement(12), 42, WindowClass::Standard);
    assert_eq!(core.cached_element(100), Some((FakeElement(10), 42)));
    assert_eq!(backend.state().add_calls.len(), 5);

    // Explicit observe_fresh_window replaces the cached element even for same pid.
    core.observe_fresh_window(100, FakeElement(20), 42, WindowClass::Standard);
    assert_eq!(core.cached_element(100), Some((FakeElement(20), 42)));
    assert_eq!(backend.state().add_calls.len(), 9);

    // PID change replaces the cached element and re-enrolls on new pid.
    core.observe_window(100, FakeElement(30), 77, WindowClass::Floating);
    assert_eq!(core.cached_element(100), Some((FakeElement(30), 77)));
    assert_eq!(core.cached_class(100), Some(WindowClass::Floating));
    assert_eq!(backend.state().add_calls.len(), 13);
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
    core.attach_app(77);
    core.observe_window(100, FakeElement(1), 42, WindowClass::Standard);
    core.observe_window(200, FakeElement(2), 42, WindowClass::Standard);
    core.observe_window(300, FakeElement(3), 77, WindowClass::Standard);
    core.observe_window(400, FakeElement(4), 77, WindowClass::Standard);
    core.observe_window(500, FakeElement(5), 88, WindowClass::Standard);
    assert!(core.cached_element(500).is_some(), "pid 88 has no observer");
    assert_eq!(backend.state().add_calls.len(), 16);

    let is_tracked = |wid| matches!(wid, 100 | 300);
    assert_eq!(core.prune_untracked(&is_tracked), 3);
    assert_eq!(core.prune_untracked(&is_tracked), 0);
    for wid in [100, 300] {
        assert!(core.cached_element(wid).is_some());
    }
    for wid in [200, 400, 500] {
        assert!(core.cached_element(wid).is_none());
    }
    assert_eq!(backend.state().add_calls.len(), 16);
    assert!(backend.state().destroyed_observers.is_empty());

    // Kept windows stay deduped, and pruned windows re-enroll on each observer.
    core.observe_window(100, FakeElement(1), 42, WindowClass::Standard);
    core.observe_window(300, FakeElement(3), 77, WindowClass::Standard);
    assert_eq!(backend.state().add_calls.len(), 16);
    core.observe_window(200, FakeElement(6), 42, WindowClass::Standard);
    core.observe_window(400, FakeElement(7), 77, WindowClass::Standard);
    let state = backend.state();
    assert_eq!(state.add_calls.len(), 24);
    for notif in WINDOW_NOTIFICATIONS {
        assert!(state.add_calls[16..].contains(&(1, 6, notif)));
        assert!(state.add_calls[16..].contains(&(2, 7, notif)));
    }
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
    assert_eq!(
        core.refresh_aged_at(now, Duration::from_secs(15 * 60)),
        vec![42]
    );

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
    assert!(core
        .refresh_aged_at(now, Duration::from_secs(15 * 60))
        .is_empty());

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

#[test]
fn invalid_ui_element_on_enroll_marks_stale_so_next_poll_replaces() {
    let (core, backend, _events) = make_test_core();
    let t0 = Instant::now();
    core.attach_app_at(42, t0);
    core.observe_window(100, FakeElement(1), 42, WindowClass::Standard);
    assert_eq!(core.cached_element(100), Some((FakeElement(1), 42)));
    assert_eq!(
        core.cached_class_status_for_pid(100, 42),
        Some((WindowClass::Standard, false))
    );

    // During 15-minute aged renewal, the old cached element fails with
    // kAXErrorInvalidUIElement on observer #2.
    backend
        .state_mut()
        .add_results
        .entry((2, 1, kAXUIElementDestroyedNotification))
        .or_default()
        .push_back(AddNotificationOutcome::Retryable(kAXErrorInvalidUIElement));
    core.refresh_aged_at(
        t0 + Duration::from_secs(15 * 60),
        Duration::from_secs(15 * 60),
    );

    assert_eq!(
        core.cached_class_status_for_pid(100, 42),
        Some((WindowClass::Standard, true)),
        "kAXErrorInvalidUIElement must mark the cached element stale"
    );

    // The next 2 s poll sees stale == true and replaces FakeElement(1) with
    // FakeElement(2), clearing prior observer records and re-enrolling all 4.
    let calls_before = backend.state().add_calls.len();
    core.observe_window(100, FakeElement(2), 42, WindowClass::Dialog);
    assert_eq!(core.cached_element(100), Some((FakeElement(2), 42)));
    assert_eq!(
        core.cached_class_status_for_pid(100, 42),
        Some((WindowClass::Standard, false)),
        "stale replacement preserves first-classification-wins class and clears stale"
    );
    let new_calls = &backend.state().add_calls[calls_before..];
    assert_eq!(new_calls.len(), WINDOW_NOTIFICATIONS.len());
    assert!(new_calls
        .iter()
        .all(|&(obs, elem, _)| obs == 2 && elem == 2));
}

#[test]
fn refresh_aged_skips_stale_elements_until_next_poll_replaces_them() {
    let (core, backend, _events) = make_test_core();
    let t0 = Instant::now();
    core.attach_app_at(42, t0);
    core.observe_window(100, FakeElement(1), 42, WindowClass::Standard);

    // Wake resync re-attaches observer #2 and marks FakeElement(1) stale.
    let t1 = t0 + Duration::from_secs(60);
    core.attach_app_at(42, t1);
    assert_eq!(
        core.cached_class_status_for_pid(100, 42),
        Some((WindowClass::Standard, true))
    );

    // Aged observer renewal creates observer #3 but must NOT re-enroll the
    // known-stale FakeElement(1).
    let calls_before = backend.state().add_calls.len();
    core.refresh_aged_at(
        t1 + Duration::from_secs(15 * 60),
        Duration::from_secs(15 * 60),
    );
    assert_eq!(
        backend.state().add_calls.len(),
        calls_before,
        "refresh_aged_at must skip stale cached elements"
    );

    // Next poll supplies fresh FakeElement(2) and enrolls all 4 notifications on observer #3.
    core.observe_window(100, FakeElement(2), 42, WindowClass::Standard);
    let new_calls = &backend.state().add_calls[calls_before..];
    assert_eq!(new_calls.len(), WINDOW_NOTIFICATIONS.len());
    assert!(new_calls
        .iter()
        .all(|&(obs, elem, _)| obs == 3 && elem == 2));
}

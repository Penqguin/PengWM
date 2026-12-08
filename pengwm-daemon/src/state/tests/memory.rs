use std::sync::mpsc;

use super::super::StateManager;
use super::common::{make_adapter, setup_with_handle, test_dispatcher};
use crate::adapter_test::{TestAdapter, TestHandle};
use crate::config::Settings;
use crate::ui::UiHandle;

/// Harness like `common::setup_with_handle`, with pids excluded from
/// management (the menubar role).
fn setup_with_excluded(display_count: u32, excluded: Vec<i32>) -> (StateManager, TestHandle) {
    let (tx, _) = mpsc::sync_channel(64);
    let dispatcher = test_dispatcher();
    let adapter: TestAdapter = make_adapter(display_count);
    let handle = TestHandle::new(adapter);
    let boxed: Box<dyn crate::adapter::OsAdapter> = Box::new(handle.shared());
    (
        StateManager::new(
            tx,
            Settings::default(),
            dispatcher,
            boxed,
            UiHandle::noop(),
            excluded,
        ),
        handle,
    )
}

#[test]
fn excluded_app_windows_created_after_bootstrap_get_pruned() {
    // The observer callback caches a retained element for every manageable
    // window, but an excluded app's windows route out before
    // `store.register` — nothing tracked them, so no per-window eviction
    // path ever applied. The tick's cache-vs-store diff is that path: the
    // menubar's windows must not retain elements forever.
    let (mut sm, handle) = setup_with_excluded(1, vec![999]);
    handle.inject_window(999, 500);
    sm.on_window_created(500, 999);
    assert!(
        !sm.store.contains(500),
        "excluded routing must not track the window"
    );
    sm.force_window_sweep_for_test();
    sm.on_tick();
    assert_eq!(
        handle.pruned(),
        vec![500],
        "the cached-but-untracked element must be released on the sweep"
    );
    // And the prune is stable: a second sweep finds nothing more to evict,
    // so the excluded app's steady state is balanced, not churn.
    sm.force_window_sweep_for_test();
    sm.on_tick();
    assert!(
        handle.pruned() == vec![500],
        "steady state must not re-prune anything"
    );
}

#[test]
fn tracked_windows_are_never_pruned() {
    // The prune's only target is cache entries the store doesn't track;
    // tree members, popups, and parked (hidden) windows all stay tracked,
    // so their elements must survive every sweep. Parking is the sharp
    // case: the window left the tree but kept its store entry.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    sm.on_window_hidden(100);
    assert!(sm.store.is_hidden(100));
    sm.force_window_sweep_for_test();
    sm.on_tick();
    assert!(
        !handle.pruned().contains(&100) && !handle.pruned().contains(&200),
        "parked and tiled windows keep their tracked elements"
    );
    assert!(handle.pruned().is_empty());
}

#[test]
fn dead_pid_sweep_runs_the_termination_funnel() {
    // The app quit and its `NSWorkspaceDidTerminate` notification was
    // missed. NSWorkspace liveness is non-AX evidence — a dead app's own
    // poll is *always* empty, which the listing sweep treats as "no
    // judgment" — so the dead-pid diff is the only cleaner. It must retire
    // the app exactly as a real termination event would.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    handle.simulate_missed_termination(42);
    handle.clear_forgotten_for_test();
    sm.store.force_reconcile_for_test();
    sm.on_tick();
    assert!(
        !sm.store.contains(100) && !sm.store.contains(200),
        "a non-running pid's tracked windows are untracked"
    );
    assert!(
        !handle.forgotten().is_empty(),
        "the funnel releases the dead app's cached elements"
    );
    assert!(
        handle.forgotten_pids().iter().any(|&(pid, _)| pid == 42),
        "forget_pid ran for the dead pid"
    );
    // Idempotent: the next reconcile finds no dead pid.
    handle.clear_forgotten_for_test();
    sm.store.force_reconcile_for_test();
    sm.on_tick();
    assert!(
        handle.forgotten().is_empty() && handle.forgotten_pids().is_empty(),
        "cleanup is one-shot: the second reconcile finds nothing dead"
    );
}

#[test]
fn dead_pid_sweep_queries_only_suspect_pids() {
    let (mut sm, handle) = setup_with_handle(1);
    handle.inject_running_app(99); // alive and running, but never observed or tracked
    sm.on_window_created(100, 42);
    handle.simulate_missed_termination(42);

    handle.clear_pid_liveness_checks();
    sm.store.force_reconcile_for_test();
    sm.on_tick();

    let checked = handle.pid_liveness_checks();
    assert!(checked.contains(&42), "suspect pid 42 must be checked");
    assert!(
        !checked.contains(&99),
        "unrelated running pid 99 must not be queried: {checked:?}"
    );
    assert!(!sm.store.contains(100));
}

#[test]
fn dead_pid_sweep_detaches_the_stranded_observer() {
    // An observer-only pid (attached at bootstrap, no windows) whose app
    // died without notifying: the observer — AXObserverRef + app element +
    // retained runloop source — is stranded until this sweep detaches it.
    let (mut sm, handle) = setup_with_handle(1);
    assert!(
        !handle.observers().is_empty(),
        "bootstrap attached an observer"
    );
    handle.simulate_missed_termination(42);
    sm.store.force_reconcile_for_test();
    sm.on_tick();
    assert!(
        !handle.observers().contains(&42),
        "a dead pid's observer is detached by the sweep"
    );
}

#[test]
fn dead_pid_sweep_is_suppressed_while_wake_resync_pending() {
    // Same "no judgment during the blackout" rule as the listing sweep:
    // the resync commit re-attaches and re-polls everything, and cleanup
    // waits for the next reconcile.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    handle.simulate_missed_termination(42);
    sm.on_system_woke();
    assert!(sm.wake_resync_pending(), "precondition: resync armed");
    sm.store.force_reconcile_for_test();
    sm.on_tick();
    assert!(
        sm.store.contains(100),
        "the dead-pid sweep must not run mid-resync"
    );
}

#[test]
fn tick_replaces_observers_older_than_the_age_bound() {
    // AX accumulates per-registration records for an observer's lifetime
    // with no removal call. Age-bounded replacement is what keeps a
    // long-window-churn app's observer bounded when no wake event ever
    // forces a resync. The tick drives it through the registry seam.
    let (mut sm, handle) = setup_with_handle(1);
    handle.age_observers_for_test(15 * 60);
    sm.store.force_reconcile_for_test();
    sm.on_tick();
    assert_eq!(
        handle.refreshes(),
        1,
        "the aged observer is replaced once per reconcile"
    );
    // Replacement resets the age: immediately after, none are aged again.
    sm.store.force_reconcile_for_test();
    sm.on_tick();
    assert_eq!(
        handle.refreshes(),
        1,
        "a freshly replaced observer is not re-aged"
    );
}

#[test]
fn aged_observer_refresh_is_suppressed_while_wake_resync_pending() {
    // Aged observer renewal must sit out the post-wake AX blackout rather
    // than rebuilding observers or re-enrolling stale refs mid-blackout.
    let (mut sm, handle) = setup_with_handle(1);
    handle.set_ax_blackout(true);
    let mut now = std::time::Instant::now();
    sm.on_system_woke_at(now);
    // Run the initial wake probe so the next tick within PROBE_INTERVAL does
    // not re-attach via `try_wake_resync` before `reconcile_aged_observers`.
    sm.on_tick_at(now);
    assert!(sm.wake_resync_pending(), "precondition: resync armed");

    handle.age_observers_for_test(15 * 60);
    now += std::time::Duration::from_millis(100);
    sm.store.force_reconcile_for_test();
    sm.on_tick_at(now);
    assert_eq!(
        handle.refreshes(),
        0,
        "aged observer refresh must not run while wake resync is pending"
    );

    // Once AX answers and the wake resync commits, aged renewal resumes.
    handle.set_ax_blackout(false);
    now += crate::state::blackout::WakeState::PROBE_INTERVAL;
    sm.on_tick_at(now);
    assert!(!sm.wake_resync_pending(), "resync commits once AX answers");

    handle.age_observers_for_test(15 * 60);
    sm.store.force_reconcile_for_test();
    sm.on_tick_at(now);
    assert_eq!(
        handle.refreshes(),
        1,
        "aged observer refresh runs normally after wake resync commits"
    );
}

#[test]
fn dead_pid_sweep_expires_pid_with_only_unconfirmed_seatbelt_entry() {
    let (mut sm, handle) = setup_with_handle(1);
    handle.inject_running_app(77);
    handle.inject_bundle_id(77, "com.test.ephemeral".into());
    handle.inject_window(77, 300);
    handle.inject_title(300, "W300".into());

    sm.on_window_created(300, 77);
    sm.move_focused_to_workspace(1);
    // Unconfirmed untrack leaves only the seatbelt entry for pid 77 once store
    // and adapter caches are gone.
    sm.on_window_unlisted(300);
    sm.os.detach_observer(77);
    sm.os.forget_pid(77);
    handle.simulate_missed_termination(77);

    assert!(!sm.store.all_pids().contains_key(&77));
    assert!(!handle.observers().contains(&77));
    assert!(
        sm.rediscovery_hint(300, 77).is_some(),
        "precondition: unconfirmed seatbelt record still exists for dead pid 77"
    );

    handle.clear_pid_liveness_checks();
    sm.store.force_reconcile_for_test();
    sm.on_tick();

    assert!(handle.pid_liveness_checks().contains(&77));
    assert!(
        sm.rediscovery_hint(300, 77).is_none(),
        "dead-pid sweep must expire the unconfirmed seatbelt entry"
    );
    assert!(sm.capture_placements().is_empty());

    // A recycled pid 77 reusing window id 300 routes fresh to active workspace 0.
    handle.inject_running_app(77);
    handle.inject_window(77, 300);
    sm.on_window_created(300, 77);
    assert!(sm.workspaces[0].find_window(300).is_some());
    assert!(sm.workspaces[1].find_window(300).is_none());
}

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

    let make_sm = |ui: crate::ui::UiHandle| {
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
        let mut sm = StateManager::new(
            tx,
            crate::config::Settings::default(),
            dispatcher,
            Box::new(handle.shared()),
            ui,
            vec![],
        );
        sm.on_window_created(100, 42);
        (sm, handle)
    };

    // 1. Headless: discover_listed_windows batches App identity into 1 call
    // across three windows and two pids.
    let (mut headless_sm, headless_handle) = make_sm(crate::ui::UiHandle::headless());
    headless_handle.inject_window(42, 301);
    headless_handle.inject_window(42, 302);
    headless_handle.inject_window(77, 401);
    let calls_before = headless_handle.app_identities_calls();

    let now = Instant::now();
    headless_sm.on_system_woke_at(now);
    headless_sm.drive_wake_resync(now);

    assert_eq!(
        headless_handle.app_identities_calls() - calls_before,
        1,
        "wake resync must batch App identity into one call per discovery pass"
    );

    // 2. UI channel: wake resync retains workspace pills like incremental topology heal.
    let (bar_tx, bar_rx) = mpsc::sync_channel(64);
    let (mut ui_sm, ui_handle) = make_sm(crate::ui::UiHandle::from_channel(bar_tx));
    while bar_rx.try_recv().is_ok() {}
    ui_handle.inject_window(42, 301);
    ui_handle.inject_window(42, 302);
    ui_handle.inject_window(77, 401);

    ui_sm.on_system_woke_at(now);
    ui_sm.drive_wake_resync(now);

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

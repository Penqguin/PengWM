use super::common::*;
use crate::state::store::RoutingVerdict;
use pengwm_core::command::Command;
use pengwm_core::layout::Rect;
use std::sync::mpsc;

#[test]
fn on_window_created_tracks_pid_and_adds_to_workspace() {
    let mut sm = setup(1);
    sm.on_window_created(300, 42);
    assert_eq!(sm.store.all_window_pids().get(&300), Some(&42));
    assert!(sm.workspaces[0].find_window(300).is_some());
}

#[test]
#[should_panic(expected = "parked xor popup-member must hold")]
fn identity_invariant_catches_a_drifted_verdict() {
    // ADR-0003's harness check: a Popup verdict that is neither parked
    // nor a member of any popup set is exactly the drift the check
    // exists to catch; every funnel ends its tests through the assert.
    let mut sm = setup(1);
    sm.store.inject(300, 42);
    sm.store.note_routed(300, RoutingVerdict::Popup);
    sm.assert_identity_invariant();
}

#[test]
fn on_window_destroyed_removes_tracking_and_window() {
    let mut sm = setup(1);
    sm.on_window_destroyed(100);
    assert!(!sm.store.contains(100));
    assert!(sm.workspaces[0].find_window(100).is_none());
}

#[test]
fn on_window_focused_updates_active_workspace() {
    let mut sm = setup(1);
    sm.on_window_created(300, 42);
    sm.on_window_focused(300);
    let ws = &sm.workspaces[0];
    assert_eq!(ws.focused_node, ws.find_window(300));
}

#[test]
fn on_app_launched_attaches_observer_and_tracks_windows() {
    let mut sm = setup(1);
    // TestAdapter pre-populated with pid 42 having windows 100, 200
    // on_app_launched for pid 99 should attach observer and query windows
    sm.on_app_launched(99);
    // The observer was attached (no-op in TestAdapter, but method was called)
    // No windows returned for this pid since TestAdapter has none for pid 99
    assert!(!sm.store.all_pids().contains_key(&99));
}

#[test]
fn on_app_terminated_detaches_observer_and_cleans_windows() {
    let mut sm = setup(1);
    // Start with pid 42 having windows 100, 200
    assert!(sm.store.contains(100));
    sm.on_app_terminated(42);
    assert!(!sm.store.contains(100));
    assert!(!sm.store.contains(200));
}

#[test]
fn on_app_activated_ensures_observer_and_focuses_window() {
    let (mut sm, handle) = setup_with_handle(1);
    handle.inject_window(99, 300);
    handle.set_focused_window(99, Some(300));
    sm.on_app_activated(99);
    assert!(handle.ensure_observer_calls().contains(&99));
    assert!(handle.observers().contains(&99));
    assert_eq!(sm.workspaces[0].focused_window_id(), Some(300));
}

#[test]
fn discovery_sweep_heals_observers_for_running_non_excluded_pids() {
    let (mut sm, handle) = setup_with_handle(1);
    handle.inject_running_app(88);
    assert!(!handle.observers().contains(&88));
    let excluded = 999;
    sm.excluded_pids.push(excluded);
    handle.inject_running_app(excluded);

    sm.force_window_sweep_for_test();
    sm.on_tick_at(std::time::Instant::now() + std::time::Duration::from_secs(10));

    assert!(handle.ensure_observer_calls().contains(&88));
    assert!(handle.observers().contains(&88));
    assert!(!handle.ensure_observer_calls().contains(&excluded));
}

#[test]
fn on_window_hidden_removes_from_tree_but_keeps_pid() {
    let mut sm = setup(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    assert_eq!(sm.workspaces[0].window_count(), 2);
    sm.on_window_hidden(100);
    assert!(sm.workspaces[0].find_window(100).is_none());
    assert_eq!(sm.store.all_window_pids().get(&100), Some(&42));
    assert!(sm.store.is_hidden(100));
    assert_eq!(sm.workspaces[0].window_count(), 1);
}

#[test]
fn on_window_shown_retiles_into_original_workspace() {
    let mut sm = setup(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    sm.on_window_hidden(100);
    sm.on_window_shown(100);
    assert!(sm.workspaces[0].find_window(100).is_some());
    assert!(!sm.store.is_hidden(100));
    assert_eq!(sm.workspaces[0].window_count(), 2);
}

#[test]
fn on_window_shown_ignores_untracked_window() {
    let mut sm = setup(1);
    sm.on_window_shown(999);
    assert!(sm.workspaces[0].find_window(999).is_none());
}

#[test]
fn on_window_shown_skips_window_already_tracked() {
    let mut sm = setup(1);
    sm.on_window_created(100, 42);
    sm.on_window_shown(100);
    assert_eq!(sm.workspaces[0].window_count(), 1);
}

#[test]
fn destroyed_hidden_window_cleans_hidden_workspace() {
    let mut sm = setup(1);
    sm.on_window_created(100, 42);
    sm.on_window_hidden(100);
    assert!(sm.store.is_hidden(100));
    sm.on_window_destroyed(100);
    assert!(!sm.store.is_hidden(100));
    assert!(!sm.store.contains(100));
}

// Reconcile logic is now unit-tested in hidden.rs via predicate injection.
// StateManager integration for reconcile is exercised through on_window_hidden/shown.
// The three previous reconcile tests (hidden_windows.insert + last_reconcile) are
// migrated to hidden::tests::pending_* and hidden::tests::should_reconcile_*

#[test]
fn hidden_focus_and_move_ignored() {
    let mut sm = setup(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    sm.on_window_hidden(100);
    assert!(sm.store.is_hidden(100));
    // Focus from hidden should not flip active
    let before = sm.displays.active().get(&1).copied();
    sm.on_window_focused(100);
    assert_eq!(sm.displays.active().get(&1).copied(), before);
    // Move from hidden should not affect drag (parked windows return
    // before any rect is touched — a placeholder rect proves the guard).
    sm.on_window_moved(100, Rect::new(1919.0, 1079.0, 0.0, 0.0));
    // No panic, still hidden
    assert!(sm.store.is_hidden(100));
}

#[test]
fn reveal_all_clears_tracker_and_retiles() {
    let mut sm = setup(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    sm.on_window_hidden(100);
    assert!(sm.store.is_hidden(100));
    assert!(sm.workspaces[0].find_window(100).is_none());
    let (rtx, _) = mpsc::sync_channel(1);
    sm.on_command(Command::RevealAll, Some(rtx));
    assert!(
        !sm.store.is_hidden(100),
        "RevealAll must clear HiddenTracker"
    );
    assert!(
        sm.workspaces[0].find_window(100).is_some(),
        "window should be re-tiled"
    );
    // Second reveal is idempotent
    let (rtx2, _) = mpsc::sync_channel(1);
    sm.on_command(Command::RevealAll, Some(rtx2));
    assert!(!sm.store.is_hidden(100));
}

#[test]
fn reveal_all_via_hidden_drain_is_idempotent() {
    let mut sm = setup(1);
    sm.on_window_created(100, 42);
    sm.on_window_hidden(100);
    sm.reveal_all();
    assert!(!sm.store.is_hidden(100));
    sm.reveal_all();
    assert!(!sm.store.is_hidden(100));
}

#[test]
fn sweep_untracks_window_whose_destroyed_notification_was_missed() {
    // 1Password exit / Preview-close from Finder: the window closes but no
    // destroyed notification arrives. The app's listing still answers
    // (other windows present), so the sweep untracks the dead window and
    // its siblings re-tile in the same pass — no 10s grace, no stranded
    // tree entry waiting for an unrelated layout event.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    handle.unlist_window(42, 100);
    sm.force_window_sweep_for_test();
    sm.on_tick();
    assert!(
        !sm.store.contains(100),
        "a tracked window its app no longer lists is dead"
    );
    assert!(sm.workspaces[0].find_window(100).is_none());
    assert!(
        sm.workspaces[0].find_window(200).is_some(),
        "the surviving sibling keeps its tile"
    );
    assert_eq!(sm.workspaces[0].window_count(), 1);
}

#[test]
fn sweep_untracks_the_app_whose_only_window_closed() {
    // A PDF closed in Preview, the 1Password vault closed: the destroyed
    // notification is missed and the app stays running with *zero*
    // windows. Its empty-but-answered listing is death evidence — the
    // pre-Listing rule ("zero listing is no judgment") stranded the dead
    // window in the tree forever, freezing the layout.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    assert_eq!(sm.workspaces[0].window_count(), 1);
    // Preview keeps running: the empty answer IS the app's verdict.
    handle.unlist_window(42, 100);
    sm.force_window_sweep_for_test();
    sm.on_tick();
    assert!(
        !sm.store.contains(100),
        "an answered-but-empty listing untracks its app's tracked windows"
    );
    assert_eq!(
        sm.workspaces[0].window_count(),
        0,
        "the dead window left the tree, retiling is free to shrink"
    );
}

#[test]
fn unanswered_listing_makes_no_judgment_in_the_sweep() {
    // AX answering nothing (the blackout signature) is not a mass close —
    // the sweep must not untrack on it. The app that *answers* with zero
    // windows is a different fact, judged by
    // `sweep_untracks_the_app_whose_only_window_closed`.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    handle.set_ax_blackout(true);
    sm.force_window_sweep_for_test();
    sm.on_tick();
    assert!(
        sm.store.contains(100),
        "a NoAnswer listing must not count as evidence of death"
    );
}

#[test]
fn unknown_destroyed_probe_untracks_the_dead_window() {
    // A destroyed notification fired for an element we could not map to a
    // window id (stale ref / CFEqual mismatch). The pid still says who
    // reported the death: the probe polls that pid and the unlisted
    // window dies immediately rather than waiting for the next sweep.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    handle.unlist_window(42, 100);
    sm.on_unknown_window_destroyed(42);
    assert!(!sm.store.contains(100));
    assert!(sm.workspaces[0].find_window(100).is_none());
    assert!(
        sm.workspaces[0].find_window(200).is_some(),
        "probe untracks only what the listing actually lost"
    );
}

#[test]
fn unknown_destroyed_probe_untracks_the_app_whose_only_window_closed() {
    // The 1Password stale-ref close: a destroyed notification fired for
    // an element we could not map, and the probe's poll answers "zero
    // windows" — the app's own verdict after its only window closed. The
    // empty answer judges; the dead window leaves immediately.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    handle.unlist_window(42, 100);
    sm.on_unknown_window_destroyed(42);
    assert!(
        !sm.store.contains(100),
        "an answered-empty probe untracks the closed-only-window app"
    );
}

#[test]
fn unknown_destroyed_probe_with_no_answer_makes_no_judgment() {
    // Event during a blackout (theoretically impossible — a dead AX can't
    // deliver notifications — but the probe must still be safe): the
    // unanswered poll is not judged. An answered-empty poll is, by
    // contrast — see `sweep_untracks_the_app_whose_only_window_closed`.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    handle.set_ax_blackout(true);
    sm.on_unknown_window_destroyed(42);
    assert!(sm.store.contains(100));
}

#[test]
fn unknown_destroyed_probe_ignores_excluded_and_unknown_pids() {
    // An excluded app owes us no windows; an app with no tracked windows
    // has nothing to lose. Both are cheap no-ops, not errors.
    let (mut sm, _handle) = setup_with_handle(1);
    sm.on_unknown_window_destroyed(0);
    sm.on_unknown_window_destroyed(9999);
    assert!(sm.store.contains(100) && sm.store.contains(200));
}

#[test]
fn missed_window_created_sweep_tiles_new_window() {
    // Firefox tear-off / incognito: OS has the window but no
    // WindowCreated event was ever delivered (missing AX notification
    // or transient non-manageable subrole at creation time). The
    // background sweep must discover it via poll and tile it.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    // OS-side only: adapter knows 300, StateManager does not.
    handle.inject_window(42, 300);
    sm.force_window_sweep_for_test();
    sm.on_tick();
    assert!(
        sm.workspaces.iter().any(|ws| ws.find_window(300).is_some()),
        "sweep should tile the missed Firefox window 300"
    );
}

#[test]
fn app_activated_tiles_new_window_immediately() {
    // Fast path: a tear-off usually focuses its new window, firing
    // AppActivated even when WindowCreated was missed.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    handle.inject_window(42, 300);
    sm.on_app_activated(42);
    assert!(
        sm.workspaces.iter().any(|ws| ws.find_window(300).is_some()),
        "activation poll should tile the missed window without waiting for sweep"
    );
}

#[test]
fn every_untrack_path_forges_the_os_side_eviction() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    assert!(!handle.forgotten().contains(&100));

    // Destroyed notification arrives: the element cache must not keep the
    // window's retained ref — the leak that grew the daemon per closed
    // window in apps whose AX destroyed notifications never fire.
    sm.on_window_destroyed(100);
    assert!(handle.forgotten().contains(&100));

    // And the missed-notification sweep path evicts too (it funnels
    // through the same `on_window_destroyed`).
    handle.unlist_window(42, 200);
    sm.force_window_sweep_for_test();
    sm.on_tick();
    assert!(handle.forgotten().contains(&200));
}

#[test]
fn app_termination_evicts_every_window_of_the_pid() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    // AppTerminated retires the pid synchronously through `retire_pid`.
    handle.clear_forgotten_for_test();
    sm.on_app_terminated(42);
    let forgotten = handle.forgotten();
    assert!(forgotten.contains(&100) && forgotten.contains(&200));
}

// ---------------------------------------------------------------------------
// The builtin game ignore layer (config::BUILTIN_GAME_FLOAT_APPS): games
// and game clients route untracked for every user, config-independent.
// ---------------------------------------------------------------------------

#[test]
fn builtin_game_list_matches_by_bundle_and_name() {
    let (sm, _handle) = setup_with_handle(1);
    // Bundle hit (Steam).
    assert!(sm.app_is_float_app(&crate::adapter::AppIdentity {
        bundle: Some("com.valvesoftware.steam".into()),
        name: None,
    }));
    // Name hit — a game whose bundle is non-canonical still lands.
    assert!(sm.app_is_float_app(&crate::adapter::AppIdentity {
        bundle: Some("com.example.mystery".into()),
        name: Some("battle.net".into()),
    }));
    // Case-insensitivity.
    assert!(sm.app_is_float_app(&crate::adapter::AppIdentity {
        bundle: None,
        name: Some("GEFORCE NOW".into()),
    }));
    // A non-game app survives.
    assert!(!sm.app_is_float_app(&crate::adapter::AppIdentity {
        bundle: Some("org.mitchellh.ghostty".into()),
        name: Some("Ghostty".into()),
    }));
}

/// The "permanent for all users" property: the builtin layer applies even
/// when a user fully replaces `float_apps` with their own list.
#[test]
fn builtin_game_list_survives_custom_float_config() {
    let (mut sm, _handle) = setup_with_handle(1);
    sm.set_float_apps_for_test(vec!["my.own.app".into()]);
    assert!(sm.app_is_float_app(&crate::adapter::AppIdentity {
        bundle: None,
        name: Some("Minecraft".into()),
    }));
    // ...and the user's own entry still matches.
    assert!(sm.app_is_float_app(&crate::adapter::AppIdentity {
        bundle: Some("my.own.app".into()),
        name: None,
    }));
    // A non-entry non-builtin app does not match.
    assert!(!sm.app_is_float_app(&crate::adapter::AppIdentity {
        bundle: Some("some.other.app".into()),
        name: None,
    }));
}

/// The admit seam, reveal leg: a window revealed (de-minimized) into a
/// workspace that has since gone hidden takes the workspace's hide
/// placement — it must not float at its macOS rect over the active
/// workspace. (Before `place_admitted`, the reveal funnel was the one
/// admit site that forgot the invariant routing and moves both kept.)
#[test]
fn reveal_into_a_hidden_workspace_seeds_the_hide_placement() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    // Minimize 100 (event path): parked at its workspace.
    sm.on_window_hidden(100);
    assert!(sm.store.is_hidden(100));
    // Switch away: workspace 1 hides; workspace 2 comes into view.
    sm.on_command(Command::Workspace { id: 2 }, None);
    assert_eq!(
        sm.displays.active().get(&1),
        Some(&1),
        "precondition: workspace 2 is now the visible one"
    );
    // De-minimize: macOS shows the window, the WindowShown event reveals
    // it through the funnel — into its REMEMBERED (now hidden) workspace.
    sm.on_window_shown(100);
    assert!(
        sm.workspaces[0].find_window(100).is_some(),
        "it returns to its remembered workspace"
    );
    assert!(
        sm.workspaces[1].find_window(100).is_none(),
        "it does not invade the active workspace"
    );
    // The invariant: a member of a hidden workspace is offscreen — the
    // OS rect sits at the hide placement (bottom-right corner of the one
    // 1920×1080 fake display; the fake keeps the size, takes x/y).
    let rect = handle.rect(100).expect("the OS holds the window's rect");
    assert!(
        (rect.x - 1919.0).abs() < 0.01 && (rect.y - 1079.0).abs() < 0.01,
        "revealed window must sit at the hidden placement, got {:?}",
        rect
    );
}

/// The admit seam, popup leg: a popup revealed into a workspace that has
/// since gone hidden takes the hide placement too.
#[test]
fn popup_reveal_into_a_hidden_workspace_seeds_the_hide_placement() {
    let (mut sm, handle) = setup_with_handle(1);
    // Route the window as a popup: the fresh class read decides Dialog
    // ⇒ popup at routing (`window_class_fresh`).
    handle.inject_window_kind(300, crate::adapter::WindowClass::Dialog);
    sm.on_window_created(300, 42);
    assert!(
        sm.workspaces[0].is_popup(300),
        "precondition: Dialog class routes as a popup"
    );
    // Minimize the popup (event path): parked.
    sm.on_window_hidden(300);
    assert!(sm.store.is_hidden(300));
    // Switch away, then reveal it back.
    sm.on_command(Command::Workspace { id: 2 }, None);
    sm.on_window_shown(300);
    assert!(
        sm.workspaces[0].is_popup(300),
        "the popup returns to its remembered popup set"
    );
    let rect = handle.rect(300).expect("the OS holds the popup's rect");
    assert!(
        (rect.x - 1919.0).abs() < 0.01 && (rect.y - 1079.0).abs() < 0.01,
        "popup must sit at the hidden placement while its workspace is hidden"
    );
}

#[test]
fn discover_listed_windows_skips_app_identities_when_all_windows_tracked() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let calls_after_create = handle.app_identities_calls();

    // Steady-state 2 s sweep with all windows already tracked: 0 identity asks.
    sm.force_window_sweep_for_test();
    sm.on_tick();
    assert_eq!(
        handle.app_identities_calls(),
        calls_after_create,
        "steady-state sweep must not call app_identities when every window is tracked"
    );

    // Inject an untracked window on pid 77: full discovery runs at 10 s and
    // batches app_identities once for [77].
    handle.inject_running_app(77);
    handle.inject_window(77, 300);
    sm.on_tick_at(std::time::Instant::now() + std::time::Duration::from_secs(10));
    assert_eq!(
        handle.app_identities_calls() - calls_after_create,
        1,
        "discovery sweep must batch app_identities once when untracked windows exist"
    );
    assert!(sm.store.contains(300));
}

#[test]
fn periodic_sweep_throttles_running_app_pids_to_10s_while_polling_known_pids_every_2s() {
    let (mut sm, handle) = setup_with_handle(1);
    let calls_after_boot = handle.running_app_pids_calls();
    assert_eq!(
        calls_after_boot, 1,
        "bootstrap runs initial running_app_pids"
    );

    // Seed an unobserved running app (pid 88) and a new window on already-observed pid 42.
    handle.inject_running_app(88);
    handle.inject_window(88, 300);
    handle.inject_window(42, 201);

    let t0 = std::time::Instant::now();
    // 2s, 4s, 6s, 8s sweeps: running_app_pids is NOT called, but known pid 42 polls.
    sm.on_tick_at(t0 + std::time::Duration::from_secs(2));
    assert_eq!(handle.running_app_pids_calls(), calls_after_boot);
    assert!(
        sm.store.contains(201),
        "known/observed pid 42 must still discover windows on 2 s sweep"
    );
    assert!(
        !sm.store.contains(300),
        "unobserved pid 88 waits for 10 s safety net"
    );

    for secs in [4, 6, 8] {
        sm.on_tick_at(t0 + std::time::Duration::from_secs(secs));
        assert_eq!(handle.running_app_pids_calls(), calls_after_boot);
        assert!(!sm.store.contains(300));
    }

    // At >= 10s, running_app_pids runs once and discovers pid 88's window 300.
    sm.on_tick_at(t0 + std::time::Duration::from_secs(11));
    assert_eq!(handle.running_app_pids_calls(), calls_after_boot + 1);
    assert!(sm.store.contains(300));
}

#[test]
fn app_launched_and_app_activated_discover_immediately_without_waiting_10s() {
    let (tx, rx) = mpsc::sync_channel(64);
    let adapter = make_adapter(1);
    let handle = crate::adapter_test::TestHandle::new(adapter);
    let mut sm = crate::state::StateManager::new(
        tx,
        crate::config::Settings::default(),
        test_dispatcher(),
        Box::new(handle.shared()),
        crate::ui::UiHandle::noop(),
        vec![],
    );
    let calls_after_boot = handle.running_app_pids_calls();
    assert!(!handle.observers().contains(&88));
    assert!(!handle.observers().contains(&99));

    // AppLaunched attaches observer, polls pid 88 immediately, and queues WindowCreated.
    handle.inject_running_app(88);
    handle.inject_window(88, 301);
    sm.on_app_launched(88);
    assert_eq!(handle.running_app_pids_calls(), calls_after_boot);
    assert!(handle.observers().contains(&88));
    assert!(sm.store.contains(301));
    assert!(rx
        .try_iter()
        .any(|ev| matches!(ev, crate::event_loop::DaemonEvent::WindowCreated(301, 88))));

    // AppActivated polls and routes pid 99 immediately without waiting 10 s.
    handle.inject_running_app(99);
    handle.inject_window(99, 302);
    sm.on_app_activated_at(99, std::time::Instant::now());
    assert_eq!(handle.running_app_pids_calls(), calls_after_boot);
    assert!(handle.observers().contains(&99));
    assert!(sm.store.contains(302));
    assert!(sm.workspaces[0].find_window(302).is_some());
}

#[test]
fn on_app_terminated_retires_multi_window_pid_synchronously_when_event_tx_full() {
    use pengwm_core::command::BarMessage;
    use pengwm_core::tree::Direction;
    use pengwm_core::workspace::PendingKind;

    let (tx, _rx) = mpsc::sync_channel(2);
    let (bar_tx, bar_rx) = mpsc::sync_channel(64);
    let adapter = make_adapter(2);
    let handle = crate::adapter_test::TestHandle::new(adapter);
    let mut sm = crate::state::StateManager::new(
        tx.clone(),
        crate::config::Settings::default(),
        test_dispatcher(),
        Box::new(handle.shared()),
        crate::ui::UiHandle::from_channel(bar_tx),
        vec![],
    );
    sm.displays.set_max_tiles(2);

    // Pid 42 owns tiled 100 (left tile) and pid 99 owns tiled 400 (right tile) on ws 0.
    sm.on_window_created(100, 42);
    handle.inject_window(99, 400);
    sm.on_window_created(400, 99);
    // Pid 42 also owns pending overflow 200 (ahead of surviving pid 99's pending 300)
    // and popup 201 on ws 0.
    sm.on_window_created(200, 42);
    handle.inject_window(99, 300);
    sm.on_window_created(300, 99);
    handle.inject_window(42, 201);
    handle.inject_window_kind(201, crate::adapter::WindowClass::Dialog);
    handle.inject_rect(201, Rect::new(500.0, 500.0, 400.0, 300.0));
    sm.on_window_created(201, 42);

    // Switch display 2 to ws 2, put display 2 in Space limbo, and admit pid 42's 202
    // onto hidden ws 1 (homed on monitor 2) so SpaceGate holds a deferred hide for 202.
    sm.on_command(
        Command::FocusDisplay {
            direction: Direction::Right,
        },
        None,
    );
    sm.on_command(Command::Workspace { id: 3 }, None);
    sm.on_command(
        Command::FocusDisplay {
            direction: Direction::Left,
        },
        None,
    );
    handle.set_first_desktop(2, false);
    sm.refresh_space_gate_for_test();
    handle.inject_window(42, 202);
    sm.store.register(202, 42);
    sm.admit_window(202, 1, PendingKind::Explicit);
    assert!(
        sm.space_gate.has_deferred_hide(202),
        "precondition: deferred hide armed for 202"
    );

    // Arm active drag and LayoutWriter state for 100.
    assert!(sm.layout_writer.has_state_for_test(100));
    let drag_now = std::time::Instant::now() + std::time::Duration::from_secs(1);
    begin_pointer_drag(&mut sm, &handle, 100, drag_now);
    let target_rect = sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&400];
    handle.inject_rect(100, target_rect);
    sm.on_window_moved_at(100, target_rect, drag_now);
    assert!(!sm.drag.is_idle());

    // Drain any existing events, then fill event_tx completely so try_send would fail.
    while _rx.try_recv().is_ok() {}
    while tx
        .try_send(crate::event_loop::DaemonEvent::DisplayReconfigured)
        .is_ok()
    {}
    assert!(matches!(
        tx.try_send(crate::event_loop::DaemonEvent::DisplayReconfigured),
        Err(mpsc::TrySendError::Full(_))
    ));
    while bar_rx.try_recv().is_ok() {}
    handle.clear_forgotten_for_test();
    let writes_before = handle.writes();

    sm.on_app_terminated(42);

    // All of pid 42's windows are retired synchronously with zero orphaned entries.
    for wid in [100, 200, 201, 202] {
        assert!(!sm.store.contains(wid), "window {wid} must be untracked");
        assert!(
            sm.workspaces.iter().all(|ws| !ws.owns(wid)),
            "window {wid} must not remain in any workspace"
        );
        assert!(
            !sm.space_gate.has_deferred_hide(wid),
            "window {wid} must have no deferred hide"
        );
        assert!(
            !sm.layout_writer.has_state_for_test(wid),
            "window {wid} must have no LayoutWriter state"
        );
        assert!(
            handle.forgotten().contains(&wid),
            "forget_window must be called for {wid}"
        );
    }
    assert!(sm.store.windows_for(42).is_none());
    assert!(sm.drag.is_idle(), "matching drag state must be cleared");
    assert!(!handle.observers().contains(&42));
    assert!(handle.forgotten_pids().iter().any(|&(p, _)| p == 42));

    // Surviving app's overflow window 300 promoted into freed slot, and apply_layout
    // ran exactly once on ws 0 (updating 400 and placing 300 = 2 writes).
    assert!(sm.workspaces[0].find_window(300).is_some());
    assert!(sm.workspaces[0].find_window(400).is_some());
    assert_eq!(
        handle.writes() - writes_before,
        2,
        "apply_layout must run once for affected visible ws 0"
    );

    let bar_publishes = bar_rx
        .try_iter()
        .filter(|m| matches!(m, BarMessage::State(_)))
        .count();
    assert_eq!(bar_publishes, 1, "publish_bar_state must run once");
}

#[test]
fn unmanageable_windows_never_enter_store_and_get_pruned() {
    let (mut sm, handle) = setup_with_handle(1);
    handle.inject_window(42, 301);
    handle.inject_window_kind(301, crate::adapter::WindowClass::Sheet);
    handle.inject_window(42, 302);
    handle.inject_window_kind(302, crate::adapter::WindowClass::Unknown);

    sm.on_window_created(301, 42);
    sm.on_window_created(302, 42);

    assert!(!sm.store.contains(301), "Sheet must not enter WindowStore");
    assert!(
        !sm.store.contains(302),
        "Unknown must not enter WindowStore"
    );
    assert!(sm
        .workspaces
        .iter()
        .all(|ws| !ws.owns(301) && !ws.owns(302)));

    sm.force_window_sweep_for_test();
    sm.on_tick();
    let pruned = handle.pruned();
    assert!(
        pruned.contains(&301) && pruned.contains(&302),
        "cached elements for unmanageable windows must be evicted by prune_untracked_elements: {pruned:?}"
    );
}

#[test]
fn pre_registered_unmanageable_window_from_app_launch_is_unregistered_and_pruned() {
    let (mut sm, handle) = setup_with_handle(1);
    handle.inject_window(77, 401);
    handle.inject_window_kind(401, crate::adapter::WindowClass::Sheet);

    // `on_app_launched` pre-registers discovered windows before `WindowCreated`
    // routes them; rejecting an unmanageable class must clear that pre-registration.
    sm.on_app_launched(77);
    sm.on_window_created(401, 77);

    assert!(
        !sm.store.contains(401),
        "pre-registered unmanageable window must be unregistered on rejection"
    );
    sm.force_window_sweep_for_test();
    sm.on_tick();
    assert!(
        handle.pruned().contains(&401),
        "unregistered unmanageable window must be pruned by prune_untracked_elements"
    );
}

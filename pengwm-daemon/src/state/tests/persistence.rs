use std::time::Duration;

use super::super::session;
use super::common::*;

fn tmp_session_path(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("pengwm-persistence-test-{}.toml", name))
}

#[test]
fn the_seatbelt_returns_the_rediscovered_window() {
    // The seatbelt is the most current fact about a window: the
    // rediscovered window returns to where it *was this session*,
    // never the active-workspace fallback.
    let (mut sm, handle) = setup_with_handle(1);
    handle.inject_bundle_id(42, "com.test".into());
    handle.inject_title(100, "W100".into());
    sm.on_window_created(100, 42);
    assert!(sm.workspaces[0].find_window(100).is_some());

    // The loss the seatbelt exists for: the store drops the window
    // without a destroy funnel (a misjudgment path), then it is
    // rediscovered.
    sm.store.unregister(100);
    sm.workspaces[0].remove_window(100);
    sm.on_window_created(100, 42);

    assert!(
        sm.workspaces[0].find_window(100).is_some(),
        "the rediscovered window must return to its last workspace (the seatbelt)"
    );
}

#[test]
fn a_fresh_window_routes_by_config_then_active_workspace() {
    // ADR-0005: a birth is a birth. A window the seatbelt has never
    // seen (no placement change noted for it) routes through config
    // routing and the active workspace — never a remembered home.
    let (mut sm, handle) = setup_with_handle(1);
    handle.inject_bundle_id(42, "com.test".into());
    handle.inject_title(300, "T300".into());

    sm.on_window_created(300, 42);

    assert!(
        sm.workspaces[0].find_window(300).is_some(),
        "the unconfigured new window takes the active workspace"
    );
}

#[test]
fn projection_includes_parked_and_excludes_unrouted_and_popups() {
    // The snapshot reads the seatbelt, not the trees: a parked (minimized)
    // window keeps its home — the gap the quit-time rescan had — while
    // never-routed windows and popups are excluded.
    let (mut sm, handle) = setup_with_handle(1);
    handle.inject_bundle_id(42, "com.test".into());
    handle.inject_title(100, "T100".into());

    sm.on_window_created(100, 42);
    // Move to a hidden workspace: the seatbelt follows.
    sm.move_focused_to_workspace(1);
    // Park it: the seatbelt record is refreshed while the identity is
    // readable, then the window leaves the tree.
    sm.on_window_hidden(100);
    assert!(sm.store.is_parked(100), "precondition: 100 is parked");

    let placements = sm.capture_placements();
    assert_eq!(
        placements.len(),
        1,
        "exactly one record: the parked window (200 was never routed)"
    );
    assert_eq!(placements[0].workspace, sm.workspaces[1].name);
    assert_eq!(placements[0].bundle.as_deref(), Some("com.test"));
    assert_eq!(placements[0].title.as_deref(), Some("T100"));
}

#[test]
fn save_session_round_trip_persists_without_rehoming() {
    // ADR-0005: placements are projected into the snapshot and round-trip
    // through the file — but the next boot never consumes them. The
    // reloaded record stays on disk as diagnostic data while the new
    // window routes by config, then the active workspace.
    let (mut sm, handle) = setup_with_handle(1);
    handle.inject_bundle_id(42, "com.test".into());
    handle.inject_title(100, "T100".into());
    sm.on_window_created(100, 42);
    sm.move_focused_to_workspace(1);

    let path = tmp_session_path("round-trip");
    let _ = std::fs::remove_file(&path);
    sm.save_session(&path).expect("session saves");

    let loaded = session::load_from(&path).expect("session loads back");
    assert_eq!(loaded.placements.len(), 1);
    assert_eq!(loaded.placements[0].workspace, sm.workspaces[1].name);

    // The next boot: the same identity is born again and routes as a
    // birth — the saved placement is not consulted.
    let (mut sm2, handle2) = setup_with_handle(1);
    handle2.inject_bundle_id(42, "com.test".into());
    handle2.inject_title(100, "T100".into());
    sm2.on_window_created(100, 42);
    assert!(
        sm2.workspaces[0].find_window(100).is_some(),
        "the new window takes the active workspace, not the saved home"
    );
    assert!(
        sm2.workspaces[1].find_window(100).is_none(),
        "the saved placement must not re-home the new window"
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn tick_drains_a_dirty_session_and_rearms() {
    // Crash survival: a placement change dirties the projection; the
    // tick drains it at most once per interval, then the next change
    // re-arms it. The harness path keeps the user's real file clean.
    let (mut sm, handle) = setup_with_handle(1);
    let path = sm.session_path().to_path_buf();
    let _ = std::fs::remove_file(&path);

    handle.inject_bundle_id(42, "com.test".into());
    handle.inject_title(100, "T100".into());
    sm.on_window_created(100, 42);

    let t0 = std::time::Instant::now();
    sm.on_tick_at(t0);
    assert!(!path.exists(), "nothing written before the interval");

    let t1 = t0 + super::super::persistence::SESSION_SAVE_INTERVAL + Duration::from_millis(1);
    sm.on_tick_at(t1);
    let first = session::load_from(&path).expect("the tick drained the dirty session");
    assert_eq!(first.placements.len(), 1);
    assert_eq!(first.placements[0].workspace, sm.workspaces[0].name);

    // The next change is throttled until a full interval later, then persists.
    sm.move_focused_to_workspace(1);
    sm.on_tick_at(t1 + Duration::from_secs(1));
    let throttled = session::load_from(&path).unwrap();
    assert_eq!(throttled.placements[0].workspace, sm.workspaces[0].name);

    let t2 = t1 + super::super::persistence::SESSION_SAVE_INTERVAL + Duration::from_millis(1);
    sm.on_tick_at(t2);
    let second = session::load_from(&path).expect("the second drain persisted the move");
    assert_eq!(second.placements[0].workspace, sm.workspaces[1].name);

    // Clean state does not rewrite on subsequent ticks.
    std::fs::remove_file(&path).unwrap();
    sm.on_tick_at(t2 + super::super::persistence::SESSION_SAVE_INTERVAL + Duration::from_secs(1));
    assert!(!path.exists(), "clean session must not rewrite on tick");
}

#[test]
fn quench_the_wake_repro_end_to_end() {
    // The full shipped behavior, one test: a window moved to a hidden
    // workspace survives sleep *and* gets persisted by the periodic
    // save, so even a crash after the wake resync doesn't lose it.
    let (mut sm, handle) = setup_with_handle(1);
    handle.inject_bundle_id(42, "com.test".into());
    handle.inject_title(100, "T100".into());
    sm.on_window_created(100, 42);
    sm.move_focused_to_workspace(1);
    handle.unlist_window(42, 100);

    let mut now = std::time::Instant::now();
    sm.on_system_woke_at(now);
    sm.drive_wake_resync(now); // resync commits; the discovery loop keeps 100 tracked
    now += crate::state::blackout::WakeState::WAKE_GONE_GRACE + Duration::from_millis(1);
    sm.on_tick_at(now); // post-settle sweep must not judge the hidden member; also drains periodic save

    assert!(sm.workspaces[1].find_window(100).is_some());

    let path = sm.session_path().to_path_buf();
    let loaded = session::load_from(&path).expect("the drained session loads");
    assert!(
        loaded
            .placements
            .iter()
            .any(|p| p.workspace == sm.workspaces[1].name && p.title.as_deref() == Some("T100")),
        "the hidden workspace home is persisted"
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn seatbelt_caps_stale_records_per_pid() {
    // A never-quitting app that churns WindowIds (browsers, Electron) is
    // the one unbounded growth the seatbelt map had: entries die with the
    // pid by design, so the cap is the only bound. The newest records per
    // pid survive — a rediscovery ask's legitimate candidates are always
    // the recent ones.
    let (mut sm, handle) = setup_with_handle(1);
    handle.inject_bundle_id(42, "com.test".into());
    for wid in 300..312u64 {
        handle.inject_window(42, wid);
        handle.inject_title(wid, format!("W{wid}"));
        sm.on_window_created(wid, 42);
        sm.move_focused_to_workspace(1);
        sm.on_window_unlisted(wid);
    }

    let path = sm.session_path().to_path_buf();
    sm.save_session(&path).expect("session saves");
    let loaded = session::load_from(&path).expect("session loads");
    assert!(
        loaded.placements.len() <= 8,
        "the seatbelt caps per-pid tombstone records (got {})",
        loaded.placements.len()
    );
    let _ = std::fs::remove_file(&path);

    handle.inject_window(42, 300);
    sm.on_window_created(300, 42);
    assert!(
        sm.workspaces[0].owns(300),
        "evicted oldest record should route fresh to the active workspace"
    );

    handle.inject_window(42, 311);
    sm.on_window_created(311, 42);
    assert!(
        sm.workspaces[1].owns(311),
        "the most recent placement must survive the cap and return to workspace 1"
    );
}

#[test]
fn confirmed_destroy_deletes_seatbelt_while_unconfirmed_retains_rediscovery() {
    let (mut sm, handle) = setup_with_handle(1);
    handle.inject_bundle_id(42, "com.test".into());
    handle.inject_title(100, "W100".into());
    handle.inject_title(200, "W200".into());

    // Window 100 moves to ws 1, then receives a confirmed OS destroy.
    sm.on_window_created(100, 42);
    sm.move_focused_to_workspace(1);
    assert_eq!(sm.capture_placements().len(), 1);

    sm.on_window_destroyed(100);
    assert!(
        sm.capture_placements().is_empty(),
        "confirmed destroy must delete the seatbelt entry immediately"
    );
    assert!(sm.rediscovery_hint(100, 42).is_none());

    // A same-ID birth routes fresh to the active workspace (ws 0).
    sm.on_window_created(100, 42);
    assert!(sm.workspaces[0].find_window(100).is_some());
    assert!(sm.workspaces[1].find_window(100).is_none());

    // Window 200 moves to ws 1, then suffers an unconfirmed untrack (listing-diff).
    sm.on_window_created(200, 42);
    sm.move_focused_to_workspace(1);
    sm.on_window_unlisted(200);
    assert!(
        sm.rediscovery_hint(200, 42).is_some(),
        "unconfirmed untrack retains seatbelt entry"
    );
    assert!(sm
        .capture_placements()
        .iter()
        .any(|p| p.title.as_deref() == Some("W200") && p.workspace == sm.workspaces[1].name));

    // Rediscovery returns 200 to ws 1.
    sm.on_window_created(200, 42);
    assert!(sm.workspaces[1].find_window(200).is_some());
}

#[test]
fn confirmed_destroy_after_unconfirmed_untrack_deletes_stale_seatbelt() {
    let (mut sm, handle) = setup_with_handle(1);
    handle.inject_bundle_id(42, "com.test".into());
    handle.inject_title(300, "W300".into());

    sm.on_window_created(300, 42);
    sm.move_focused_to_workspace(1);

    // Unconfirmed untrack removes 300 from WindowStore but retains seatbelt.
    sm.on_window_unlisted(300);
    assert!(!sm.store.contains(300));
    assert!(sm.rediscovery_hint(300, 42).is_some());

    // Delayed confirmed OS destroy arrives after 300 already left WindowStore:
    // it must still delete the stale seatbelt entry.
    sm.on_window_destroyed(300);
    assert!(
        sm.rediscovery_hint(300, 42).is_none(),
        "delayed confirmed destroy must delete retained seatbelt entry"
    );
    assert!(sm.capture_placements().is_empty());

    // A same-ID fresh birth routes to the active workspace (ws 0), not dead ws 1.
    sm.on_window_created(300, 42);
    assert!(sm.workspaces[0].find_window(300).is_some());
    assert!(sm.workspaces[1].find_window(300).is_none());
}

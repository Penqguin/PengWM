use super::*;
use pengwm_core::workspace::Workspace;
use std::time::Duration;

fn ws_with(ids: &[WindowId]) -> Vec<Workspace> {
    let mut ws = Workspace::new("ws".into(), 1, (0, 0), (1920, 1080));
    for &id in ids {
        ws.add_window(id, None);
    }
    vec![ws]
}

fn ws_with_windows(ids: &[WindowId]) -> Vec<Workspace> {
    ws_with(ids)
}

#[test]
fn register_and_lookup() {
    let mut r = WindowStore::new();
    r.register(10, 42);
    assert_eq!(r.pid_for(10), Some(42));
    assert_eq!(r.windows_for(42), Some(&[10][..]));
    assert_eq!(r.len(), 1);
}

#[test]
fn register_idempotent() {
    let mut r = WindowStore::new();
    r.register(10, 42);
    r.register(10, 42);
    assert_eq!(r.windows_for(42).unwrap().len(), 1);
}

#[test]
fn unregister_removes_both_maps() {
    let mut r = WindowStore::new();
    r.register(10, 42);
    r.register(20, 42);
    r.unregister(10);
    assert!(!r.contains(10));
    assert_eq!(r.windows_for(42), Some(&[20][..]));
}

#[test]
fn remove_pid_clears_all() {
    let mut r = WindowStore::new();
    r.register(10, 42);
    r.register(20, 42);
    let removed = r.remove_pid(42);
    assert_eq!(removed.len(), 2);
    assert!(r.is_empty());
}

#[test]
fn park_and_reveal_roundtrip() {
    let mut wss = ws_with(&[10, 20]);
    let mut r = WindowStore::new();
    r.register(10, 42);
    r.register(20, 42);
    let idx = r.park(10, &wss, ParkReason::Hide).unwrap();
    assert_eq!(idx, 0);
    assert!(r.is_hidden(10));
    // Tree removal is the caller's job.
    assert!(wss[0].find_window(10).is_some());
    wss[0].remove_window(10);
    assert!(wss[0].find_window(10).is_none());
    let remembered = r.reveal(10).unwrap();
    assert_eq!(remembered.idx, 0);
    assert!(!remembered.popup);
    assert!(!r.is_hidden(10));
}

#[test]
fn pending_delegates_to_hidden() {
    let wss = ws_with(&[1, 2]);
    let mut r = WindowStore::new();
    r.register(1, 42);
    r.register(2, 42);
    let hidden = HashMap::from([(1, true)]);
    let (to_hide, to_show) = r.pending_for_reconcile(&wss, &hidden);
    assert_eq!(to_hide, vec![1]);
    assert!(to_show.is_empty());
}

#[test]
fn park_window_remembers_idx_without_mutating_tree() {
    let workspaces = ws_with_windows(&[10, 20]);
    let mut t = WindowStore::new();
    t.register(10, 42);
    t.register(20, 42);
    let idx = t.park(10, &workspaces, ParkReason::Hide).unwrap();
    assert_eq!(idx, 0);
    assert!(workspaces[0].find_window(10).is_some());
    assert!(t.is_hidden(10));
}

#[test]
fn park_window_returns_none_when_not_tiled() {
    let workspaces = ws_with_windows(&[10]);
    let mut t = WindowStore::new();
    assert!(t.park(99, &workspaces, ParkReason::Hide).is_none());
    assert!(!t.is_hidden(99));
}

#[test]
fn take_hidden_returns_remembered_and_clears() {
    let mut t = WindowStore::new();
    t.park_insert(10, 2);
    assert_eq!(t.reveal(10).map(|e| e.idx), Some(2));
    assert!(!t.is_hidden(10));
}

#[test]
fn popup_hidden_entries_roundtrip_with_kind() {
    let mut t = WindowStore::new();
    t.park_insert_popup(10, 1);
    let entry = t.reveal(10).unwrap();
    assert_eq!(entry.idx, 1);
    assert!(entry.popup, "popup kind survives the parked map");
}

#[test]
fn fullscreen_parking_roundtrips_with_reason() {
    let mut wss = ws_with(&[10]);
    let mut t = WindowStore::new();
    t.register(10, 42);
    let idx = t.park(10, &wss, ParkReason::Fullscreen).unwrap();
    assert_eq!(idx, 0);
    assert!(t.is_fullscreen_parked(10));
    assert!(!t.is_hidden(10));
    assert!(t.is_parked(10));
    wss[0].remove_window(10);
    let entry = t.reveal(10).unwrap();
    assert_eq!(entry.idx, 0);
    assert!(!entry.popup);
    assert_eq!(entry.reason, ParkReason::Fullscreen);
    assert!(t.fullscreen_parked().is_empty());
}

#[test]
fn upgrade_to_hide_moves_the_park_reason() {
    let mut t = WindowStore::new();
    t.fullscreen_park_insert(10, 3);
    t.upgrade_park_to_hide(10);
    assert!(!t.is_fullscreen_parked(10));
    assert!(t.is_hidden(10));
    assert!(
        t.reveal(10)
            .is_some_and(|e| e.idx == 3 && e.reason == ParkReason::Hide),
        "idx survives the upgrade"
    );
}

#[test]
fn upgrade_to_hide_never_promotes_a_hidden_window() {
    let mut t = WindowStore::new();
    t.park_insert(10, 1);
    t.upgrade_park_to_hide(10);
    let entry = t.reveal(10).unwrap();
    assert_eq!(entry.reason, ParkReason::Hide);
}

#[test]
fn fullscreen_parked_snapshot_is_scoped_to_the_reason() {
    let mut t = WindowStore::new();
    t.fullscreen_park_insert(10, 0);
    t.park_insert(20, 0);
    let snapshot = t.fullscreen_parked();
    assert_eq!(snapshot, vec![10]);
    assert!(t.is_parked(20));
}

#[test]
fn pending_to_hide_when_predicate_says_hidden_and_tiled() {
    let workspaces = ws_with_windows(&[1, 2]);
    let mut pids = WindowStore::new();
    pids.register(1, 42);
    pids.register(2, 42);
    let is_hidden = HashMap::from([(1, true)]);
    let (to_hide, to_show) = pids.pending_for_reconcile(&workspaces, &is_hidden);
    assert_eq!(to_hide, vec![1]);
    assert!(to_show.is_empty());
}

#[test]
fn pending_to_show_when_hidden_map_has_entry_but_predicate_says_visible() {
    let workspaces = ws_with_windows(&[2]);
    let mut pids = WindowStore::new();
    pids.register(1, 42);
    pids.register(2, 42);
    pids.park_insert(1, 0);
    let is_hidden = HashMap::new();
    let (to_hide, to_show) = pids.pending_for_reconcile(&workspaces, &is_hidden);
    assert!(to_hide.is_empty());
    assert_eq!(to_show, vec![1]);
}

#[test]
fn fullscreen_parked_windows_never_enter_the_hidden_reveal_set() {
    let workspaces = ws_with_windows(&[]);
    let mut pids = WindowStore::new();
    pids.register(1, 42);
    pids.fullscreen_park_insert(1, 0);
    let is_hidden = HashMap::new();
    let (to_hide, to_show) = pids.pending_for_reconcile(&workspaces, &is_hidden);
    assert!(to_hide.is_empty());
    assert!(
        to_show.is_empty(),
        "fullscreen exit is the probe's job, not the hidden reconcile"
    );
}

#[test]
fn pending_hides_all_windows_when_app_hidden() {
    let workspaces = ws_with_windows(&[10, 20]);
    let mut pids = WindowStore::new();
    pids.register(10, 42);
    pids.register(20, 42);
    let is_hidden = HashMap::from([(10, true), (20, true)]);
    let (to_hide, _) = pids.pending_for_reconcile(&workspaces, &is_hidden);
    assert_eq!(to_hide.len(), 2);
}

#[test]
fn should_reconcile_debounces_by_interval() {
    let now = Instant::now();
    let mut t = WindowStore::with_last_reconcile(now);
    assert!(!t.should_reconcile(now));
    assert!(t.should_reconcile(now + Duration::from_secs(2)));
    assert!(!t.should_reconcile(now + Duration::from_secs(2) + Duration::from_millis(100)));
}

#[test]
fn verdict_first_call_wins() {
    let mut r = WindowStore::new();
    r.note_routed(10, RoutingVerdict::Untracked);
    r.note_routed(10, RoutingVerdict::Tiled);
    assert_eq!(r.routing_verdict(10), Some(RoutingVerdict::Untracked));
    assert!(r.is_untracked(10));
}

#[test]
fn verdict_clears_on_unregister_and_re_register() {
    let mut r = WindowStore::new();
    r.register(10, 42);
    r.note_routed(10, RoutingVerdict::Popup);
    r.unregister(10);
    assert_eq!(r.routing_verdict(10), None, "dead windows forget");
    // A re-created window id re-classifies: seeded entry must not leak.
    r.register(10, 42);
    assert_eq!(r.routing_verdict(10), None);
}

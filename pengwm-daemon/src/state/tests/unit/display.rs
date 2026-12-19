use super::*;
use crate::adapter::{DisplayInfo, OsAdapter};
use crate::adapter_test::TestAdapter;
use pengwm_core::workspace::Workspace;

fn test_displays_one() -> Vec<DisplayInfo> {
    vec![DisplayInfo {
        id: 1,
        origin: (0, 0),
        size: (1920, 1080),
    }]
}

fn test_displays_two() -> Vec<DisplayInfo> {
    vec![
        DisplayInfo {
            id: 1,
            origin: (0, 0),
            size: (1920, 1080),
        },
        DisplayInfo {
            id: 2,
            origin: (1920, 0),
            size: (1920, 1080),
        },
    ]
}

fn entries_two() -> Vec<WorkspaceEntry> {
    vec![
        WorkspaceEntry {
            name: "a".into(),
            apps: vec![],
            monitor: None,
            autostart: vec![],
        },
        WorkspaceEntry {
            name: "b".into(),
            apps: vec![],
            monitor: None,
            autostart: vec![],
        },
    ]
}

#[test]
fn init_workspaces_creates_global_pool() {
    let mut ds = DisplaySet::new(entries_two());
    let mut wss = Vec::new();
    ds.init_workspaces(&mut wss, &test_displays_two(), 1);
    // One tree per entry globally; output i shows entry i.
    assert_eq!(wss.len(), 2);
    assert_eq!(wss[0].monitor_id, 1);
    assert_eq!(wss[1].monitor_id, 2);
    assert_eq!(ds.active.get(&1), Some(&0));
    assert_eq!(ds.active.get(&2), Some(&1));
    assert_eq!(ds.focused_output(), Some(1));
}

#[test]
fn sync_seats_a_newly_live_output_with_the_first_hidden_workspace() {
    let mut ds = DisplaySet::new(entries_two());
    let mut wss: Vec<Workspace> = Vec::new();
    ds.init_workspaces(&mut wss, &test_displays_one(), 1);
    assert_eq!(wss.len(), 2);

    let mut adapter = TestAdapter::new();
    adapter.displays = test_displays_two();
    // One display shows entry 0; entry 1 is hidden → the new output
    // shows it, re-pointed at real geometry.
    let sync = ds.sync(
        &mut wss,
        &adapter.active_displays(),
        adapter.primary_display_id(),
    );
    assert_eq!(sync.shown, vec![1]);
    assert!(sync.hidden.is_empty());
    assert_eq!(ds.active.get(&2), Some(&1));
    assert_eq!(wss[1].monitor_id, 2);
    assert_eq!(wss[1].monitor_size(), (1920, 1080));
    assert_eq!(wss[1].monitor_origin(), (1920, 0));
}

#[test]
fn sync_skips_an_output_beyond_the_pool() {
    let mut ds = DisplaySet::new(entries_two());
    let mut wss: Vec<Workspace> = Vec::new();
    ds.init_workspaces(&mut wss, &test_displays_two(), 1);
    let mut adapter = TestAdapter::new();
    adapter.displays = vec![
        DisplayInfo {
            id: 1,
            origin: (0, 0),
            size: (1920, 1080),
        },
        DisplayInfo {
            id: 2,
            origin: (1920, 0),
            size: (1920, 1080),
        },
        DisplayInfo {
            id: 3,
            origin: (3840, 0),
            size: (1920, 1080),
        },
    ];
    // Both workspaces are already visible; display 3 gets no seat rather
    // than claiming one whose output is another display.
    let sync = ds.sync(
        &mut wss,
        &adapter.active_displays(),
        adapter.primary_display_id(),
    );
    assert!(sync.is_noop());
    assert!(!ds.active.contains_key(&3));
}

#[test]
fn sync_heals_a_removal_whose_event_was_lost() {
    let mut ds = DisplaySet::new(entries_two());
    let mut wss: Vec<Workspace> = Vec::new();
    ds.init_workspaces(&mut wss, &test_displays_two(), 1);
    // Display 2 showed entry 1; it vanished without any event reaching
    // us — sync drifts only on the live display list.
    let mut adapter = TestAdapter::new();
    adapter.displays = test_displays_one();
    ds.set_focused_output(2);
    let sync = ds.sync(
        &mut wss,
        &adapter.active_displays(),
        adapter.primary_display_id(),
    );
    assert!(wss.iter().all(|ws| ws.monitor_id == 1));
    assert_eq!(wss.len(), 2);
    assert!(!ds.active.contains_key(&2));
    // Entry 1 was visible on removed output 2 → now hidden.
    assert_eq!(sync.hidden, vec![1]);
    assert!(sync.repark.contains(&1));
    assert!(sync.relayout.contains(&0));
    // Focus follows the crash-free primary.
    assert_eq!(ds.focused_output(), Some(1));
}

#[test]
fn sync_heals_a_resize() {
    let mut ds = DisplaySet::new(entries_two());
    let mut wss: Vec<Workspace> = Vec::new();
    ds.init_workspaces(&mut wss, &test_displays_two(), 1);
    let mut adapter = TestAdapter::new();
    adapter.displays = vec![
        DisplayInfo {
            id: 1,
            origin: (0, 0),
            size: (2560, 1440),
        },
        DisplayInfo {
            id: 2,
            origin: (2560, 0),
            size: (1920, 1080),
        },
    ];
    let sync = ds.sync(
        &mut wss,
        &adapter.active_displays(),
        adapter.primary_display_id(),
    );
    assert_eq!(wss[0].monitor_size(), (2560, 1440));
    assert_eq!(wss[1].monitor_size(), (1920, 1080));
    assert!(!sync.is_noop());
    assert!(sync.relayout.contains(&0));
}

#[test]
fn sync_is_noop_when_the_topology_already_matches() {
    let mut ds = DisplaySet::new(entries_two());
    let mut wss: Vec<Workspace> = Vec::new();
    ds.init_workspaces(&mut wss, &test_displays_two(), 1);
    let mut adapter = TestAdapter::new();
    adapter.displays = test_displays_two();
    let sync = ds.sync(
        &mut wss,
        &adapter.active_displays(),
        adapter.primary_display_id(),
    );
    assert!(sync.is_noop());
    assert_eq!(sync.shown.capacity(), 0);
    assert_eq!(sync.hidden.capacity(), 0);
    assert_eq!(sync.repark.capacity(), 0);
    assert_eq!(sync.relayout.capacity(), 0);
}

// -- routing helpers (global pool) --

#[test]
fn resolve_workspace_is_global() {
    let ds = DisplaySet::new(entries_two());
    let wss = vec![
        Workspace::new("a".into(), 1, (0, 0), (1920, 1080)),
        Workspace::new("b".into(), 2, (1920, 0), (1920, 1080)),
    ];
    assert_eq!(ds.resolve_workspace(2, &wss), Some(1));
    assert_eq!(ds.resolve_workspace(1, &wss), Some(0));
    assert_eq!(ds.resolve_workspace(3, &wss), None);
    assert_eq!(ds.resolve_workspace(0, &wss), None);
}

#[test]
fn configured_name_matches_bundle_case_insensitive() {
    let ds = DisplaySet::new(crate::config::default_workspaces());
    let name = ds
        .configured_workspace_name(Some("com.google.Chrome"), None)
        .unwrap();
    assert_eq!(name, "ws-2");
}

#[test]
fn routed_idx_matches_global_name() {
    let ds = DisplaySet::new(crate::config::default_workspaces());
    let wss = vec![
        Workspace::new("ws-1".into(), 1, (0, 0), (1920, 1080)),
        Workspace::new("ws-2".into(), 2, (1920, 0), (1920, 1080)),
    ];
    // Global match: ws-2 lives on output 2, still routed there.
    let idx = ds.routed_workspace_idx(&wss, Some("com.apple.Safari"), None);
    assert_eq!(idx, Some(1));
}

#[test]
fn active_idx_prefers_focused_output_and_falls_back_to_first_active_seat() {
    let mut ds = DisplaySet::new(crate::config::default_workspaces());
    let mut wss = Vec::new();
    ds.init_workspaces(&mut wss, &test_displays_two(), 1);
    assert_eq!(ds.active_workspace_idx(&wss), 0);

    ds.set_focused_output(2);
    assert_eq!(ds.active_workspace_idx(&wss), 1);

    // Unresolvable focused_output falls back to the first active seat.
    ds.set_focused_output(999);
    assert_eq!(ds.active_workspace_idx(&wss), 0);
}

// -- switch decisions (global pool pull/swap) --

#[test]
fn plan_switch_pulls_hidden() {
    let mut ds = DisplaySet::new(entries_two());
    let mut wss = Vec::new();
    ds.init_workspaces(&mut wss, &test_displays_one(), 1);
    // One output shows 0; 1 is hidden → pull hides 0, shows 1.
    let dec = ds
        .plan_switch(1, &mut wss, &test_displays_one(), false)
        .unwrap();
    assert_eq!(dec.show, 1);
    assert_eq!(dec.hide, Some(0));
    assert_eq!(dec.relayout, Some(1));
    assert_eq!(dec.focus, None, "empty destination answers no focus");
    assert_eq!(ds.active.get(&1), Some(&1));
}

#[test]
fn plan_switch_answers_mru_vs_first() {
    let mut ds = DisplaySet::new(entries_two());
    let mut wss = Vec::new();
    ds.init_workspaces(&mut wss, &test_displays_one(), 1);
    wss[1].add_window(100, None);
    wss[1].add_window(101, None);
    wss[1].focus_window(101);
    let dec = ds
        .plan_switch(1, &mut wss, &test_displays_one(), false)
        .unwrap();
    assert_eq!(dec.focus, Some(101), "default answers MRU");
    // Answer leaves the tree untouched; the caller records it.
    assert_eq!(wss[1].focused_window_id(), Some(101));
    let mut ds2 = DisplaySet::new(entries_two());
    let mut wss2 = Vec::new();
    ds2.init_workspaces(&mut wss2, &test_displays_one(), 1);
    wss2[1].add_window(100, None);
    wss2[1].add_window(101, None);
    wss2[1].focus_window(101);
    let dec = ds2
        .plan_switch(1, &mut wss2, &test_displays_one(), true)
        .unwrap();
    assert_eq!(dec.focus, Some(100), "flag answers spatial-first");
}

#[test]
fn plan_switch_focuses_the_other_output_instead_of_swapping() {
    let mut ds = DisplaySet::new(entries_two());
    let mut wss = Vec::new();
    ds.init_workspaces(&mut wss, &test_displays_two(), 1);
    // Output 1 shows 0, output 2 shows 1. Focused = 1, switch to 1
    // (visible on output 2) → i3 rule: focus moves to output 2, the
    // workspace does not move.
    ds.set_focused_output(1);
    let dec = ds
        .plan_switch(1, &mut wss, &test_displays_two(), false)
        .unwrap();
    assert_eq!(dec.show, 1);
    assert!(dec.hide.is_none(), "nothing to hide: both keep their seats");
    assert!(
        dec.relayout.is_none(),
        "nothing to re-seat: no rect rewrites"
    );
    assert!(dec.focus_only);
    assert_eq!(ds.focused_output(), Some(2));
    // active map and seats are untouched.
    assert_eq!(ds.active.get(&1), Some(&0));
    assert_eq!(ds.active.get(&2), Some(&1));
    assert_eq!(wss[1].monitor_id, 2, "workspace stays home");
    assert_eq!(wss[0].monitor_id, 1);
}

#[test]
fn plan_switch_noop_when_already_shown() {
    let mut ds = DisplaySet::new(entries_two());
    let mut wss = Vec::new();
    ds.init_workspaces(&mut wss, &test_displays_one(), 1);
    assert!(ds
        .plan_switch(0, &mut wss, &test_displays_one(), false)
        .is_none());
    assert!(ds
        .plan_switch(9, &mut wss, &test_displays_one(), false)
        .is_none());
}

#[test]
fn direction_target_resolves_visible_or_first() {
    let mut ds = DisplaySet::new(entries_two());
    let mut wss = Vec::new();
    ds.init_workspaces(&mut wss, &test_displays_two(), 1);
    use pengwm_core::tree::Direction;
    // Two workspaces, two outputs: mon 1 shows 0, mon 2 shows 1.
    // From 0 rightward → visible workspace on monitor 2 (idx 1).
    assert_eq!(
        ds.direction_target(&wss, 0, Direction::Right, &test_displays_two(), |_| true),
        Some(1)
    );
    assert!(ds
        .direction_target(&wss, 0, Direction::Left, &test_displays_two(), |_| true)
        .is_none());
}

#[test]
fn direction_uses_height_for_source_center() {
    // Regression: `from_cy` once used the display width, shifting the
    // source center down whenever width != height. Display 2 sits where
    // only the shifted center reads as "up".
    let ds = DisplaySet::new(entries_two());
    let wss = vec![
        Workspace::new("a".into(), 1, (0, 0), (1920, 1080)),
        Workspace::new("b".into(), 2, (1360, -560), (800, 800)),
    ];
    let lopsided = vec![
        DisplayInfo {
            id: 1,
            origin: (0, 0),
            size: (1920, 1080),
        },
        DisplayInfo {
            id: 2,
            origin: (1360, -560),
            size: (800, 800),
        },
    ];
    use pengwm_core::tree::Direction;
    // True center (960, 540): display 2 is rightward, not up.
    assert!(ds
        .direction_target(&wss, 0, Direction::Up, &lopsided, |_| true)
        .is_none());
    assert_eq!(
        ds.direction_target(&wss, 0, Direction::Right, &lopsided, |_| true),
        Some(1)
    );
}

#[test]
fn direction_target_skips_disallowed_displays_and_allows_escape() {
    let entries = vec![
        WorkspaceEntry {
            name: "a".into(),
            apps: vec![],
            monitor: None,
            autostart: vec![],
        },
        WorkspaceEntry {
            name: "b".into(),
            apps: vec![],
            monitor: None,
            autostart: vec![],
        },
        WorkspaceEntry {
            name: "c".into(),
            apps: vec![],
            monitor: None,
            autostart: vec![],
        },
    ];
    let three_displays = vec![
        DisplayInfo {
            id: 1,
            origin: (0, 0),
            size: (1920, 1080),
        },
        DisplayInfo {
            id: 2,
            origin: (1920, 0),
            size: (1920, 1080),
        },
        DisplayInfo {
            id: 3,
            origin: (3840, 0),
            size: (1920, 1080),
        },
    ];
    let mut ds3 = DisplaySet::new(entries.clone());
    let mut wss3 = Vec::new();
    ds3.init_workspaces(&mut wss3, &three_displays, 1);

    use pengwm_core::tree::Direction;
    // Display 2 (middle) is disallowed: 1 -> Right skips 2 and lands on 3,
    // 3 -> Left skips 2 and lands on 1, and 2 -> Left escapes to 1.
    let allow = |mon: u32| mon != 2;
    assert_eq!(
        ds3.direction_target(&wss3, 0, Direction::Right, &three_displays, allow),
        Some(2)
    );
    assert_eq!(
        ds3.direction_target(&wss3, 2, Direction::Left, &three_displays, allow),
        Some(0)
    );
    assert_eq!(
        ds3.direction_target(&wss3, 1, Direction::Left, &three_displays, allow),
        Some(0)
    );

    // On 2 monitors with display 2 disallowed, 1 -> Right returns None, while 2 -> Left escapes.
    let mut ds2 = DisplaySet::new(entries_two());
    let mut wss2 = Vec::new();
    ds2.init_workspaces(&mut wss2, &test_displays_two(), 1);
    assert_eq!(
        ds2.direction_target(&wss2, 0, Direction::Right, &test_displays_two(), allow),
        None
    );
    assert_eq!(
        ds2.direction_target(&wss2, 1, Direction::Left, &test_displays_two(), allow),
        Some(0)
    );
}

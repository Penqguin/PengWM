//! Topology healing through `StateManager`: `run_topology_sync` (the
//! executor around `DisplaySet::sync`) must make a missed display event a
//! one-sweep exhibit instead of permanent stale geometry. The scenarios
//! below change the adapter's live display list with **no** Monitor event
//! dispatched — what a dropped `try_send`, a before-pass race, or an
//! AirPlay tear-down without a clean RemoveFlag produces — and then heal.

use crate::adapter::DisplayInfo;
use pengwm_core::layout::Rect;

use super::common;

fn display(id: u32, origin: (i32, i32), size: (u32, u32)) -> DisplayInfo {
    DisplayInfo { id, origin, size }
}

#[test]
fn lost_removal_heals_in_one_sync() {
    let (mut sm, handle) = common::setup_with_handle(2);
    // Baseline: output 1 shows entry 0, output 2 shows entry 1; window 300
    // tiles on the second output.
    assert_eq!(sm.displays.active().get(&2), Some(&1));
    sm.on_window_created(300, 42);
    let owner = sm
        .workspaces
        .iter()
        .position(|ws| ws.find_window(300).is_some())
        .expect("window 300 should be tenant somewhere");
    let dead = sm.workspaces[owner].monitor_id;
    if dead == 2 {
        // Park the window on the (soon gone) second display's coordinates.
        handle.inject_rect(300, Rect::new(2200.0, 100.0, 800.0, 500.0));
    }

    // The display list changes with no event: AirPlay display 2 vanishes.
    handle.set_displays(vec![display(1, (0, 0), (1920, 1080))]);

    sm.run_topology_sync();

    assert!(!sm.displays.active().contains_key(&2));
    // The orphaned workspace was remapped to primary…
    assert!(sm.workspaces.iter().all(|ws| ws.monitor_id == 1));
    // …with fresh primary geometry (no stale origin/size survives).
    assert!(sm
        .workspaces
        .iter()
        .all(|ws| ws.monitor_size() == (1920, 1080)));
    // A window that tiled the dead display is parked on the surviving one.
    if dead == 2 {
        let r = handle.rect(300).expect("window 300 keeps a rect");
        assert!(
            r.x + r.width <= 1920.0,
            "parked/stale window must not name dead-display coordinates, got {r:?}"
        );
        assert!(r.y + r.height <= 1080.0, "got {r:?}");
    }
}

#[test]
fn lost_resize_heals_geometry_and_rewrites_windows() {
    let (mut sm, handle) = common::setup_with_handle(2);
    sm.on_window_created(100, 42);
    let launched = sm
        .workspaces
        .iter()
        .position(|ws| ws.find_window(100).is_some())
        .expect("window 100 tenant");

    // Display 1 shrinks (AirPlay resolution change), no event dispatched.
    handle.set_displays(vec![
        display(1, (0, 0), (1280, 800)),
        display(2, (1280, 0), (1920, 1080)),
    ]);

    sm.run_topology_sync();

    assert_eq!(sm.workspaces[launched].monitor_size(), (1280, 800));
    // The window's write targets healed geometry: inside the new bounds.
    let r = handle.rect(100).expect("window 100 keeps a rect");
    assert!(
        r.x >= 0.0 && r.y >= 0.0 && (r.x + r.width) <= 1280.0,
        "got {r:?}"
    );
}

#[test]
fn redisplay_with_unchanged_geometry_is_a_noop() {
    // The before/after double pass of a CG reconfiguration: the same
    // topology re-reported must change nothing and run no machinery.
    let mut sm = common::setup(2);
    sm.run_topology_sync();
    let after = sm.displays.active().clone();
    let ids: Vec<u32> = sm.workspaces.iter().map(|ws| ws.monitor_id).collect();
    sm.run_topology_sync();
    assert_eq!(sm.displays.active(), &after);
    let ids2: Vec<u32> = sm.workspaces.iter().map(|ws| ws.monitor_id).collect();
    assert_eq!(ids, ids2);
}

#[test]
fn heal_preserves_members_and_bounds_on_display_removal() {
    let (mut sm, handle) = common::setup_with_handle(2);
    sm.on_window_created(300, 42);
    sm.on_window_created(400, 42);

    handle.set_displays(vec![display(1, (0, 0), (1920, 1080))]);
    sm.run_topology_sync();

    assert!(!sm.displays.active().contains_key(&2));
    assert!(sm.workspaces.iter().all(|ws| ws.monitor_id == 1));
    assert!(sm
        .workspaces
        .iter()
        .all(|ws| ws.monitor_size() == (1920, 1080)));
    for wid in [300u64, 400] {
        assert!(
            handle.rect(wid).is_some()
                || sm.workspaces.iter().any(|ws| ws.find_window(wid).is_some()),
            "win {wid} must remain managed across display removal"
        );
        if let Some(r) = handle.rect(wid) {
            assert!(
                r.x + r.width <= 1920.0 && r.y + r.height <= 1080.0,
                "win {wid} wrote outside survivor bounds: {r:?}"
            );
        }
    }
}

#[test]
fn heal_stays_consistent_across_replug_burst_and_new_display_id() {
    let (mut sm, handle) = common::setup_with_handle(2);
    sm.on_window_created(300, 42);

    handle.set_displays(vec![display(1, (0, 0), (1920, 1080))]);
    sm.run_topology_sync();
    assert_eq!(sm.displays.active().len(), 1);
    sm.run_topology_sync();
    assert_eq!(sm.displays.active().len(), 1);
    assert!(sm.workspaces.iter().all(|ws| ws.monitor_id == 1));

    // Re-plugged monitor arrives with a fresh CG display ID.
    handle.set_displays(vec![
        display(1, (0, 0), (1920, 1080)),
        display(8, (-1180, 153), (1180, 820)),
    ]);
    sm.run_topology_sync();
    assert_eq!(sm.displays.active().len(), 2);
    assert!(sm.displays.active().contains_key(&8));
}

#[test]
fn empty_display_snapshot_leaves_topology_untouched() {
    let (mut sm, handle) = common::setup_with_handle(2);
    sm.on_window_created(300, 42);
    let names: Vec<String> = sm.workspaces.iter().map(|ws| ws.name.clone()).collect();

    handle.set_displays(vec![]);
    sm.run_topology_sync();

    assert_eq!(
        sm.workspaces
            .iter()
            .map(|ws| ws.name.clone())
            .collect::<Vec<_>>(),
        names,
        "mid-unplug empty display list preserves current workspaces"
    );
}

#[test]
fn repeated_topology_sync_settles_into_noop() {
    let (mut sm, handle) = common::setup_with_handle(2);
    sm.on_window_created(300, 42);

    handle.set_displays(vec![display(1, (0, 0), (1920, 1080))]);
    sm.run_topology_sync();

    let names: Vec<String> = sm.workspaces.iter().map(|ws| ws.name.clone()).collect();
    let active = sm.displays.active().clone();
    for _ in 0..3 {
        sm.run_topology_sync();
        assert_eq!(sm.displays.active(), &active, "settled");
        assert_eq!(
            sm.workspaces
                .iter()
                .map(|ws| ws.name.clone())
                .collect::<Vec<_>>(),
            names,
            "settled"
        );
    }
}

#[test]
fn heal_topology_refreshes_displays_once_per_sync() {
    let (mut sm, handle) = common::setup_with_handle(2);
    sm.on_window_created(300, 42);
    let before = handle.refresh_displays_calls();
    handle.set_displays(vec![display(1, (0, 0), (1920, 1080))]);
    sm.run_topology_sync();
    assert_eq!(
        handle.refresh_displays_calls() - before,
        1,
        "heal_topology must call refresh_displays once and share the snapshot"
    );
}

#[test]
fn display_reconfigured_forces_refresh_and_updates_inset_geometry() {
    let (mut sm, handle) = common::setup_with_handle(1);
    sm.on_window_created(100, 42);
    let before = handle.refresh_displays_calls();

    // Simulate menu-bar auto-hide toggle changing usable origin/height.
    handle.set_displays(vec![display(1, (0, 25), (1920, 1055))]);
    sm.on_display_reconfigured();

    assert_eq!(handle.refresh_displays_calls() - before, 1);
    assert_eq!(sm.workspaces[0].monitor_origin(), (0, 25));
    assert_eq!(sm.workspaces[0].monitor_size(), (1920, 1055));
}

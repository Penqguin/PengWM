use super::*;

fn snap(id: u32, origin: (i32, i32), size: (u32, u32), appkit_inset: f64) -> RawDisplaySnapshot {
    RawDisplaySnapshot {
        id,
        raw_origin: origin,
        raw_size: size,
        appkit_inset,
    }
}

#[test]
fn display_info_struct_size() {
    assert_eq!(std::mem::size_of::<DisplayInfo>(), 20);
}

#[test]
fn display_flag_constants() {
    assert_eq!(kCGDisplayAddFlag, 1);
    assert_eq!(kCGDisplayRemoveFlag, 2);
    assert_eq!(kCGDisplaySetModeFlag, 8);
}

#[test]
fn primary_display_id_function_exists() {
    fn _type_check(_f: fn() -> u32) {}
    _type_check(primary_display_id);
}

#[test]
fn register_hotplug_callback_guard_unregisters_on_drop() {
    let (tx, rx) = mpsc::sync_channel(1);
    let guard = register_hotplug_callback(tx);
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
    drop(guard);
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}

#[test]
fn consistent_top_row_clamps_teach_learned_band_in_resolve() {
    let mut tracker = DisplayGeometryTracker::new();
    let snaps = [snap(1, (0, 0), (1920, 1080), 25.0)];
    assert_eq!(tracker.resolve(&snaps)[0].origin, (0, 25));

    let target = Rect::new(10.0, 25.0, 800.0, 600.0);
    let renormalized = Rect::new(10.0, 55.0, 800.0, 600.0);

    // One observation stays pending; second consistent observation promotes 25 + 30 = 55px.
    tracker.record_top_row_clamp(&snaps, target, renormalized);
    assert_eq!(tracker.resolve(&snaps)[0].origin, (0, 25));

    tracker.record_top_row_clamp(&snaps, target, renormalized);
    let resolved = tracker.resolve(&snaps);
    assert_eq!(resolved[0].origin, (0, 55));
    assert_eq!(resolved[0].size, (1920, 1025));
}

#[test]
fn inconsistent_observations_reset_pending_count() {
    let mut tracker = DisplayGeometryTracker::new();
    let snaps = [snap(1, (0, 0), (1920, 1080), 0.0)];
    let target = Rect::new(10.0, 0.0, 800.0, 600.0);

    tracker.record_top_row_clamp(&snaps, target, Rect::new(10.0, 25.0, 800.0, 600.0));
    tracker.record_top_row_clamp(&snaps, target, Rect::new(10.0, 45.0, 800.0, 600.0));
    assert_eq!(tracker.resolve(&snaps)[0].origin, (0, 0));

    // Second matching 45px observation completes the sequence.
    tracker.record_top_row_clamp(&snaps, target, Rect::new(10.0, 45.0, 800.0, 600.0));
    assert_eq!(tracker.resolve(&snaps)[0].origin, (0, 45));
}

#[test]
fn hide_clamps_and_width_only_pins_clear_pending_and_teach_nothing() {
    let mut tracker = DisplayGeometryTracker::new();
    let snaps = [snap(1, (0, 0), (1920, 1080), 25.0)];
    let target = Rect::new(10.0, 25.0, 800.0, 600.0);

    // Prime 1 pending observation, then interrupt with a 500px hide clamp.
    tracker.record_top_row_clamp(&snaps, target, Rect::new(10.0, 55.0, 800.0, 600.0));
    tracker.record_top_row_clamp(&snaps, target, Rect::new(10.0, 525.0, 800.0, 600.0));
    tracker.record_top_row_clamp(&snaps, target, Rect::new(10.0, 55.0, 800.0, 600.0));
    assert_eq!(
        tracker.resolve(&snaps)[0].origin,
        (0, 25),
        "500px hide clamp must break pending sequence"
    );

    // Width-only pin leaves y untouched: teaches nothing and resets pending.
    tracker.record_top_row_clamp(&snaps, target, Rect::new(10.0, 25.0, 820.0, 600.0));
    tracker.record_top_row_clamp(&snaps, target, Rect::new(10.0, 55.0, 800.0, 600.0));
    assert_eq!(tracker.resolve(&snaps)[0].origin, (0, 25));
}

#[test]
fn multi_display_learns_per_display_and_rejects_cross_display_clamps() {
    let mut tracker = DisplayGeometryTracker::new();
    let snaps = [
        snap(1, (0, 0), (1920, 1080), 25.0),
        snap(2, (1920, 100), (1200, 800), 0.0),
    ];

    // Target on display 2, actual center landed on display 1 -> ignored.
    let t2 = Rect::new(2000.0, 100.0, 800.0, 600.0);
    tracker.record_top_row_clamp(&snaps, t2, Rect::new(100.0, 130.0, 800.0, 600.0));
    tracker.record_top_row_clamp(&snaps, t2, Rect::new(2000.0, 130.0, 800.0, 600.0));
    assert_eq!(tracker.resolve(&snaps)[1].origin, (1920, 100));

    // Second consistent observation on display 2 learns only on display 2.
    tracker.record_top_row_clamp(&snaps, t2, Rect::new(2000.0, 130.0, 800.0, 600.0));
    let resolved = tracker.resolve(&snaps);
    assert_eq!(resolved[0].origin, (0, 25));
    assert_eq!(resolved[1].origin, (1920, 130));
}

#[test]
fn physical_geometry_change_and_disconnect_prune_only_affected_display() {
    let mut tracker = DisplayGeometryTracker::new();
    let initial = [
        snap(1, (0, 0), (1920, 1080), 25.0),
        snap(2, (1920, 0), (1200, 800), 0.0),
    ];
    let t1 = Rect::new(10.0, 25.0, 800.0, 600.0);
    let t2 = Rect::new(1930.0, 0.0, 800.0, 600.0);
    for _ in 0..2 {
        tracker.record_top_row_clamp(&initial, t1, Rect::new(10.0, 55.0, 800.0, 600.0));
        tracker.record_top_row_clamp(&initial, t2, Rect::new(1930.0, 30.0, 800.0, 600.0));
    }
    let before = tracker.resolve(&initial);
    assert_eq!(before[0].origin, (0, 55));
    assert_eq!(before[1].origin, (1920, 30));

    // Display 2 changes size: clears display 2 band, keeps display 1 band.
    let resized = [
        snap(1, (0, 0), (1920, 1080), 25.0),
        snap(2, (1920, 0), (1600, 900), 0.0),
    ];
    let after_resize = tracker.resolve(&resized);
    assert_eq!(after_resize[0].origin, (0, 55));
    assert_eq!(after_resize[1].origin, (1920, 0));

    // Disconnect display 1, then replug: its learned band was pruned.
    tracker.resolve(&[snap(2, (1920, 0), (1600, 900), 0.0)]);
    let replugged = tracker.resolve(&resized);
    assert_eq!(replugged[0].origin, (0, 25));
}

#[test]
fn repeated_stale_targets_after_learning_do_not_double_count_band() {
    let mut tracker = DisplayGeometryTracker::new();
    // Secondary display with 0px AppKit visibleFrame inset but a 30px
    // WindowServer menu bar and 5px outer gap (target.y = 5, actual.y = 30).
    let snaps = [snap(5, (-1135, 0), (1135, 789), 0.0)];
    let stale_target = Rect::new(-1130.0, 5.0, 1125.0, 779.0);
    let clamped_actual = Rect::new(-1130.0, 30.0, 1125.0, 754.0);

    // First two observations learn the exact 30px menu-bar band.
    assert!(!tracker.record_top_row_clamp(&snaps, stale_target, clamped_actual));
    assert!(tracker.record_top_row_clamp(&snaps, stale_target, clamped_actual));
    let first = tracker.resolve(&snaps);
    assert_eq!(first[0].origin, (-1135, 30));
    assert_eq!(first[0].size, (1135, 759));

    // Additional writes sent with the pre-reseat target before `heal_topology`
    // runs must remain idempotent at 30px, never compounding to 55-60px.
    assert!(!tracker.record_top_row_clamp(&snaps, stale_target, clamped_actual));
    assert!(!tracker.record_top_row_clamp(&snaps, stale_target, clamped_actual));
    let second = tracker.resolve(&snaps);
    assert_eq!(second[0].origin, (-1135, 30));
    assert_eq!(second[0].size, (1135, 759));
}

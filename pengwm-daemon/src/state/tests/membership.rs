//! Characterization of transition ordering across membership and placement.

use super::common::*;
use crate::adapter::DisplayInfo;
use pengwm_core::command::Command;
use pengwm_core::tree::Direction;
use pengwm_core::workspace::PendingKind;
use std::time::Duration;

#[test]
fn explicit_transfer_promotes_source_and_preserves_destination_opening_order() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.displays.set_max_tiles(1);
    for id in [100, 200, 300] {
        sm.on_window_created(id, 42);
    }
    sm.workspaces[1].add_window(900, None);
    let order = sm.store.opening_order(100).unwrap();
    sm.transfer_window(0, 1, 100);

    assert!(sm.workspaces[0].find_window(200).is_some());
    assert!(sm.workspaces[0].pending_window(300).is_some());
    assert!(!sm.workspaces[0].owns(100));
    let moved = sm.workspaces[1].pending_window(100).unwrap();
    assert_eq!(moved.kind, PendingKind::Explicit);
    assert_eq!(moved.order, order);
    assert_eq!(
        sm.rediscovery_hint(100, 42).map(|h| h.workspace_idx),
        Some(1)
    );
    assert_eq!(
        handle.rect(200),
        sm.workspaces[0]
            .layout(sm.gap_inner, sm.gap_outer)
            .get(&200)
            .copied(),
        "the freed source slot is promoted and placed during the transfer"
    );
    sm.assert_identity_invariant();
}

#[test]
fn hidden_pending_roundtrip_preserves_captured_intent_and_order() {
    let (mut sm, _) = setup_with_handle(1);
    sm.displays.set_max_tiles(1);
    for id in [100, 200, 300] {
        sm.on_window_created(id, 42);
    }
    let original = sm.workspaces[0].pending_window(200).unwrap();

    assert!(sm.park_hidden_member(200));

    assert!(!sm.workspaces[0].owns(200));
    assert_eq!(sm.store.parked_entry(200).unwrap().pending, Some(original));
    assert_eq!(
        sm.rediscovery_hint(200, 42).map(|h| h.workspace_idx),
        Some(0)
    );
    sm.assert_identity_invariant();

    assert!(sm.return_hidden_member(200));

    assert!(!sm.store.is_parked(200));
    assert_eq!(sm.workspaces[0].pending_window(200), Some(original));
    assert!(sm.workspaces[0].find_window(100).is_some());
    assert!(sm.workspaces[0].pending_window(300).is_some());
    sm.assert_identity_invariant();
}

#[test]
fn detached_overflow_rehomes_while_gated_and_places_only_after_return() {
    let (mut sm, handle) = setup_with_handle(2);
    sm.displays.set_max_tiles(1);
    sm.on_command(
        Command::FocusDisplay {
            direction: Direction::Right,
        },
        None,
    );
    for id in [300, 400, 500] {
        handle.inject_window(42, id);
        sm.on_window_created(id, 42);
    }
    let traveling = sm.workspaces[1].pending_window(400).unwrap();
    sm.on_window_hidden(500);
    handle.set_first_desktop(1, false);
    sm.refresh_space_gate_for_test();
    let writes = handle.writes();
    handle.set_displays(vec![DisplayInfo {
        id: 1,
        origin: (0, 0),
        size: (1920, 1080),
    }]);

    sm.on_monitor_removed(2);

    assert_eq!(sm.workspaces[0].pending_window(400), Some(traveling));
    assert_eq!(sm.store.parked_idx(500), Some(0));
    assert!(sm.workspaces[1].find_window(300).is_some());
    assert_eq!(
        sm.rediscovery_hint(400, 42).map(|h| h.workspace_idx),
        Some(0)
    );
    assert_eq!(
        handle.writes(),
        writes,
        "recovery is bookkeeping while gated"
    );

    handle.set_first_desktop(1, true);
    sm.refresh_space_gate_for_test();
    assert!(sm.workspaces[0].find_window(400).is_some());
    assert!(handle.writes() > writes);
    sm.assert_identity_invariant();
}

#[test]
fn layout_triggered_removal_promotes_pending_and_retires_the_gone_element() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.displays.set_max_tiles(1);
    for id in [100, 200, 300] {
        sm.on_window_created(id, 42);
    }
    sm.os.close_window(100);
    handle.set_fault(100, Fault::Gone);
    let mut now = std::time::Instant::now() + Duration::from_secs(5);
    sm.layout_writer.note_displaced(100, None, now);
    sm.apply_layout_at(0, now);
    now += Duration::from_secs(1);

    sm.apply_layout_at(0, now);

    assert!(!sm.store.contains(100));
    assert!(handle.forgotten().contains(&100));
    assert!(sm.workspaces[0].find_window(200).is_some());
    assert!(sm.workspaces[0].pending_window(300).is_some());
    assert_eq!(
        handle.rect(200),
        sm.workspaces[0]
            .layout(sm.gap_inner, sm.gap_outer)
            .get(&200)
            .copied()
    );
    assert_eq!(
        sm.rediscovery_hint(100, 42).map(|h| h.workspace_idx),
        Some(0),
        "indirect removal retains rediscovery trust"
    );
    sm.assert_identity_invariant();
}

#[test]
fn remove_member_clears_active_drag_state() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let now = std::time::Instant::now() + Duration::from_secs(1);
    let target_rect = sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&200];

    // Drag window 100 onto overlap target 200, then destroy 100.
    begin_pointer_drag(&mut sm, &handle, 100, now);
    handle.inject_rect(100, target_rect);
    sm.on_window_moved_at(100, target_rect, now);
    assert_eq!(sm.drag.drag_window(), Some(100));
    assert_eq!(sm.drag.overlap_target(), Some(200));
    sm.remove_member(100, true);
    assert!(
        sm.drag.is_idle(),
        "removing dragged window must clear active drag state"
    );

    // Re-create 100 (200 is now left tile, 100 is right tile), drag 100 onto
    // overlap target 200, then destroy overlap target 200.
    sm.on_window_created(100, 42);
    let now2 = std::time::Instant::now() + Duration::from_secs(1);
    let target_rect = sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&200];
    begin_pointer_drag(&mut sm, &handle, 100, now2);
    handle.inject_rect(100, target_rect);
    sm.on_window_moved_at(100, target_rect, now2);
    assert_eq!(sm.drag.drag_window(), Some(100));
    assert_eq!(sm.drag.overlap_target(), Some(200));
    sm.remove_member(200, true);
    assert!(
        sm.drag.is_idle(),
        "removing overlap target must clear active drag state"
    );
}

#[test]
fn park_current_member_forgets_layout_writer_pin_state_across_fullscreen() {
    let (mut sm, handle) = setup_with_handle(1);
    // Create 200 first (left tile) and 100 second (right tile) so that when
    // 100 parks and unparks, it returns to the exact same right-tile target.
    sm.on_window_created(200, 42);
    sm.on_window_created(100, 42);
    let expected_tile = sm.workspaces[0]
        .layout(sm.gap_inner, sm.gap_outer)
        .get(&100)
        .copied()
        .unwrap();

    // Drive window 100 into LayoutWriter pin backoff at its tile target.
    handle.set_fault(100, Fault::Pinned);
    handle.displace(100, 500.0, 500.0);
    sm.layout_writer.invalidate(100);
    for _ in 0..3 {
        sm.apply_layout(0);
    }
    let backed_off_writes = handle.writes();
    sm.apply_layout(0);
    assert_eq!(
        handle.writes(),
        backed_off_writes,
        "precondition: window 100 is in pin backoff"
    );

    // Park 100 as fullscreen: LayoutWriter state (including pin_state) must be forgotten.
    handle.inject_fullscreen_window(100);
    sm.on_window_focused(100);
    assert!(sm.store.is_fullscreen_parked(100));
    assert!(
        !sm.layout_writer.has_state_for_test(100),
        "park_current_member must forget LayoutWriter state"
    );

    // Exit fullscreen with the fault cleared and OS rect displaced (fullscreen geometry):
    // 100 returns to the same target rect and must re-tile immediately rather than
    // being skipped by stale pin_state backoff.
    handle.clear_fault(100);
    handle.displace(100, 0.0, 0.0);
    handle.clear_fullscreen_window(100);
    sm.on_fullscreen_exit(100);

    assert!(sm.workspaces[0].find_window(100).is_some());
    assert_eq!(
        handle.rect(100),
        Some(expected_tile),
        "unfullscreened window must re-tile immediately without stale pin backoff"
    );
}

#[test]
fn multi_monitor_apply_layout_on_monitor_2_preserves_drag_hit_testing_on_monitor_1() {
    let (mut sm, handle) = setup_with_handle(2);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);

    // Switch focus to monitor 2 and lay out two windows there.
    sm.on_command(
        Command::FocusDisplay {
            direction: Direction::Right,
        },
        None,
    );
    for id in [300, 400] {
        handle.inject_window(42, id);
        sm.on_window_created(id, 42);
    }
    assert!(sm.workspaces[1].find_window(300).is_some());
    assert!(sm.workspaces[1].find_window(400).is_some());

    // Applying layout on monitor 2 must not clobber drag hit-testing on monitor 1.
    sm.apply_layout(1);

    let now = std::time::Instant::now() + Duration::from_secs(1);
    let target_rect = sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&200];
    begin_pointer_drag(&mut sm, &handle, 100, now);
    handle.inject_rect(100, target_rect);
    sm.on_window_moved_at(100, target_rect, now);
    assert_eq!(sm.drag.drag_window(), Some(100));
    assert_eq!(
        sm.drag.overlap_target(),
        Some(200),
        "drag hit-testing on monitor 1 must resolve target 200 after monitor 2 apply_layout"
    );
}

#[test]
fn magnifying_right_tile_settle_move_does_not_arm_overlap_against_left_tile() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    // Focus right tile (200) and magnify it.
    sm.workspaces[0].focus_window(200);
    sm.on_command(Command::ToggleMagnify, None);
    assert_eq!(sm.workspaces[0].magnified, Some(200));

    let rects = sm.workspaces[0].layout(sm.gap_inner, sm.gap_outer);
    let mag_rect = rects[&200];
    let now = std::time::Instant::now() + Duration::from_secs(1);
    begin_pointer_drag(&mut sm, &handle, 200, now);
    sm.on_window_moved_at(200, mag_rect, now);

    assert!(sm.drag.is_idle());
    assert_eq!(
        sm.drag.overlap_target(),
        None,
        "settle move of magnified right tile must not falsely arm overlap against left tile"
    );
}

use super::*;
use crate::adapter::ClickTarget;
use crate::state::tests::common::{begin_pointer_drag, setup_with_handle};
use pengwm_core::command::Command;
use pengwm_core::layout::{Rect, DISPLACE_GRACE, LAYOUT_EPSILON};
use pengwm_core::LayoutPreset;

#[test]
fn pointer_drag_signal_is_fail_closed_and_transitions_once_per_press() {
    let signal = PointerDragSignal::new();
    assert!(!signal.is_tap_available());

    let gen1 = signal.begin_press();
    assert_eq!(signal.mark_dragged(), Some(gen1));
    assert_eq!(
        signal.mark_dragged(),
        None,
        "subsequent drags on the same press must not spam events"
    );
    assert!(
        !signal.is_dragging(gen1),
        "signal must fail closed when ClickTap is unavailable"
    );

    signal.set_tap_available(true);
    assert!(signal.is_tap_available());
    assert!(signal.is_dragging(gen1));
    assert!(!signal.is_dragging(gen1 + 1));

    assert_eq!(signal.end_press(), gen1);
    assert!(!signal.is_dragging(gen1));
    assert_eq!(signal.mark_dragged(), None);

    let gen2 = signal.begin_press();
    assert_ne!(gen2, gen1);
    assert_eq!(signal.mark_dragged(), Some(gen2));
    assert!(signal.is_dragging(gen2));
    signal.invalidate();
    assert!(!signal.is_dragging(gen2));
}

#[test]
fn drag_over_target_swaps_after_hold_duration() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let rect_100 = handle.rect(100).unwrap();
    let rect_200 = handle.rect(200).unwrap();
    assert!(rect_100.x < rect_200.x);

    let t0 = Instant::now() + Duration::from_secs(1);
    begin_pointer_drag(&mut sm, &handle, 100, t0);
    handle.inject_rect(100, rect_200);
    sm.on_window_moved_at(100, rect_200, t0);
    assert_eq!(sm.drag.drag_window(), Some(100));
    assert_eq!(sm.drag.overlap_target(), Some(200));

    // Before 2 s hold — no swap.
    sm.on_tick_at(t0 + Duration::from_secs(1));
    assert_eq!(handle.rect(100), Some(rect_200));
    assert_eq!(handle.rect(200), Some(rect_200));
    assert!(!sm.drag.is_idle());

    // After 2 s hold — swaps cleanly and settles into exact tiled rects.
    sm.on_tick_at(t0 + SWAP_HOLD_DURATION);
    assert!(sm.drag.is_idle());
    assert_eq!(handle.rect(100), Some(rect_200));
    assert_eq!(handle.rect(200), Some(rect_100));
    let layout = sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer);
    assert_eq!(layout[&100], rect_200);
    assert_eq!(layout[&200], rect_100);
}

#[test]
fn drag_away_from_target_snaps_back_after_idle_timeout() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let rect_100 = handle.rect(100).unwrap();
    let rect_200 = handle.rect(200).unwrap();

    let t0 = Instant::now() + Duration::from_secs(1);
    begin_pointer_drag(&mut sm, &handle, 100, t0);

    // Move over 200, then move offscreen (center misses all tiles).
    handle.inject_rect(100, rect_200);
    sm.on_window_moved_at(100, rect_200, t0);
    assert_eq!(sm.drag.overlap_target(), Some(200));

    let offscreen = Rect::new(3000.0, 0.0, rect_100.width, rect_100.height);
    handle.inject_rect(100, offscreen);
    sm.on_window_moved_at(100, offscreen, t0 + Duration::from_millis(50));
    assert_eq!(sm.drag.overlap_target(), None);

    // Idle timeout fires SnapBack on the bound workspace.
    sm.on_tick_at(t0 + Duration::from_millis(50) + DRAG_IDLE_TIMEOUT);
    assert!(sm.drag.is_idle());
    assert_eq!(handle.rect(100), Some(rect_100));
    assert_eq!(handle.rect(200), Some(rect_200));
}

#[test]
fn idle_timeout_does_not_fire_while_overlap_pending() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let rect_200 = handle.rect(200).unwrap();

    let t0 = Instant::now() + Duration::from_secs(1);
    begin_pointer_drag(&mut sm, &handle, 100, t0);
    handle.inject_rect(100, rect_200);
    sm.on_window_moved_at(100, rect_200, t0);
    assert_eq!(sm.drag.overlap_target(), Some(200));

    sm.on_tick_at(t0 + DRAG_IDLE_TIMEOUT + Duration::from_millis(100));
    assert!(!sm.drag.is_idle());
    assert_eq!(sm.drag.overlap_target(), Some(200));
}

#[test]
fn hidden_workspace_magnified_sibling_and_size_only_moves_never_arm_drag() {
    // 1. Hidden-workspace WindowMoved never arms drag or swaps.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let rect_100 = handle.rect(100).unwrap();
    let rect_200 = handle.rect(200).unwrap();
    let t0 = Instant::now() + Duration::from_secs(1);
    begin_pointer_drag(&mut sm, &handle, 100, t0);
    sm.on_command(Command::Workspace { id: 2 }, None);
    assert!(!sm.displays.is_visible(0, &sm.workspaces));

    // Even if a stale/forced pointer drag is re-armed, hidden workspace rejects.
    begin_pointer_drag(&mut sm, &handle, 100, t0);
    sm.on_window_moved_at(100, rect_200, t0);
    assert!(sm.drag.is_idle());
    sm.on_tick_at(t0 + Duration::from_secs(3));
    assert_eq!(
        sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&100],
        rect_100
    );

    // 2. Magnified-workspace sibling WindowMoved never arms drag or swaps.
    sm.on_command(Command::Workspace { id: 1 }, None);
    sm.workspaces[0].focus_window(200);
    sm.on_command(Command::ToggleMagnify, None);
    assert_eq!(sm.workspaces[0].magnified, Some(200));

    let t1 = Instant::now() + Duration::from_secs(1);
    begin_pointer_drag(&mut sm, &handle, 100, t1);
    handle.inject_rect(100, rect_200);
    sm.on_window_moved_at(100, rect_200, t1);
    assert!(sm.drag.is_idle());
    sm.on_tick_at(t1 + Duration::from_secs(3));
    assert_eq!(
        sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&100],
        rect_100
    );

    // 3. Size-only WindowMoved (same x/y within LAYOUT_EPSILON, larger width whose
    // center falls inside sibling rect) never arms drag or swaps.
    sm.workspaces[0].focus_window(200);
    sm.on_command(Command::ToggleMagnify, None);
    assert_eq!(sm.workspaces[0].magnified, None);
    assert_eq!(
        sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&100],
        rect_100
    );
    assert_eq!(
        sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&200],
        rect_200
    );
    let t2 = t1 + Duration::from_secs(4);
    begin_pointer_drag(&mut sm, &handle, 100, t2);
    let size_only = Rect::new(
        rect_100.x + LAYOUT_EPSILON * 0.5,
        rect_100.y,
        rect_100.width + 800.0,
        rect_100.height,
    );
    handle.inject_rect(100, size_only);
    sm.on_window_moved_at(100, size_only, t2);
    assert!(
        sm.drag.is_idle(),
        "size-only resize must never arm drag even when center reaches sibling"
    );
    sm.on_tick_at(t2 + Duration::from_secs(3));
    assert_eq!(
        sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&100],
        rect_100
    );
    assert_eq!(
        sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&200],
        rect_200
    );
}

#[test]
fn pointer_release_before_hold_cancels_overlap_and_snaps_back_on_bound_workspace() {
    let (mut sm, handle) = setup_with_handle(2);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let rect_100 = handle.rect(100).unwrap();
    let rect_200 = handle.rect(200).unwrap();

    // Put a window on display 2 (ws 1).
    sm.on_command(
        Command::FocusDisplay {
            direction: pengwm_core::tree::Direction::Right,
        },
        None,
    );
    handle.inject_window(42, 300);
    sm.on_window_created(300, 42);
    sm.on_command(
        Command::FocusDisplay {
            direction: pengwm_core::tree::Direction::Left,
        },
        None,
    );
    assert_eq!(sm.active_workspace_idx(), 0);

    let t0 = Instant::now() + Duration::from_secs(1);
    let gen = begin_pointer_drag(&mut sm, &handle, 100, t0);
    handle.inject_rect(100, rect_200);
    sm.on_window_moved_at(100, rect_200, t0);
    assert_eq!(sm.drag.overlap_target(), Some(200));

    // Focus shifts to display 2 while display 1's drag is still held.
    sm.displays.set_focused_output(2);
    assert_eq!(sm.active_workspace_idx(), 1);

    // Release before 2 s hold: cancels overlap immediately and snaps back on
    // bound workspace 0 (NOT active workspace 1).
    let release_t = t0 + Duration::from_secs(1);
    assert_eq!(sm.pointer_drag_signal().end_press(), gen);
    sm.on_mouse_released_at(gen, release_t);

    assert!(sm.drag.is_idle());
    assert_eq!(sm.drag.overlap_target(), None);
    assert_eq!(
        handle.rect(100),
        Some(rect_100),
        "snap-back must land on the bound workspace 0 even when display 2 is focused"
    );
    assert_eq!(handle.rect(200), Some(rect_200));

    // Advancing past the old 2 s deadline never performs a delayed swap.
    sm.on_tick_at(t0 + Duration::from_secs(3));
    assert_eq!(handle.rect(100), Some(rect_100));
    assert_eq!(handle.rect(200), Some(rect_200));
}

#[test]
fn lost_mouse_released_or_tap_invalidated_prevents_swap_at_deadline() {
    // 1. Signal reports end_press() without DaemonEvent::MouseReleased.
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let rect_100 = handle.rect(100).unwrap();
    let rect_200 = handle.rect(200).unwrap();

    let t0 = Instant::now() + Duration::from_secs(1);
    begin_pointer_drag(&mut sm, &handle, 100, t0);
    handle.inject_rect(100, rect_200);
    sm.on_window_moved_at(100, rect_200, t0);
    assert_eq!(sm.drag.overlap_target(), Some(200));

    sm.pointer_drag_signal().end_press();
    sm.on_tick_at(t0 + SWAP_HOLD_DURATION);
    assert!(sm.drag.is_idle());
    assert_eq!(
        handle.rect(100),
        Some(rect_100),
        "lost MouseReleased must snap back and never swap at deadline"
    );
    assert_eq!(handle.rect(200), Some(rect_200));

    // 2. Tap invalidation without DaemonEvent::MouseDragCancelled.
    let t1 = t0 + SWAP_HOLD_DURATION + Duration::from_secs(1);
    begin_pointer_drag(&mut sm, &handle, 100, t1);
    handle.inject_rect(100, rect_200);
    sm.on_window_moved_at(100, rect_200, t1);
    assert_eq!(sm.drag.overlap_target(), Some(200));

    sm.pointer_drag_signal().invalidate();
    sm.on_tick_at(t1 + SWAP_HOLD_DURATION);
    assert!(sm.drag.is_idle());
    assert_eq!(
        handle.rect(100),
        Some(rect_100),
        "invalidated tap signal must snap back and never swap at deadline"
    );
    assert_eq!(handle.rect(200), Some(rect_200));
}

#[test]
fn mid_hold_layout_changes_cancel_active_drag() {
    let arm_hold = |sm: &mut StateManager, handle: &crate::adapter_test::TestHandle, t: Instant| {
        let rect_200 = sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&200];
        begin_pointer_drag(sm, handle, 100, t);
        handle.inject_rect(100, rect_200);
        sm.on_window_moved_at(100, rect_200, t);
        assert_eq!(sm.drag.drag_window(), Some(100));
        assert_eq!(sm.drag.overlap_target(), Some(200));
    };

    // 1. Third window admitted into workspace cancels active drag.
    {
        let (mut sm, handle) = setup_with_handle(1);
        sm.on_window_created(100, 42);
        sm.on_window_created(200, 42);
        let t0 = Instant::now() + Duration::from_secs(1);
        arm_hold(&mut sm, &handle, t0);
        handle.inject_window(42, 300);
        sm.on_window_created(300, 42);
        assert!(sm.drag.is_idle());
        let expected = sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer);
        sm.on_tick_at(t0 + Duration::from_secs(3));
        assert_eq!(
            sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer),
            expected
        );
    }

    // 2. ToggleMagnify cancels active drag.
    {
        let (mut sm, handle) = setup_with_handle(1);
        sm.on_window_created(100, 42);
        sm.on_window_created(200, 42);
        let rect_100 = handle.rect(100).unwrap();
        let rect_200 = handle.rect(200).unwrap();
        let t0 = Instant::now() + Duration::from_secs(1);
        arm_hold(&mut sm, &handle, t0);
        sm.on_command(Command::ToggleMagnify, None);
        assert!(sm.drag.is_idle());
        sm.on_tick_at(t0 + Duration::from_secs(3));
        sm.on_command(Command::ToggleMagnify, None);
        assert_eq!(sm.workspaces[0].magnified, None);
        assert_eq!(
            sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&100],
            rect_100
        );
        assert_eq!(
            sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&200],
            rect_200
        );
    }

    // 3. ApplyPreset (`SelectLayout`) cancels active drag.
    {
        let (mut sm, handle) = setup_with_handle(1);
        sm.on_window_created(100, 42);
        sm.on_window_created(200, 42);
        let t0 = Instant::now() + Duration::from_secs(1);
        arm_hold(&mut sm, &handle, t0);
        sm.on_command(
            Command::SelectLayout {
                preset: LayoutPreset::MainVertical,
            },
            None,
        );
        assert!(sm.drag.is_idle());
        let expected = sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer);
        sm.on_tick_at(t0 + Duration::from_secs(3));
        assert_eq!(
            sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer),
            expected
        );
    }

    // 4. transfer_window cancels active drag.
    {
        let (mut sm, handle) = setup_with_handle(1);
        sm.on_window_created(100, 42);
        sm.on_window_created(200, 42);
        let t0 = Instant::now() + Duration::from_secs(1);
        arm_hold(&mut sm, &handle, t0);
        sm.transfer_window(0, 1, 200);
        assert!(sm.drag.is_idle());
        sm.on_tick_at(t0 + Duration::from_secs(3));
        assert!(sm.workspaces[0].find_window(100).is_some());
        assert!(sm.workspaces[1].find_window(200).is_some());
    }

    // 5. Workspace switch cancels active drag.
    {
        let (mut sm, handle) = setup_with_handle(1);
        sm.on_window_created(100, 42);
        sm.on_window_created(200, 42);
        let rect_100 = handle.rect(100).unwrap();
        let rect_200 = handle.rect(200).unwrap();
        let t0 = Instant::now() + Duration::from_secs(1);
        arm_hold(&mut sm, &handle, t0);
        sm.on_command(Command::Workspace { id: 2 }, None);
        assert!(sm.drag.is_idle());
        sm.on_tick_at(t0 + Duration::from_secs(3));
        assert_eq!(
            sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&100],
            rect_100
        );
        assert_eq!(
            sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&200],
            rect_200
        );
    }
}

#[test]
fn drag_begun_during_displace_grace_arms_after_grace_swaps_and_stays_consumed() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let rect_100 = handle.rect(100).unwrap();
    let rect_200 = handle.rect(200).unwrap();

    // Move within DISPLACE_GRACE: pointer intent stays alive, ActiveDrag stays unarmed.
    let within_grace = Instant::now() + Duration::from_millis(100);
    let gen = begin_pointer_drag(&mut sm, &handle, 100, within_grace);
    handle.inject_rect(100, rect_200);
    sm.on_window_moved_at(100, rect_200, within_grace);
    assert!(sm.drag.is_idle(), "drag must not arm inside DISPLACE_GRACE");
    assert!(
        sm.drag.has_pointer_press(),
        "pointer intent must survive DISPLACE_GRACE"
    );

    // First move past DISPLACE_GRACE arms drag and overlap target.
    let past_grace = within_grace + DISPLACE_GRACE + Duration::from_millis(50);
    sm.on_window_moved_at(100, rect_200, past_grace);
    assert_eq!(sm.drag.drag_window(), Some(100));
    assert_eq!(sm.drag.overlap_target(), Some(200));

    // 2 s hold swaps [100, 200] -> [200, 100].
    let swap_t = past_grace + SWAP_HOLD_DURATION;
    sm.on_tick_at(swap_t);
    assert!(sm.drag.is_idle());
    assert_eq!(handle.rect(100), Some(rect_200));
    assert_eq!(handle.rect(200), Some(rect_100));

    // Further WindowMoved events on the same press stay consumed until next press.
    handle.inject_rect(100, rect_100);
    sm.on_window_moved_at(100, rect_100, swap_t + Duration::from_millis(100));
    assert!(
        sm.drag.is_idle(),
        "consumed press must not re-arm drag before mouse release"
    );
    sm.on_tick_at(swap_t + Duration::from_secs(3));
    assert_eq!(
        sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&100],
        rect_200
    );

    // Releasing and starting a new press allows swapping back.
    sm.pointer_drag_signal().end_press();
    sm.on_mouse_released_at(gen, swap_t + Duration::from_secs(3));
    let next_press_t = swap_t + Duration::from_secs(4);
    begin_pointer_drag(&mut sm, &handle, 100, next_press_t);
    handle.inject_rect(100, rect_100);
    sm.on_window_moved_at(100, rect_100, next_press_t);
    assert_eq!(sm.drag.overlap_target(), Some(200));
    sm.on_tick_at(next_press_t + SWAP_HOLD_DURATION);
    assert_eq!(handle.rect(100), Some(rect_100));
    assert_eq!(handle.rect(200), Some(rect_200));
}

#[test]
fn desktop_or_system_ui_click_clears_active_drag_and_moved_back_preserves_snap_back() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let rect_100 = handle.rect(100).unwrap();
    let rect_200 = handle.rect(200).unwrap();

    // Moving back onto own target (outside epsilon so LayoutWriter re-asserts,
    // while center stays in own tile so overlap_target clears) preserves SnapBack.
    let t0 = Instant::now() + Duration::from_secs(1);
    begin_pointer_drag(&mut sm, &handle, 100, t0);
    handle.inject_rect(100, rect_200);
    sm.on_window_moved_at(100, rect_200, t0);
    assert_eq!(sm.drag.overlap_target(), Some(200));

    let own_tile_displaced = Rect::new(
        rect_100.x + LAYOUT_EPSILON + 4.0,
        rect_100.y,
        rect_100.width,
        rect_100.height,
    );
    handle.inject_rect(100, own_tile_displaced);
    sm.on_window_moved_at(100, own_tile_displaced, t0 + Duration::from_millis(50));
    // And moving within LAYOUT_EPSILON of own target also clears overlap while
    // keeping SnapBack active.
    let slightly_off = Rect::new(
        rect_100.x + LAYOUT_EPSILON * 0.5,
        rect_100.y,
        rect_100.width,
        rect_100.height,
    );
    handle.inject_rect(100, slightly_off);
    sm.on_window_moved_at(100, slightly_off, t0 + Duration::from_millis(60));
    assert_eq!(sm.drag.drag_window(), Some(100));
    assert_eq!(sm.drag.overlap_target(), None);

    sm.on_tick_at(t0 + Duration::from_millis(60) + DRAG_IDLE_TIMEOUT);
    assert!(sm.drag.is_idle());
    assert!(pengwm_core::layout::rects_close(
        handle.rect(100).unwrap(),
        rect_100,
        LAYOUT_EPSILON
    ));
    assert_eq!(
        sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&100],
        rect_100
    );
    assert_eq!(
        sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&200],
        rect_200
    );

    // Clicking SystemUi or Desktop clears active drag and pointer state.
    let t1 = t0 + Duration::from_secs(2);
    begin_pointer_drag(&mut sm, &handle, 100, t1);
    handle.inject_rect(100, rect_200);
    sm.on_window_moved_at(100, rect_200, t1);
    assert!(!sm.drag.is_idle());
    handle.set_click_target(ClickTarget::SystemUi);
    let next_gen = sm.pointer_drag_signal().begin_press();
    sm.on_mouse_clicked_with_gen_at(5.0, 5.0, next_gen, t1);
    assert!(sm.drag.is_idle());
    assert!(!sm.drag.has_pointer_press());
}

#[test]
fn live_geometry_mismatch_at_hold_deadline_prevents_stale_swap() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let rect_100 = handle.rect(100).unwrap();
    let rect_200 = handle.rect(200).unwrap();

    let t0 = Instant::now() + Duration::from_secs(1);
    begin_pointer_drag(&mut sm, &handle, 100, t0);
    handle.inject_rect(100, rect_200);
    sm.on_window_moved_at(100, rect_200, t0);
    assert_eq!(sm.drag.overlap_target(), Some(200));

    // Before the 2 s hold expires, live OS geometry moved back over own tile
    // (without delivering a WindowMoved yet).
    handle.inject_rect(100, rect_100);
    sm.on_tick_at(t0 + SWAP_HOLD_DURATION);
    assert!(sm.drag.is_idle());
    assert_eq!(
        sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&100],
        rect_100,
        "stale overlap must not swap when live OS rect is no longer over target"
    );
    assert_eq!(
        sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&200],
        rect_200
    );
}

#[test]
fn unreadable_live_geometry_at_hold_deadline_fails_closed_without_swap() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let rect_100 = handle.rect(100).unwrap();
    let rect_200 = handle.rect(200).unwrap();

    let t0 = Instant::now() + Duration::from_secs(1);
    begin_pointer_drag(&mut sm, &handle, 100, t0);
    handle.inject_rect(100, rect_200);
    sm.on_window_moved_at(100, rect_200, t0);
    assert_eq!(sm.drag.overlap_target(), Some(200));

    // AX blackout immediately before the hold deadline makes live window_rect None.
    handle.set_ax_blackout(true);
    sm.on_tick_at(t0 + SWAP_HOLD_DURATION);
    assert!(
        sm.drag.is_idle(),
        "unreadable live geometry must cancel the active drag"
    );
    assert_eq!(
        sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&100],
        rect_100,
        "unreadable live geometry must fail closed and never swap on stale overlap"
    );
    assert_eq!(
        sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&200],
        rect_200
    );
}

#[test]
fn dropped_mouse_drag_started_event_still_arms_when_signal_is_dragging() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let rect_100 = handle.rect(100).unwrap();
    let rect_200 = handle.rect(200).unwrap();

    let t0 = Instant::now() + Duration::from_secs(1);
    let signal = sm.pointer_drag_signal();
    signal.set_tap_available(true);
    let gen = signal.begin_press();
    handle.set_click_target(ClickTarget::Window {
        window_id: 100,
        display_id: 1,
    });
    sm.on_mouse_clicked_with_gen_at(100.0, 100.0, gen, t0);
    // Simulate `MouseDragStarted` dropped on a full channel: atomic signal
    // transitioned to Dragging, but `on_mouse_drag_started` was never delivered.
    assert_eq!(signal.mark_dragged(), Some(gen));

    handle.inject_rect(100, rect_200);
    sm.on_window_moved_at(100, rect_200, t0);
    assert_eq!(
        sm.drag.overlap_target(),
        Some(200),
        "PointerDragSignal::is_dragging must authorize drag even if MouseDragStarted was dropped"
    );
    sm.on_tick_at(t0 + SWAP_HOLD_DURATION);
    assert_eq!(
        sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&100],
        rect_200
    );
    assert_eq!(
        sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&200],
        rect_100
    );
}

#[test]
fn queued_window_moved_after_release_and_tap_cancellation_restore_bound_workspace() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    let rect_100 = handle.rect(100).unwrap();
    let rect_200 = handle.rect(200).unwrap();

    // Case 1: end_press() occurs before a queued WindowMoved is processed
    // (ahead of MouseReleased). SnapBack must restore geometry without swapping.
    let t0 = Instant::now() + Duration::from_secs(1);
    let gen = begin_pointer_drag(&mut sm, &handle, 100, t0);
    handle.inject_rect(100, rect_200);
    sm.on_window_moved_at(100, rect_200, t0);
    assert_eq!(sm.drag.overlap_target(), Some(200));

    let released_gen = sm.pointer_drag_signal().end_press();
    assert_eq!(released_gen, gen);
    sm.on_window_moved_at(100, rect_200, t0 + Duration::from_millis(50));
    assert!(sm.drag.is_idle());
    assert_eq!(
        handle.rect(100),
        Some(rect_100),
        "queued WindowMoved after end_press() must still SnapBack the bound workspace"
    );
    assert_eq!(
        sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer)[&100],
        rect_100
    );

    // Case 2: Delivered MouseDragCancelled clears overlap and restores geometry.
    let t1 = t0 + Duration::from_secs(2);
    begin_pointer_drag(&mut sm, &handle, 100, t1);
    handle.inject_rect(100, rect_200);
    sm.on_window_moved_at(100, rect_200, t1);
    assert_eq!(sm.drag.overlap_target(), Some(200));
    sm.pointer_drag_signal().invalidate();
    sm.on_mouse_drag_cancelled_at(t1 + Duration::from_millis(50));
    assert!(sm.drag.is_idle());
    assert_eq!(
        handle.rect(100),
        Some(rect_100),
        "delivered tap cancellation must restore bound workspace geometry"
    );
}

#[test]
fn detaching_third_tiled_sibling_cancels_active_drag_hold() {
    let (mut sm, handle) = setup_with_handle(1);
    sm.on_window_created(100, 42);
    sm.on_window_created(200, 42);
    sm.on_window_created(300, 42);
    let rects = sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer);
    let rect_200 = rects[&200];

    let t0 = Instant::now() + Duration::from_secs(1);
    begin_pointer_drag(&mut sm, &handle, 100, t0);
    handle.inject_rect(100, rect_200);
    sm.on_window_moved_at(100, rect_200, t0);
    assert_eq!(sm.drag.overlap_target(), Some(200));

    // Destroying unrelated third tiled sibling 300 reshapes the workspace and
    // must cancel the existing hold timer between 100 and 200.
    sm.on_window_destroyed(300);
    assert!(
        sm.drag.is_idle(),
        "removing a third tiled sibling must cancel active workspace drag"
    );

    let after_remove = sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer);
    sm.on_tick_at(t0 + SWAP_HOLD_DURATION);
    assert_eq!(
        sm.workspaces[0].layout_tiled(sm.gap_inner, sm.gap_outer),
        after_remove,
        "cancelled hold must not swap after third sibling removal"
    );
}

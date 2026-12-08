use super::*;
use pengwm_core::layout::Rect;
use pengwm_core::workspace::Workspace;

fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect {
        x,
        y,
        width: w,
        height: h,
    }
}

fn two_window_workspaces_and_rects() -> (Vec<Workspace>, HashMap<WindowId, Rect>) {
    let mut ws = Workspace::new("ws".into(), 1, (0, 0), (1000, 800));
    ws.add_window(1, None);
    ws.add_window(2, None);
    // Fake tiled rects (no gaps for simplicity).
    let mut rects = HashMap::new();
    rects.insert(1, rect(0.0, 0.0, 500.0, 800.0));
    rects.insert(2, rect(500.0, 0.0, 500.0, 800.0));
    (vec![ws], rects)
}

#[test]
fn on_moved_sets_overlap_when_center_hits_other_window() {
    let (wss, rects) = two_window_workspaces_and_rects();
    let mut d = DragState::new();
    let now = Instant::now();
    // Drag window 1 so its center lands in window 2's rect.
    d.on_moved(1, 400.0, 0.0, &wss, &rects, now);
    // rect[1] is 500 wide, center = 400+250=650 -> inside rect[2] (500..1000)
    assert_eq!(d.overlap_target, Some(2));
    assert_eq!(d.drag_window, Some(1));
}

#[test]
fn on_moved_clears_overlap_when_no_hit() {
    let (wss, rects) = two_window_workspaces_and_rects();
    let mut d = DragState::new();
    let t0 = Instant::now();
    d.on_moved(1, 400.0, 0.0, &wss, &rects, t0);
    assert_eq!(d.overlap_target, Some(2));
    // Move far away so center misses both (rects are 0..1000, so 2000 misses).
    d.on_moved(1, 2000.0, 0.0, &wss, &rects, t0 + Duration::from_millis(10));
    assert_eq!(d.overlap_target, None);
}

#[test]
fn on_tick_swap_after_hold_duration() {
    let (mut wss, rects) = two_window_workspaces_and_rects();
    let mut d = DragState::new();
    let t0 = Instant::now();
    d.on_moved(1, 400.0, 0.0, &wss, &rects, t0);
    // Before hold — no swap.
    assert_eq!(
        d.on_tick(t0 + Duration::from_secs(1), &wss, 0),
        DragTickAction::None
    );
    // After hold — swap.
    let action = d.on_tick(t0 + Duration::from_secs(3), &wss, 0);
    assert_eq!(
        action,
        DragTickAction::Swap {
            workspace_idx: 0,
            drag: 1,
            target: 2
        }
    );
    assert!(d.is_idle(), "drag should be cleared after swap");
    // Workspaces not yet swapped (caller does it) — verify tracker didn't mutate.
    assert_eq!(wss[0].window_count(), 2);
    let _ = &mut wss; // silence unused_mut
}

#[test]
fn on_tick_snap_back_after_idle_timeout_with_no_target() {
    let (wss, rects) = two_window_workspaces_and_rects();
    let mut d = DragState::new();
    let t0 = Instant::now();
    d.on_moved(1, 2000.0, 0.0, &wss, &rects, t0);
    assert_eq!(d.overlap_target, None);
    assert_eq!(
        d.on_tick(t0 + Duration::from_millis(600), &wss, 0),
        DragTickAction::SnapBack { workspace_idx: 0 }
    );
    assert!(d.is_idle());
}

#[test]
fn idle_timeout_does_not_fire_while_overlap_pending() {
    let (wss, rects) = two_window_workspaces_and_rects();
    let mut d = DragState::new();
    let t0 = Instant::now();
    d.on_moved(1, 400.0, 0.0, &wss, &rects, t0);
    assert_eq!(d.overlap_target, Some(2));
    // 600 ms > DRAG_IDLE_TIMEOUT but overlap is active -> no snap-back.
    assert_eq!(
        d.on_tick(t0 + Duration::from_millis(600), &wss, 0),
        DragTickAction::None
    );
    assert!(!d.is_idle());
}

#[test]
fn clear_resets_all_fields() {
    let (wss, rects) = two_window_workspaces_and_rects();
    let mut d = DragState::new();
    d.on_moved(1, 400.0, 0.0, &wss, &rects, Instant::now());
    d.clear();
    assert!(d.is_idle());
    assert_eq!(d.overlap_target, None);
}

#[test]
fn clear_for_window_clears_matching_drag_or_target_only() {
    let (wss, rects) = two_window_workspaces_and_rects();
    let mut d = DragState::new();
    let now = Instant::now();

    d.on_moved(1, 400.0, 0.0, &wss, &rects, now);
    d.clear_for_window(999);
    assert!(!d.is_idle(), "unrelated window must leave drag intact");

    d.clear_for_window(1);
    assert!(d.is_idle(), "dragged window clears drag");

    d.on_moved(1, 400.0, 0.0, &wss, &rects, now);
    assert_eq!(d.overlap_target, Some(2));
    d.clear_for_window(2);
    assert!(d.is_idle(), "overlap target clears drag");
    assert_eq!(d.overlap_target, None);
}

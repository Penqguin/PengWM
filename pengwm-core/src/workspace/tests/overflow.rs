use super::*;

#[test]
fn slot_allocation_prioritizes_home_then_opening_order() {
    let mut ws = Workspace::new("test".into(), 1, (0, 0), (1920, 1080));
    for (window_id, kind) in [
        (1, PendingKind::Traveling),
        (2, PendingKind::Explicit),
        (3, PendingKind::Returning),
        (4, PendingKind::Explicit),
    ] {
        ws.add_pending(PendingWindow {
            window_id,
            kind,
            order: window_id,
        });
    }
    ws.focus_window(1);
    assert_eq!(ws.fill_slots(3), [3, 2, 4]);
    assert_eq!(ws.focused_window_id(), Some(1));
    assert_eq!(ws.pending.len(), 1);
    assert_eq!(ws.all_owned().len(), 4);
    assert!(ws.fill_slots(3).is_empty());
}

#[test]
fn removing_overlay_without_tree_clears_ownership_and_focus() {
    let mut ws = Workspace::new("test".into(), 1, (0, 0), (1920, 1080));
    let window = PendingWindow {
        window_id: 1,
        kind: PendingKind::Traveling,
        order: 1,
    };
    ws.add_pending(window);
    ws.add_pending(window);
    ws.focus_window(1);
    assert_eq!(ws.all_owned(), [1]);
    ws.remove_window(1);
    assert!(ws.all_owned().is_empty());
    assert_eq!(ws.focused_window_id(), None);
}

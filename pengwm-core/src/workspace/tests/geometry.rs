use super::common::*;
#[test]
fn popup_is_centered_overlay_above_tiling() {
    let mut ws = make_workspace();
    ws.add_window(100, None);
    ws.add_window(200, None);
    assert!(ws.add_popup(300));
    let rects = ws.layout(10.0, 10.0);
    let popup = &rects[&300];
    // Usable 1920x1080 inset by 10 → 1900x1060; popup 75% centered.
    assert_eq!(popup.width, 1900.0 * 0.75);
    assert_eq!(popup.height, 1060.0 * 0.75);
    assert_eq!(popup.x, 10.0 + (1900.0 - 1900.0 * 0.75) / 2.0);
    assert_eq!(popup.y, 10.0 + (1060.0 - 1060.0 * 0.75) / 2.0);
    // Tiling underneath is unaffected: tree members keep tiled rects.
    let tile = &rects[&100];
    assert_eq!(tile.width, 945.0, "master-stack half minus gap");
    assert_ne!(tile, popup);
}

#[test]
fn popup_not_counted_against_tiles_and_membership_idempotent() {
    let mut ws = make_workspace();
    ws.add_window(100, None);
    assert!(ws.add_popup(300));
    assert!(!ws.add_popup(300), "idempotent");
    assert!(!ws.add_popup(100), "refuses a tiled window");
    assert_eq!(ws.window_count(), 1, "popups don't consume max_tiles");
    assert!(ws.is_popup(300));
    assert_eq!(ws.popup_ids(), vec![300]);
    assert!(ws.remove_popup(300));
    assert!(!ws.remove_popup(300), "remove idempotent");
    assert!(ws.popup_ids().is_empty());
}

#[test]
fn popup_ratio_controls_overlay_size() {
    let mut ws = make_workspace();
    ws.popup_ratio = 0.5;
    ws.add_popup(300);
    let rects = ws.layout(10.0, 10.0);
    assert_eq!(rects[&300].width, 1900.0 * 0.5);
    assert_eq!(rects[&300].height, 1060.0 * 0.5);
}

#[test]
fn popup_ratio_clamped_at_use() {
    let mut ws = make_workspace();
    ws.popup_ratio = 0.0;
    ws.add_popup(300);
    let rects = ws.layout(10.0, 10.0);
    assert_eq!(
        rects[&300].width,
        1900.0 * 0.1,
        "floor keeps the overlay visible"
    );
}

#[test]
fn magnify_and_popup_share_overlay_geometry() {
    let mut ws = make_workspace();
    ws.add_window(100, None);
    ws.toggle_magnify();
    assert!(ws.add_popup(300));
    let rects = ws.layout(0.0, 0.0);
    assert_eq!(rects[&100], rects[&300], "one centered-overlay computation");
}

#[test]
fn top_edge_tiles_reports_only_non_magnified_top_row_tiles() {
    use std::collections::HashSet;

    let mut ws = make_workspace();
    let empty_rects = ws.layout(10.0, 10.0);
    assert!(ws.top_edge_tiles(&empty_rects).is_empty());

    ws.add_window(100, None);
    let rects = ws.layout(10.0, 10.0);
    assert_eq!(ws.top_edge_tiles(&rects), HashSet::from([100]));

    // Side-by-side (Vertical split): both tiles share the top edge.
    ws.add_window(200, None);
    let rects = ws.layout(10.0, 10.0);
    assert_eq!(ws.top_edge_tiles(&rects), HashSet::from([100, 200]));

    // Stack 200 vertically below 100 (Horizontal split): only 100 touches top edge.
    let mut stacked = make_workspace();
    stacked.add_window(100, None);
    stacked.apply_split_direction(crate::tree::SplitDirection::Horizontal);
    stacked.add_window(200, None);
    let stacked_rects = stacked.layout(10.0, 10.0);
    assert!(stacked_rects[&100].y < stacked_rects[&200].y);
    assert_eq!(stacked.top_edge_tiles(&stacked_rects), HashSet::from([100]));

    // Magnifying 100 excludes it from top_edge_tiles; popup and pending overlays stay excluded.
    ws.focus_window(100);
    ws.toggle_magnify();
    assert!(ws.add_popup(300));
    ws.add_pending(crate::workspace::PendingWindow {
        window_id: 400,
        kind: crate::workspace::PendingKind::Traveling,
        order: 4,
    });
    let rects = ws.layout(10.0, 10.0);
    assert_eq!(ws.top_edge_tiles(&rects), HashSet::from([200]));
}

#[test]
fn layout_tiled_excludes_popups_and_pending_overlays() {
    let mut ws = make_workspace();
    assert!(ws.is_empty());
    assert_eq!(ws.owned_count(), 0);

    ws.add_window(100, None);
    ws.add_window(200, None);
    assert!(ws.add_popup(300));
    ws.add_pending(crate::workspace::PendingWindow {
        window_id: 400,
        kind: crate::workspace::PendingKind::Traveling,
        order: 1,
    });

    assert!(!ws.is_empty());
    assert_eq!(ws.owned_count(), 4);
    assert_eq!(ws.popups(), &[300]);
    assert!(!ws.is_overlay(100));
    assert!(ws.is_overlay(300));
    assert!(ws.is_overlay(400));

    let full = ws.layout(10.0, 10.0);
    let tiled = ws.layout_tiled(10.0, 10.0);
    assert_eq!(tiled.len(), 2);
    assert_eq!(tiled.get(&100), full.get(&100));
    assert_eq!(tiled.get(&200), full.get(&200));
    assert!(!tiled.contains_key(&300));
    assert!(!tiled.contains_key(&400));

    // Magnified tree windows keep their centered overlay rect in layout_tiled
    // so drag hit-testing matches their real on-screen bounds.
    ws.focus_window(200);
    ws.toggle_magnify();
    let full_mag = ws.layout(10.0, 10.0);
    let tiled_mag = ws.layout_tiled(10.0, 10.0);
    assert_eq!(tiled_mag.get(&200), full_mag.get(&200));
    assert_eq!(tiled_mag.get(&100), full_mag.get(&100));
    assert!(!tiled_mag.contains_key(&300));
    assert!(!tiled_mag.contains_key(&400));
}

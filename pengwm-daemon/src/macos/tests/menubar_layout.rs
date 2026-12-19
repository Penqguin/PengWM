use std::sync::{Arc, Mutex};

use super::*;
use pengwm_core::command::{BarState, BarWorkspace};

fn sample_bar_state() -> Arc<BarState> {
    Arc::new(BarState {
        workspaces: vec![
            BarWorkspace {
                name: "1 · Term".into(),
                window_count: 2,
                active: true,
                locked: false,
                windows: vec![Arc::from("Ghostty"), Arc::from("Zed")],
            },
            BarWorkspace {
                name: "2 · Web".into(),
                window_count: 0,
                active: false,
                locked: false,
                windows: vec![],
            },
        ],
        active_workspace: 0,
    })
}

fn many_workspaces_state(count: usize) -> Arc<BarState> {
    let safari: Arc<str> = Arc::from("Safari");
    let terminal: Arc<str> = Arc::from("Terminal");
    let workspaces = (0..count)
        .map(|i| BarWorkspace {
            name: format!("{} · WS{}", i + 1, i + 1),
            window_count: 2,
            active: i == 0,
            locked: false,
            windows: vec![Arc::clone(&safari), Arc::clone(&terminal)],
        })
        .collect();
    Arc::new(BarState {
        workspaces,
        active_workspace: 0,
    })
}

#[derive(Debug, PartialEq, Eq)]
struct RowSummary<'a> {
    kind: RowKind,
    label: Option<&'a str>,
    action: Option<DropdownAction>,
    workspace: Option<WorkspaceRow<'a>>,
}

fn summarize_rows(layout: &DropdownLayout) -> Vec<RowSummary<'_>> {
    layout
        .rows
        .iter()
        .map(|row| RowSummary {
            kind: row.kind,
            label: layout.row_label(row.kind),
            action: row.kind.action(),
            workspace: match row.kind {
                RowKind::Workspace { ws_idx } => layout.workspace_row(ws_idx),
                _ => None,
            },
        })
        .collect()
}

#[test]
fn rect2d_contains_checks_half_open_bounds() {
    let r = Rect2D::new(10.0, 20.0, 30.0, 40.0);
    assert!(r.contains(10.0, 20.0));
    assert!(r.contains(39.9, 59.9));
    assert!(!r.contains(40.0, 20.0));
    assert!(!r.contains(10.0, 60.0));
    assert!(!r.contains(9.9, 20.0));
    assert!(!r.contains(10.0, 19.9));
    assert!(!r.contains(f64::NAN, 25.0));

    let empty = Rect2D::new(10.0, 20.0, 0.0, 40.0);
    assert!(!empty.contains(10.0, 25.0));
}

#[test]
fn row_kind_action_maps_only_clickable_rows() {
    assert_eq!(
        RowKind::Action(StaticAction::Quit).action(),
        Some(DropdownAction::Quit)
    );
    assert_eq!(
        RowKind::Workspace { ws_idx: 0 }.action(),
        Some(DropdownAction::SwitchWorkspace(1))
    );
    assert_eq!(RowKind::Workspace { ws_idx: u32::MAX }.action(), None);
    assert_eq!(
        RowKind::SubItem {
            ws_idx: 0,
            win_idx: 0,
        }
        .action(),
        None
    );
    assert_eq!(RowKind::EmptySubItem.action(), None);
    assert_eq!(RowKind::Info(InfoKind::Starting).action(), None);
    assert_eq!(RowKind::Separator.action(), None);
}

#[test]
fn build_layout_waiting_for_accessibility_ignores_state_and_update() {
    let state = sample_bar_state();
    let weak_state = Arc::downgrade(&state);
    let layout = build_layout(true, Some(state), Some("v0.9.9"), 1000.0);
    assert!(
        layout.snapshot().is_none(),
        "waiting layout must not retain BarState snapshot"
    );
    assert!(
        weak_state.upgrade().is_none(),
        "waiting layout must release unused BarState immediately"
    );
    assert_eq!(layout.rows.len(), layout.rows.capacity());
    assert_eq!(
        summarize_rows(&layout),
        vec![
            RowSummary {
                kind: RowKind::Action(StaticAction::OpenAccessibility),
                label: Some("PengWM needs Accessibility \u{26A0}"),
                action: Some(DropdownAction::OpenAccessibility),
                workspace: None,
            },
            RowSummary {
                kind: RowKind::Info(InfoKind::WaitingForAccessibility),
                label: Some("Waiting for Accessibility\u{2026}"),
                action: None,
                workspace: None,
            },
            RowSummary {
                kind: RowKind::Separator,
                label: None,
                action: None,
                workspace: None,
            },
            RowSummary {
                kind: RowKind::Action(StaticAction::Quit),
                label: Some("Quit PengWM"),
                action: Some(DropdownAction::Quit),
                workspace: None,
            },
        ]
    );
}

#[test]
fn build_layout_none_state_shows_starting_placeholder_and_quit() {
    let layout = build_layout(false, None, None, 1000.0);
    assert!(layout.snapshot().is_none());
    assert_eq!(layout.rows.len(), layout.rows.capacity());
    assert_eq!(
        summarize_rows(&layout),
        vec![
            RowSummary {
                kind: RowKind::Info(InfoKind::Starting),
                label: Some("Starting PengWM\u{2026}"),
                action: None,
                workspace: None,
            },
            RowSummary {
                kind: RowKind::Separator,
                label: None,
                action: None,
                workspace: None,
            },
            RowSummary {
                kind: RowKind::Action(StaticAction::Quit),
                label: Some("Quit PengWM"),
                action: Some(DropdownAction::Quit),
                workspace: None,
            },
        ]
    );
}

#[test]
fn build_layout_empty_workspaces_shows_no_workspaces_and_quit() {
    let state = Arc::new(BarState {
        workspaces: vec![],
        active_workspace: 0,
    });
    let weak_state = Arc::downgrade(&state);
    let layout = build_layout(false, Some(state), None, 1000.0);
    assert!(
        layout.snapshot().is_none(),
        "empty-workspaces layout must not retain BarState snapshot"
    );
    assert!(
        weak_state.upgrade().is_none(),
        "empty-workspaces layout must release unused BarState immediately"
    );
    assert_eq!(layout.rows.len(), layout.rows.capacity());
    assert_eq!(
        summarize_rows(&layout),
        vec![
            RowSummary {
                kind: RowKind::Info(InfoKind::NoWorkspaces),
                label: Some("No workspaces"),
                action: None,
                workspace: None,
            },
            RowSummary {
                kind: RowKind::Separator,
                label: None,
                action: None,
                workspace: None,
            },
            RowSummary {
                kind: RowKind::Action(StaticAction::Quit),
                label: Some("Quit PengWM"),
                action: Some(DropdownAction::Quit),
                workspace: None,
            },
        ]
    );
}

#[test]
fn build_layout_update_banner_and_populated_workspaces_parity() {
    let state = sample_bar_state();
    let layout = build_layout(false, Some(Arc::clone(&state)), Some("v0.6.23"), 1000.0);
    let retained = layout
        .snapshot()
        .expect("populated layout must retain Arc<BarState>");
    assert!(Arc::ptr_eq(retained, &state));
    assert_eq!(layout.rows.len(), layout.rows.capacity());
    assert_eq!(
        summarize_rows(&layout),
        vec![
            RowSummary {
                kind: RowKind::Info(InfoKind::UpdateAvailable),
                label: Some("Update available: v0.6.23"),
                action: None,
                workspace: None,
            },
            RowSummary {
                kind: RowKind::Action(StaticAction::RunUpdateNow),
                label: Some("Update now\u{2026}"),
                action: Some(DropdownAction::RunUpdateNow),
                workspace: None,
            },
            RowSummary {
                kind: RowKind::Action(StaticAction::SkipUpdate),
                label: Some("Skip this version"),
                action: Some(DropdownAction::SkipUpdate),
                workspace: None,
            },
            RowSummary {
                kind: RowKind::Separator,
                label: None,
                action: None,
                workspace: None,
            },
            RowSummary {
                kind: RowKind::Workspace { ws_idx: 0 },
                label: Some("1 · Term"),
                action: Some(DropdownAction::SwitchWorkspace(1)),
                workspace: Some(WorkspaceRow {
                    label: "1 · Term",
                    active: true,
                    locked: false,
                    count: Some(2),
                }),
            },
            RowSummary {
                kind: RowKind::SubItem {
                    ws_idx: 0,
                    win_idx: 0,
                },
                label: Some("Ghostty"),
                action: None,
                workspace: None,
            },
            RowSummary {
                kind: RowKind::SubItem {
                    ws_idx: 0,
                    win_idx: 1,
                },
                label: Some("Zed"),
                action: None,
                workspace: None,
            },
            RowSummary {
                kind: RowKind::Workspace { ws_idx: 1 },
                label: Some("2 · Web"),
                action: Some(DropdownAction::SwitchWorkspace(2)),
                workspace: Some(WorkspaceRow {
                    label: "2 · Web",
                    active: false,
                    locked: false,
                    count: None,
                }),
            },
            RowSummary {
                kind: RowKind::EmptySubItem,
                label: Some("(empty)"),
                action: None,
                workspace: None,
            },
            RowSummary {
                kind: RowKind::Separator,
                label: None,
                action: None,
                workspace: None,
            },
            RowSummary {
                kind: RowKind::Action(StaticAction::Quit),
                label: Some("Quit PengWM"),
                action: Some(DropdownAction::Quit),
                workspace: None,
            },
        ]
    );
}

#[test]
fn compute_layout_fits_without_scroll_and_accumulates_heights() {
    // 2 workspaces (24 each) + 3 subitems (20 each) + separator (9) + quit (24) = 141
    // + top & bottom PADDING_Y (12) = 153
    let layout = build_layout(false, Some(sample_bar_state()), None, 1000.0);

    assert_eq!(layout.width, PANEL_WIDTH);
    assert_eq!(layout.rows.len(), 7);
    assert_eq!(layout.rows.len(), layout.rows.capacity());
    assert_eq!(layout.rows[0].top, PADDING_Y);
    assert_eq!(layout.rows[0].height, ROW_HEIGHT);
    assert_eq!(layout.rows[1].top, PADDING_Y + ROW_HEIGHT);
    assert_eq!(layout.rows[1].height, SUBROW_HEIGHT);
    assert_eq!(layout.content_height, 153.0);
    assert_eq!(layout.viewport_height, 153.0);
    assert_eq!(layout.max_scroll, 0.0);
    assert!(!layout.is_scrollable());
}

#[test]
fn compute_layout_clamps_overflow_to_seventy_percent_of_screen_height() {
    let layout = build_layout(false, Some(many_workspaces_state(12)), None, 500.0);

    assert_eq!(layout.viewport_height, 350.0);
    assert!(layout.content_height > 350.0);
    assert_eq!(layout.max_scroll, layout.content_height - 350.0);
    assert!(layout.is_scrollable());
}

#[test]
fn compute_layout_handles_tiny_and_non_positive_screen_heights() {
    let state = many_workspaces_state(4);
    let tiny = build_layout(false, Some(Arc::clone(&state)), None, 10.0);
    assert_eq!(tiny.viewport_height, ROW_HEIGHT + PADDING_Y * 2.0);
    assert!(tiny.is_scrollable());

    let zero = build_layout(false, Some(Arc::clone(&state)), None, 0.0);
    assert_eq!(zero.viewport_height, zero.content_height);
    assert!(!zero.is_scrollable());

    let nan = build_layout(false, Some(state), None, f64::NAN);
    assert_eq!(nan.viewport_height, nan.content_height);
    assert!(!nan.is_scrollable());
}

#[test]
fn hover_highlight_excludes_gutter_and_clips_scrolled_rows() {
    let layout = build_layout(false, Some(many_workspaces_state(30)), None, 300.0);
    let row = &layout.rows[0];
    let width = layout.row_right_edge() - PADDING_X;
    assert_eq!(
        layout.hover_highlight_rect(0, 0.0),
        Some(Rect2D::new(
            PADDING_X,
            row.top + 1.0,
            width,
            row.height - 2.0
        ))
    );
    assert_eq!(
        layout.hover_highlight_rect(0, row.top + 5.0),
        Some(Rect2D::new(PADDING_X, 0.0, width, row.height - 6.0))
    );
    let scroll = layout.rows[12].top + 5.0 - layout.viewport_height;
    assert_eq!(
        layout.hover_highlight_rect(12, scroll),
        Some(Rect2D::new(
            PADDING_X,
            layout.viewport_height - 4.0,
            width,
            4.0
        ))
    );
    assert_eq!(layout.hover_highlight_rect(0, layout.max_scroll), None);
    assert_eq!(layout.hover_highlight_rect(1, 0.0), None);
    assert_eq!(layout.hover_highlight_rect(layout.rows.len(), 0.0), None);
}

#[test]
fn hit_test_distinguishes_clickable_rows_margins_and_scroll_offset() {
    // Unclamped first so we know exact rows, then clamped to 200.0 (~285.7 * 0.7 = 200)
    let layout = build_layout(false, Some(many_workspaces_state(8)), Some("v1.0.0"), 280.0);
    assert!(layout.is_scrollable());

    let mid_x = PANEL_WIDTH * 0.5;
    // Row 0 is Update info (non-clickable)
    assert_eq!(layout.hit_test(mid_x, layout.rows[0].top + 5.0, 0.0), None);
    // Row 1 is "Update now…" (clickable)
    assert_eq!(
        layout.hit_test(mid_x, layout.rows[1].top + 5.0, 0.0),
        Some(1)
    );
    // Row 3 is Separator (non-clickable)
    assert_eq!(layout.hit_test(mid_x, layout.rows[3].top + 2.0, 0.0), None);
    // Row 4 is Workspace 1 (clickable)
    assert_eq!(
        layout.hit_test(mid_x, layout.rows[4].top + 5.0, 0.0),
        Some(4)
    );
    // Row 5 is SubItem "Safari" (non-clickable)
    assert_eq!(layout.hit_test(mid_x, layout.rows[5].top + 5.0, 0.0), None);

    // Horizontal padding and scroll-gutter exclusions
    assert_eq!(
        layout.hit_test(PADDING_X - 0.1, layout.rows[1].top + 5.0, 0.0),
        None
    );
    assert_eq!(
        layout.hit_test(layout.row_right_edge(), layout.rows[1].top + 5.0, 0.0),
        None
    );
    let thumb = layout.scroll_thumb_rect(0.0).unwrap();
    assert!(layout.row_right_edge() <= thumb.x);
    assert_eq!(
        layout.hit_test(thumb.x, layout.rows[1].top + 5.0, 0.0),
        None
    );
    assert_eq!(
        layout.hit_test(PADDING_X, layout.rows[1].top + 5.0, 0.0),
        Some(1)
    );

    // Vertical viewport exclusions and non-finite guards
    assert_eq!(layout.hit_test(mid_x, -1.0, 0.0), None);
    assert_eq!(layout.hit_test(mid_x, layout.viewport_height, 0.0), None);
    assert_eq!(layout.hit_test(f64::NAN, 20.0, 0.0), None);
    assert_eq!(layout.hit_test(mid_x, f64::INFINITY, 0.0), None);

    // Scroll to the bottom so Quit (last row) aligns inside the viewport
    let last_idx = layout.rows.len() - 1;
    let quit_row = &layout.rows[last_idx];
    let quit_view_y = (quit_row.top + 5.0) - layout.max_scroll;
    assert_eq!(
        layout.hit_test(mid_x, quit_view_y, layout.max_scroll),
        Some(last_idx)
    );
    // Non-finite scroll clamps to 0.0, hitting row 1 instead of scrolled content
    assert_eq!(
        layout.hit_test(mid_x, layout.rows[1].top + 5.0, f64::NAN),
        Some(1)
    );
}

#[test]
fn clamp_scroll_handles_bounds_and_non_finite_values() {
    let layout = build_layout(false, Some(many_workspaces_state(8)), None, 200.0);
    assert_eq!(layout.clamp_scroll(-15.0), 0.0);
    assert_eq!(layout.clamp_scroll(25.0), 25.0);
    assert_eq!(
        layout.clamp_scroll(layout.max_scroll + 100.0),
        layout.max_scroll
    );
    assert_eq!(layout.clamp_scroll(f64::NAN), 0.0);
    assert_eq!(layout.clamp_scroll(f64::INFINITY), 0.0);
    assert_eq!(layout.clamp_scroll(f64::NEG_INFINITY), 0.0);
}

#[test]
fn fractional_scroll_places_hit_testing_and_highlight_on_the_rendered_edge() {
    let layout = build_layout(false, Some(many_workspaces_state(12)), None, 500.0);
    let raw = 0.26;
    let displayed = layout.displayed_scroll(raw, 2.0);
    assert_eq!(displayed, 0.5);
    let highlight = layout.hover_highlight_rect(0, displayed).unwrap();
    let bottom = layout.rows[0].top + layout.rows[0].height - displayed;
    assert_eq!(highlight.y + highlight.height, bottom - 1.0);
    assert_eq!(layout.hit_test(20.0, bottom - 0.01, displayed), Some(0));
    assert_eq!(layout.hit_test(20.0, bottom, displayed), None);
    assert_eq!(layout.hit_test(20.0, bottom, raw), Some(0));
    assert_eq!(layout.displayed_scroll(0.26, 1.0), 0.0);
    assert_eq!(layout.displayed_scroll(0.26 + 0.26, 1.0), 1.0);
}

#[test]
fn scroll_tiles_cover_exactly_the_viewport_without_prefetch() {
    let layout = build_layout(false, Some(many_workspaces_state(60)), None, 700.0);
    let tile_count = (layout.content_height / ROW_TILE_HEIGHT).ceil() as usize;
    assert_eq!(layout.scroll_tiles(-1.0).start, 0);
    assert_eq!(layout.scroll_tiles(f64::NAN), layout.scroll_tiles(0.0));
    assert_eq!(layout.scroll_tiles(layout.max_scroll + 1.0).end, tile_count);

    for offset in [0.0, ROW_TILE_HEIGHT, 511.5, 777.7, layout.max_scroll] {
        let tiles = layout.scroll_tiles(offset);
        assert_eq!(tiles.start, (offset / ROW_TILE_HEIGHT) as usize);
        assert_eq!(
            tiles.end,
            (((offset + layout.viewport_height) / ROW_TILE_HEIGHT).ceil() as usize).min(tile_count)
        );
        assert!(tiles.start as f64 * ROW_TILE_HEIGHT <= offset);
        assert!(tiles.end as f64 * ROW_TILE_HEIGHT >= offset + layout.viewport_height);
        assert!(tiles.len() <= layout.max_resident_tiles());
        assert!(tiles.len() < tile_count);
    }
}

#[test]
fn resident_tile_bound_follows_the_viewport_not_the_content() {
    let short = build_layout(false, Some(many_workspaces_state(30)), None, 700.0);
    let tall = build_layout(false, Some(many_workspaces_state(400)), None, 700.0);
    assert!(short.is_scrollable() && tall.is_scrollable());
    assert_eq!(short.max_resident_tiles(), tall.max_resident_tiles());
    assert!(tall.max_resident_tiles() * 2 < (tall.content_height / ROW_TILE_HEIGHT) as usize);

    for layout in [&short, &tall] {
        let bound = layout.max_resident_tiles();
        let mut offset = 0.0;
        while offset <= layout.max_scroll + 7.0 {
            assert!(
                layout.scroll_tiles(offset).len() <= bound,
                "offset {offset}"
            );
            offset += 7.0;
        }
    }

    let fits = build_layout(false, Some(many_workspaces_state(2)), None, 700.0);
    assert!(!fits.is_scrollable());
    assert_eq!(fits.max_resident_tiles(), fits.scroll_tiles(0.0).len());
}

#[test]
fn large_displays_bound_the_surface_pool_and_keep_the_last_action_reachable() {
    let layout = build_layout(false, Some(many_workspaces_state(400)), None, 2160.0);
    assert_eq!(layout.viewport_height, 400.0);
    assert!(layout.max_resident_tiles() <= 5);
    let last = layout.rows.last().unwrap();
    let y = last.top + last.height / 2.0 - layout.max_scroll;
    assert_eq!(
        layout.hit_test(20.0, y, layout.max_scroll),
        Some(layout.rows.len() - 1)
    );
    assert_eq!(last.kind.action(), Some(DropdownAction::Quit));
}

#[test]
fn scroll_thumb_rect_tracks_top_middle_bottom_and_min_height() {
    let short_layout = build_layout(false, Some(sample_bar_state()), None, 1000.0);
    assert_eq!(short_layout.scroll_thumb_rect(0.0), None);

    let long_layout = build_layout(false, Some(many_workspaces_state(60)), None, 350.0);
    assert!(long_layout.is_scrollable());

    let expected_x = PANEL_WIDTH - SCROLL_TRACK_MARGIN - SCROLL_TRACK_WIDTH;

    let top = long_layout.scroll_thumb_rect(0.0).unwrap();
    assert_eq!(top.x, expected_x);
    assert_eq!(top.width, SCROLL_TRACK_WIDTH);
    assert_eq!(top.y, PADDING_Y);
    assert_eq!(top.height, SCROLL_THUMB_MIN_HEIGHT);

    // Moderate overflow produces a proportional thumb taller than SCROLL_THUMB_MIN_HEIGHT
    let medium_layout = build_layout(false, Some(many_workspaces_state(8)), None, 400.0);
    let medium_thumb = medium_layout.scroll_thumb_rect(0.0).unwrap();
    assert!(medium_thumb.height > SCROLL_THUMB_MIN_HEIGHT);

    let mid = long_layout
        .scroll_thumb_rect(long_layout.max_scroll * 0.5)
        .unwrap();
    let track_height = long_layout.viewport_height - PADDING_Y * 2.0;
    let expected_mid_y = PADDING_Y + 0.5 * (track_height - mid.height);
    assert!((mid.y - expected_mid_y).abs() < 1e-9);

    let bottom = long_layout
        .scroll_thumb_rect(long_layout.max_scroll + 50.0)
        .unwrap();
    assert!((bottom.y + bottom.height - (long_layout.viewport_height - PADDING_Y)).abs() < 1e-9);
}

#[test]
fn anchor_panel_frame_appkit_aligns_and_clamps_across_displays() {
    let primary_screen = Rect2D::new(0.0, 0.0, 1440.0, 900.0);
    let panel_w = PANEL_WIDTH;
    let panel_h = 200.0;

    // Normal left-aligned button near center-right
    let normal_btn = Rect2D::new(1000.0, 875.0, 28.0, 24.0);
    let normal =
        anchor_panel_frame_appkit(normal_btn, primary_screen, primary_screen, panel_w, panel_h);
    assert_eq!(
        normal,
        Rect2D::new(1000.0, 875.0 - MENU_GAP_Y - panel_h, panel_w, panel_h)
    );

    // Rightmost status item with a right-side Dock: horizontal clamp uses full screen_frame,
    // not visible_frame, so the dropdown stays anchored under the top-right status icon.
    let visible_right_dock = Rect2D::new(0.0, 0.0, 1360.0, 875.0);
    let right_btn = Rect2D::new(1410.0, 875.0, 24.0, 24.0);
    let right = anchor_panel_frame_appkit(
        right_btn,
        primary_screen,
        visible_right_dock,
        panel_w,
        panel_h,
    );
    assert_eq!(right.x, primary_screen.width - SCREEN_EDGE_MARGIN - panel_w);

    // Left-edge status item (clamped inside left edge margin)
    let left_btn = Rect2D::new(0.0, 875.0, 24.0, 24.0);
    let left =
        anchor_panel_frame_appkit(left_btn, primary_screen, primary_screen, panel_w, panel_h);
    assert_eq!(left.x, SCREEN_EDGE_MARGIN);

    // Secondary monitor to the left and shifted vertically
    let secondary_screen = Rect2D::new(-1920.0, 120.0, 1920.0, 1080.0);
    let sec_btn = Rect2D::new(-40.0, 1175.0, 28.0, 24.0);
    let sec = anchor_panel_frame_appkit(
        sec_btn,
        secondary_screen,
        secondary_screen,
        panel_w,
        panel_h,
    );
    assert_eq!(
        sec.x,
        secondary_screen.x + secondary_screen.width - SCREEN_EDGE_MARGIN - panel_w
    );
    assert_eq!(sec.y, 1175.0 - MENU_GAP_Y - panel_h);

    // Bottom-edge clamp respects visible_frame bottom (above a bottom Dock)
    let visible_bottom_dock = Rect2D::new(0.0, 72.0, 1440.0, 803.0);
    let low_btn = Rect2D::new(500.0, 150.0, 28.0, 24.0);
    let clamped_low = anchor_panel_frame_appkit(
        low_btn,
        primary_screen,
        visible_bottom_dock,
        panel_w,
        panel_h,
    );
    assert_eq!(clamped_low.y, visible_bottom_dock.y + SCREEN_EDGE_MARGIN);

    // Tiny screen narrower than panel_width does not panic
    let tiny_screen = Rect2D::new(100.0, 50.0, 100.0, 100.0);
    let tiny = anchor_panel_frame_appkit(
        Rect2D::new(120.0, 130.0, 20.0, 20.0),
        tiny_screen,
        tiny_screen,
        panel_w,
        panel_h,
    );
    assert_eq!(tiny.x, tiny_screen.x + SCREEN_EDGE_MARGIN);
    assert_eq!(tiny.y, tiny_screen.y + SCREEN_EDGE_MARGIN);
}

#[test]
fn appkit_to_cg_rect_flips_y_relative_to_primary_screen_height() {
    // Primary 900pt-tall display: AppKit top at y + h = 871 -> CG top at 29
    let appkit_primary = Rect2D::new(1000.0, 671.0, PANEL_WIDTH, 200.0);
    let cg_primary = appkit_to_cg_rect(appkit_primary, 900.0);
    assert_eq!(cg_primary, Rect2D::new(1000.0, 29.0, PANEL_WIDTH, 200.0));

    // Secondary display positioned above primary (AppKit y = 1100, h = 200, top = 1300)
    // CG top is 900 - 1300 = -400
    let appkit_above = Rect2D::new(1920.0, 1100.0, PANEL_WIDTH, 200.0);
    let cg_above = appkit_to_cg_rect(appkit_above, 900.0);
    assert_eq!(cg_above, Rect2D::new(1920.0, -400.0, PANEL_WIDTH, 200.0));
}

#[test]
fn format_count_formats_zero_small_and_max_without_allocation() {
    let mut buf = [0u8; 20];
    assert_eq!(format_count(0, &mut buf), "0");
    assert_eq!(format_count(1, &mut buf), "1");
    assert_eq!(format_count(9, &mut buf), "9");
    assert_eq!(format_count(10, &mut buf), "10");
    assert_eq!(format_count(42, &mut buf), "42");
    assert_eq!(format_count(123_456, &mut buf), "123456");
    let max_expected = usize::MAX.to_string();
    assert_eq!(format_count(usize::MAX, &mut buf), max_expected);
}

#[test]
fn open_snapshot_stays_frozen_across_subsequent_publication_and_releases_on_close() {
    let published: Arc<Mutex<Option<Arc<BarState>>>> = Arc::new(Mutex::new(None));

    let state_v1 = sample_bar_state();
    let weak_v1 = Arc::downgrade(&state_v1);
    *published.lock().unwrap() = Some(state_v1);

    // Open dropdown 1 while state_v1 is published.
    let snap_1 = published.lock().unwrap().as_ref().map(Arc::clone);
    let layout_1 = build_layout(false, snap_1, None, 1000.0);
    assert!(Arc::ptr_eq(
        layout_1.snapshot().unwrap(),
        published.lock().unwrap().as_ref().unwrap()
    ));

    // Publish state_v2 while dropdown 1 remains open.
    let state_v2 = Arc::new(BarState {
        workspaces: vec![BarWorkspace {
            name: "1 · Code".into(),
            window_count: 1,
            active: true,
            locked: false,
            windows: vec![Arc::from("Alacritty")],
        }],
        active_workspace: 0,
    });
    let prev = published.lock().unwrap().replace(Arc::clone(&state_v2));
    drop(prev);

    // Open snapshot remains frozen on state_v1 even after publication replaced the controller slot.
    assert!(weak_v1.upgrade().is_some());
    assert_eq!(
        layout_1.workspace_row(0),
        Some(WorkspaceRow {
            label: "1 · Term",
            active: true,
            locked: false,
            count: Some(2),
        })
    );
    assert_eq!(
        layout_1.row_label(RowKind::SubItem {
            ws_idx: 0,
            win_idx: 0,
        }),
        Some("Ghostty")
    );
    assert_eq!(
        layout_1.row_label(RowKind::SubItem {
            ws_idx: 0,
            win_idx: 1,
        }),
        Some("Zed")
    );

    // Opening dropdown 2 picks up state_v2 cleanly.
    let snap_2 = published.lock().unwrap().as_ref().map(Arc::clone);
    let layout_2 = build_layout(false, snap_2, None, 1000.0);
    assert!(Arc::ptr_eq(layout_2.snapshot().unwrap(), &state_v2));
    assert_eq!(
        layout_2.workspace_row(0),
        Some(WorkspaceRow {
            label: "1 · Code",
            active: true,
            locked: false,
            count: Some(1),
        })
    );
    assert_eq!(
        layout_2.row_label(RowKind::SubItem {
            ws_idx: 0,
            win_idx: 0,
        }),
        Some("Alacritty")
    );

    // Closing dropdown 1 drops the last reference to state_v1.
    drop(layout_1);
    assert!(
        weak_v1.upgrade().is_none(),
        "frozen v1 snapshot must be freed once dropdown 1 closes"
    );
}

#[test]
fn workspace_row_reflects_locked_state_alongside_active_and_count() {
    let state = Arc::new(BarState {
        workspaces: vec![
            BarWorkspace {
                name: "1 · Term".into(),
                window_count: 3,
                active: true,
                locked: true,
                windows: vec![Arc::from("Ghostty"), Arc::from("Zed"), Arc::from("Safari")],
            },
            BarWorkspace {
                name: "2 · Empty".into(),
                window_count: 0,
                active: true,
                locked: true,
                windows: vec![],
            },
            BarWorkspace {
                name: "3 · Web".into(),
                window_count: 1,
                active: false,
                locked: false,
                windows: vec![Arc::from("Firefox")],
            },
        ],
        active_workspace: 0,
    });
    let layout = build_layout(false, Some(state), None, 1000.0);

    assert_eq!(
        layout.workspace_row(0),
        Some(WorkspaceRow {
            label: "1 · Term",
            active: true,
            locked: true,
            count: Some(3),
        })
    );
    assert_eq!(
        layout.workspace_row(1),
        Some(WorkspaceRow {
            label: "2 · Empty",
            active: true,
            locked: true,
            count: None,
        })
    );
    assert_eq!(
        layout.workspace_row(2),
        Some(WorkspaceRow {
            label: "3 · Web",
            active: false,
            locked: false,
            count: Some(1),
        })
    );
    assert_eq!(LOCKED_LABEL, "locked");
}

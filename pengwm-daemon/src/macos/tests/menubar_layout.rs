use super::*;
use pengwm_core::command::{BarState, BarWorkspace};

fn sample_bar_state() -> BarState {
    BarState {
        workspaces: vec![
            BarWorkspace {
                name: "1 · Term".into(),
                window_count: 2,
                active: true,
                windows: vec!["Ghostty".into(), "Zed".into()],
            },
            BarWorkspace {
                name: "2 · Web".into(),
                window_count: 0,
                active: false,
                windows: vec![],
            },
        ],
        active_workspace: 0,
    }
}

fn many_workspaces_state(count: usize) -> BarState {
    let workspaces = (0..count)
        .map(|i| BarWorkspace {
            name: format!("{} · WS{}", i + 1, i + 1),
            window_count: 2,
            active: i == 0,
            windows: vec!["Safari".into(), "Terminal".into()],
        })
        .collect();
    BarState {
        workspaces,
        active_workspace: 0,
    }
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
        RowKind::Action {
            label: "Quit".into(),
            action: DropdownAction::Quit,
        }
        .action(),
        Some(DropdownAction::Quit)
    );
    assert_eq!(
        RowKind::Workspace {
            label: "1 · Term".into(),
            active: true,
            count: Some(2),
            id: 1,
        }
        .action(),
        Some(DropdownAction::SwitchWorkspace(1))
    );
    assert_eq!(
        RowKind::SubItem {
            label: "Safari".into()
        }
        .action(),
        None
    );
    assert_eq!(
        RowKind::Info {
            label: "Status".into()
        }
        .action(),
        None
    );
    assert_eq!(RowKind::Separator.action(), None);
}

#[test]
fn build_rows_waiting_for_accessibility_ignores_state_and_update() {
    let state = sample_bar_state();
    let rows = build_rows(true, Some(&state), Some("v0.9.9"));
    assert_eq!(
        rows,
        vec![
            RowKind::Action {
                label: "PengWM needs Accessibility \u{26A0}".into(),
                action: DropdownAction::OpenAccessibility,
            },
            RowKind::Info {
                label: "Waiting for Accessibility\u{2026}".into(),
            },
            RowKind::Separator,
            RowKind::Action {
                label: "Quit PengWM".into(),
                action: DropdownAction::Quit,
            },
        ]
    );
}

#[test]
fn build_rows_none_state_shows_starting_placeholder_and_quit() {
    let rows = build_rows(false, None, None);
    assert_eq!(
        rows,
        vec![
            RowKind::Info {
                label: "Starting PengWM\u{2026}".into(),
            },
            RowKind::Separator,
            RowKind::Action {
                label: "Quit PengWM".into(),
                action: DropdownAction::Quit,
            },
        ]
    );
}

#[test]
fn build_rows_empty_workspaces_shows_no_workspaces_and_quit() {
    let state = BarState {
        workspaces: vec![],
        active_workspace: 0,
    };
    let rows = build_rows(false, Some(&state), None);
    assert_eq!(
        rows,
        vec![
            RowKind::Info {
                label: "No workspaces".into(),
            },
            RowKind::Separator,
            RowKind::Action {
                label: "Quit PengWM".into(),
                action: DropdownAction::Quit,
            },
        ]
    );
}

#[test]
fn build_rows_update_banner_and_populated_workspaces_parity() {
    let state = sample_bar_state();
    let rows = build_rows(false, Some(&state), Some("v0.6.23"));
    assert_eq!(
        rows,
        vec![
            RowKind::Info {
                label: "Update available: v0.6.23".into(),
            },
            RowKind::Action {
                label: "Update now\u{2026}".into(),
                action: DropdownAction::RunUpdateNow,
            },
            RowKind::Action {
                label: "Skip this version".into(),
                action: DropdownAction::SkipUpdate,
            },
            RowKind::Separator,
            RowKind::Workspace {
                label: "1 · Term".into(),
                active: true,
                count: Some(2),
                id: 1,
            },
            RowKind::SubItem {
                label: "Ghostty".into(),
            },
            RowKind::SubItem {
                label: "Zed".into(),
            },
            RowKind::Workspace {
                label: "2 · Web".into(),
                active: false,
                count: None,
                id: 2,
            },
            RowKind::SubItem {
                label: "(empty)".into(),
            },
            RowKind::Separator,
            RowKind::Action {
                label: "Quit PengWM".into(),
                action: DropdownAction::Quit,
            },
        ]
    );
}

#[test]
fn compute_layout_fits_without_scroll_and_accumulates_heights() {
    let rows = build_rows(false, Some(&sample_bar_state()), None);
    // 2 workspaces (24 each) + 3 subitems (20 each) + separator (9) + quit (24) = 141
    // + top & bottom PADDING_Y (12) = 153
    let layout = compute_layout(rows, 1000.0);

    assert_eq!(layout.width, PANEL_WIDTH);
    assert_eq!(layout.rows.len(), 7);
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
    let rows = build_rows(false, Some(&many_workspaces_state(12)), None);
    let layout = compute_layout(rows, 500.0);

    assert_eq!(layout.viewport_height, 350.0);
    assert!(layout.content_height > 350.0);
    assert_eq!(layout.max_scroll, layout.content_height - 350.0);
    assert!(layout.is_scrollable());
}

#[test]
fn compute_layout_handles_tiny_and_non_positive_screen_heights() {
    let rows = build_rows(false, Some(&many_workspaces_state(4)), None);
    let tiny = compute_layout(rows.clone(), 10.0);
    assert_eq!(tiny.viewport_height, ROW_HEIGHT + PADDING_Y * 2.0);
    assert!(tiny.is_scrollable());

    let zero = compute_layout(rows.clone(), 0.0);
    assert_eq!(zero.viewport_height, zero.content_height);
    assert!(!zero.is_scrollable());

    let nan = compute_layout(rows, f64::NAN);
    assert_eq!(nan.viewport_height, nan.content_height);
    assert!(!nan.is_scrollable());
}

#[test]
fn hit_test_distinguishes_clickable_rows_margins_and_scroll_offset() {
    let rows = build_rows(false, Some(&many_workspaces_state(8)), Some("v1.0.0"));
    // Unclamped first so we know exact rows, then clamped to 200.0 (~285.7 * 0.7 = 200)
    let layout = compute_layout(rows, 280.0);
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
    let rows = build_rows(false, Some(&many_workspaces_state(8)), None);
    let layout = compute_layout(rows, 200.0);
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
fn scroll_thumb_rect_tracks_top_middle_bottom_and_min_height() {
    let short_layout = compute_layout(build_rows(false, Some(&sample_bar_state()), None), 1000.0);
    assert_eq!(short_layout.scroll_thumb_rect(0.0), None);

    let long_layout = compute_layout(
        build_rows(false, Some(&many_workspaces_state(60)), None),
        350.0,
    );
    assert!(long_layout.is_scrollable());

    let expected_x = PANEL_WIDTH - SCROLL_TRACK_MARGIN - SCROLL_TRACK_WIDTH;

    let top = long_layout.scroll_thumb_rect(0.0).unwrap();
    assert_eq!(top.x, expected_x);
    assert_eq!(top.width, SCROLL_TRACK_WIDTH);
    assert_eq!(top.y, PADDING_Y);
    assert_eq!(top.height, SCROLL_THUMB_MIN_HEIGHT);

    // Moderate overflow produces a proportional thumb taller than SCROLL_THUMB_MIN_HEIGHT
    let medium_layout = compute_layout(
        build_rows(false, Some(&many_workspaces_state(8)), None),
        400.0,
    );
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

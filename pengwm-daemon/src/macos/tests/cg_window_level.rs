use super::*;

fn displays() -> Vec<DisplayInfo> {
    vec![
        DisplayInfo {
            id: 1,
            origin: (0, 25),
            size: (1920, 1055),
        },
        DisplayInfo {
            id: 2,
            origin: (1920, 0),
            size: (1920, 1080),
        },
    ]
}

fn candidate(
    window_id: WindowId,
    layer: i32,
    owner_pid: i32,
    alpha: Option<f64>,
    bounds: Rect,
) -> ClickWindowCandidate {
    ClickWindowCandidate {
        window_id,
        layer,
        owner_pid,
        alpha,
        bounds,
    }
}

fn classify_in_displays(
    x: f64,
    y: f64,
    displays: &[DisplayInfo],
    self_pid: i32,
    candidates: impl IntoIterator<Item = ClickWindowCandidate>,
) -> ClickTarget {
    let Some(display) = display_containing_click(displays, x, y) else {
        return ClickTarget::SystemUi;
    };
    classify_click_candidates(x, y, display, self_pid, candidates)
}

#[test]
fn normal_window_hit_returns_window_and_display() {
    let wins = [candidate(
        101,
        0,
        42,
        Some(1.0),
        Rect::new(10.0, 40.0, 500.0, 500.0),
    )];
    assert_eq!(
        classify_in_displays(100.0, 100.0, &displays(), 999, wins),
        ClickTarget::Window {
            window_id: 101,
            display_id: 1,
        }
    );
}

#[test]
fn floating_overlay_layer_3_hits_window() {
    let wins = [
        candidate(202, 3, 55, Some(1.0), Rect::new(1950.0, 50.0, 300.0, 200.0)),
        candidate(
            101,
            0,
            42,
            Some(1.0),
            Rect::new(1920.0, 0.0, 1920.0, 1080.0),
        ),
    ];
    assert_eq!(
        classify_in_displays(2000.0, 100.0, &displays(), 999, wins),
        ClickTarget::Window {
            window_id: 202,
            display_id: 2,
        }
    );
}

#[test]
fn system_ui_layers_and_self_pid_return_system_ui() {
    for (layer, owner_pid, bounds) in [
        (20, 10, Rect::new(100.0, 990.0, 800.0, 90.0)), // Dock bar
        (24, 10, Rect::new(0.0, 25.0, 1920.0, 30.0)),   // Menu bar
        (25, 10, Rect::new(1600.0, 25.0, 300.0, 400.0)), // Status / Control Center
        (101, 10, Rect::new(150.0, 150.0, 220.0, 300.0)), // PopUpMenu
        (3, 999, Rect::new(100.0, 100.0, 300.0, 60.0)), // PengWM pill/UI
    ] {
        let wins = [
            candidate(300, layer, owner_pid, Some(1.0), bounds),
            candidate(101, 0, 42, Some(1.0), Rect::new(0.0, 25.0, 1920.0, 1055.0)),
        ];
        let click_x = bounds.x + bounds.width / 2.0;
        let click_y = bounds.y + bounds.height / 2.0;
        assert_eq!(
            classify_in_displays(click_x, click_y, &displays(), 999, wins),
            ClickTarget::SystemUi,
            "layer={layer}, owner_pid={owner_pid} should classify as SystemUi"
        );
    }
}

#[test]
fn ultra_high_window_server_and_fullscreen_system_overlays_are_skipped() {
    let wins = [
        // Window Server full-screen overlay at layer 2147483646
        candidate(
            900,
            2147483646,
            0,
            Some(1.0),
            Rect::new(0.0, 0.0, 1920.0, 1080.0),
        ),
        // Full-screen Dock backdrop / dimmer at layer 20
        candidate(901, 20, 10, Some(1.0), Rect::new(0.0, 25.0, 1920.0, 1055.0)),
        // Underlying normal window
        candidate(101, 0, 42, Some(1.0), Rect::new(50.0, 50.0, 500.0, 500.0)),
    ];
    assert_eq!(
        classify_in_displays(100.0, 100.0, &displays(), 999, wins),
        ClickTarget::Window {
            window_id: 101,
            display_id: 1,
        }
    );

    // With only desktop underneath those overlays, click classifies as Desktop.
    let desktop_only = [wins[0], wins[1]];
    assert_eq!(
        classify_in_displays(100.0, 100.0, &displays(), 999, desktop_only),
        ClickTarget::Desktop { display_id: 1 }
    );
}

#[test]
fn transparent_and_zero_sized_windows_are_skipped() {
    let wins = [
        candidate(
            300,
            20,
            10,
            Some(0.0),
            Rect::new(100.0, 100.0, 400.0, 400.0),
        ),
        candidate(301, 24, 10, Some(1.0), Rect::new(0.0, 25.0, 0.0, 100.0)),
        candidate(101, 0, 42, None, Rect::new(50.0, 50.0, 400.0, 400.0)),
    ];
    assert_eq!(
        classify_in_displays(100.0, 100.0, &displays(), 999, wins),
        ClickTarget::Window {
            window_id: 101,
            display_id: 1,
        }
    );
}

#[test]
fn desktop_wallpaper_and_empty_area_return_desktop() {
    let wallpaper = [candidate(
        1,
        -2147483625,
        10,
        Some(1.0),
        Rect::new(0.0, 25.0, 1920.0, 1055.0),
    )];
    assert_eq!(
        classify_in_displays(100.0, 100.0, &displays(), 999, wallpaper),
        ClickTarget::Desktop { display_id: 1 }
    );

    let empty: [ClickWindowCandidate; 0] = [];
    assert_eq!(
        classify_in_displays(2000.0, 100.0, &displays(), 999, empty),
        ClickTarget::Desktop { display_id: 2 }
    );
}

#[test]
fn out_of_bounds_click_returns_system_ui() {
    let wins = [candidate(
        101,
        0,
        42,
        Some(1.0),
        Rect::new(0.0, 0.0, 1920.0, 25.0),
    )];
    // Menu bar strip above display 1's usable bounds (y < 25)
    assert_eq!(
        classify_in_displays(100.0, 10.0, &displays(), 999, wins),
        ClickTarget::SystemUi
    );
    // Outside all displays
    assert_eq!(
        classify_in_displays(-50.0, 100.0, &displays(), 999, wins),
        ClickTarget::SystemUi
    );
}

#[test]
fn streaming_classification_stops_on_first_hit() {
    struct StopOnSecond {
        step: usize,
    }
    impl Iterator for StopOnSecond {
        type Item = ClickWindowCandidate;
        fn next(&mut self) -> Option<Self::Item> {
            match self.step {
                0 => {
                    self.step += 1;
                    Some(candidate(
                        101,
                        0,
                        42,
                        Some(1.0),
                        Rect::new(10.0, 40.0, 500.0, 500.0),
                    ))
                }
                _ => panic!("streaming classifier must stop at the first hit"),
            }
        }
    }
    let target = classify_in_displays(100.0, 100.0, &displays(), 999, StopOnSecond { step: 0 });
    assert_eq!(
        target,
        ClickTarget::Window {
            window_id: 101,
            display_id: 1,
        }
    );
}

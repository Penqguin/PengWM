//! CG window-level lookup — the structural overlay signal (ADR-0002).
//!
//! "Shows on top on every workspace" is a non-normal `NSWindow.Level`
//! (0 = normal, 3 = floating, 8 = modal panel, ...). AX does not expose
//! levels, but `CGWindowListCopyWindowInfo` reports `kCGWindowLayer` per
//! on-screen window, and PengWM's window ids *are* CG window numbers
//! (`_AXUIElementGetWindow`). One snapshot answers for the whole screen,
//! so the poll path matches its windows against one map; the
//! notification path does a single-window query.
//!
//! This is how yabai (`window_level_is_standard`) and AeroSpace
//! (`windowLevelCache`) decide the same thing; see
//! `docs/research/untracked-windows.md`.

use std::collections::HashMap;

use pengwm_core::layout::Rect;
use pengwm_core::tree::WindowId;

use crate::adapter::{ClickTarget, DisplayInfo};

use super::cf::{
    self, CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef, CFDictionaryRef, CFRef,
};

const LAYER_NORMAL: i32 = 0;
const LAYER_SYSTEM_UI_MIN: i32 = 20;
const LAYER_SYSTEM_UI_MAX: i32 = 1000;

#[allow(non_upper_case_globals)]
const kCGNullWindowID: u32 = 0;
#[allow(non_upper_case_globals)]
const kCGWindowListOptionOnScreenOnly: u32 = 1 << 0;
#[allow(non_upper_case_globals)]
const kCGWindowListOptionIncludingWindow: u32 = 1 << 3;
#[allow(non_upper_case_globals)]
const kCGWindowListOptionExcludeDesktopElements: u32 = 1 << 4;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> CFArrayRef;
}

fn copy_window_info(option: u32, relative_to_window: u32) -> Option<CFRef<CFArrayRef>> {
    unsafe { CFRef::from_create(CGWindowListCopyWindowInfo(option, relative_to_window)) }
}

/// On-screen window id → CG level, from one `CGWindowListCopyWindowInfo`
/// snapshot. Windows that dropped out between the AX poll and this call
/// simply have no entry; callers treat absence as "normal level"
/// (conservative: the subrole classification stands).
pub fn window_levels() -> HashMap<WindowId, i32> {
    let mut levels = HashMap::new();
    let Some(list) = copy_window_info(
        kCGWindowListOptionOnScreenOnly | kCGWindowListOptionExcludeDesktopElements,
        kCGNullWindowID,
    ) else {
        return levels;
    };
    unsafe {
        let array_ref = list.ptr();
        for i in 0..CFArrayGetCount(array_ref) {
            let dict_ref = CFArrayGetValueAtIndex(array_ref, i) as CFDictionaryRef;
            if dict_ref.is_null() {
                continue;
            }
            let (Some(number), Some(layer)) = (
                cf::dict_get_i64(dict_ref, "kCGWindowNumber"),
                cf::dict_get_i64(dict_ref, "kCGWindowLayer"),
            ) else {
                continue;
            };
            levels.insert(number as WindowId, layer as i32);
        }
    }
    levels
}

/// Frame of the window with `number`, from a targeted single-window CG
/// query (`kCGWindowListOptionIncludingWindow`). `None` when the window
/// does not exist or has no readable bounds.
pub fn window_cg_frame(window_id: WindowId) -> Option<pengwm_core::layout::Rect> {
    let list = copy_window_info(kCGWindowListOptionIncludingWindow, window_id as u32)?;
    unsafe {
        let array_ref = list.ptr();
        for i in 0..CFArrayGetCount(array_ref) {
            let dict_ref = CFArrayGetValueAtIndex(array_ref, i) as CFDictionaryRef;
            if dict_ref.is_null() {
                continue;
            }
            if cf::dict_get_i64(dict_ref, "kCGWindowNumber") != Some(window_id as i64) {
                continue;
            }
            let Some(bounds_ref) = cf::dict_get_dict(dict_ref, "kCGWindowBounds") else {
                continue;
            };
            let (Some(x), Some(y), Some(w), Some(h)) = (
                cf::dict_get_f64(bounds_ref, "X"),
                cf::dict_get_f64(bounds_ref, "Y"),
                cf::dict_get_f64(bounds_ref, "Width"),
                cf::dict_get_f64(bounds_ref, "Height"),
            ) else {
                continue;
            };
            return Some(pengwm_core::layout::Rect::new(x, y, w, h));
        }
    }
    None
}

/// Level of one window from a targeted single-window CG query
/// (`kCGWindowListOptionIncludingWindow`, 1-element `CFArray` instead of
/// copying all system windows).
pub fn window_level(window_id: WindowId) -> Option<i32> {
    let list = copy_window_info(kCGWindowListOptionIncludingWindow, window_id as u32)?;
    unsafe {
        let array_ref = list.ptr();
        for i in 0..CFArrayGetCount(array_ref) {
            let dict_ref = CFArrayGetValueAtIndex(array_ref, i) as CFDictionaryRef;
            if dict_ref.is_null() {
                continue;
            }
            if cf::dict_get_i64(dict_ref, "kCGWindowNumber") == Some(window_id as i64) {
                return cf::dict_get_i64(dict_ref, "kCGWindowLayer").map(|layer| layer as i32);
            }
        }
    }
    None
}

/// Snapshot entry for one on-screen CG window in front-to-back order.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ClickWindowCandidate {
    pub window_id: WindowId,
    pub layer: i32,
    pub owner_pid: i32,
    pub alpha: Option<f64>,
    pub bounds: Rect,
}

fn display_containing_click(displays: &[DisplayInfo], x: f64, y: f64) -> Option<&DisplayInfo> {
    displays.iter().find(|d| {
        let rect = Rect::new(
            d.origin.0 as f64,
            d.origin.1 as f64,
            d.size.0 as f64,
            d.size.1 as f64,
        );
        rect.contains_point(x, y)
    })
}

fn covers_full_display(bounds: Rect, display: &DisplayInfo) -> bool {
    bounds.width >= display.size.0 as f64 - 2.0 && bounds.height >= display.size.1 as f64 - 2.0
}

fn classify_click_candidate(
    x: f64,
    y: f64,
    display: &DisplayInfo,
    self_pid: i32,
    win: ClickWindowCandidate,
) -> Option<ClickTarget> {
    let display_id = display.id;
    if win.bounds.width <= 0.0 || win.bounds.height <= 0.0 {
        return None;
    }
    if !win.bounds.contains_point(x, y) {
        return None;
    }
    if win.alpha.is_some_and(|a| a <= 0.0) {
        return None;
    }
    if win.owner_pid == self_pid {
        return Some(ClickTarget::SystemUi);
    }
    if win.layer >= LAYER_SYSTEM_UI_MIN {
        // Skip ultra-high Window Server / cursor / screen-saver overlays
        // (layer >= 1000) and full-display click-through backdrops/dimmers
        // (e.g. Dock's full-screen backdrop at layer 20).
        if win.layer >= LAYER_SYSTEM_UI_MAX || covers_full_display(win.bounds, display) {
            return None;
        }
        return Some(ClickTarget::SystemUi);
    }
    if win.layer < LAYER_NORMAL {
        return Some(ClickTarget::Desktop { display_id });
    }
    Some(ClickTarget::Window {
        window_id: win.window_id,
        display_id,
    })
}

/// Pure front-to-back click classification over an ordered CG window slice for
/// the display containing `(x, y)`.
#[cfg(test)]
pub(crate) fn classify_click_candidates(
    x: f64,
    y: f64,
    display: &DisplayInfo,
    self_pid: i32,
    candidates: impl IntoIterator<Item = ClickWindowCandidate>,
) -> ClickTarget {
    for win in candidates {
        if let Some(target) = classify_click_candidate(x, y, display, self_pid, win) {
            return target;
        }
    }

    ClickTarget::Desktop {
        display_id: display.id,
    }
}

/// Classify a passive left mouse-down coordinate `(x, y)` against the live
/// on-screen CG window list (front-to-back order) and active displays.
/// Streams lazily over the `CFArray` without allocating a candidate `Vec`.
pub fn classify_click_at(x: f64, y: f64, displays: &[DisplayInfo], self_pid: i32) -> ClickTarget {
    let Some(display) = display_containing_click(displays, x, y) else {
        return ClickTarget::SystemUi;
    };
    let Some(list) = copy_window_info(kCGWindowListOptionOnScreenOnly, kCGNullWindowID) else {
        return ClickTarget::SystemUi;
    };

    unsafe {
        let array_ref = list.ptr();
        for i in 0..CFArrayGetCount(array_ref) {
            let dict_ref = CFArrayGetValueAtIndex(array_ref, i) as CFDictionaryRef;
            if dict_ref.is_null() {
                continue;
            }
            let (Some(number), Some(layer), Some(owner_pid), Some(bounds_ref)) = (
                cf::dict_get_i64(dict_ref, "kCGWindowNumber"),
                cf::dict_get_i64(dict_ref, "kCGWindowLayer"),
                cf::dict_get_i64(dict_ref, "kCGWindowOwnerPID"),
                cf::dict_get_dict(dict_ref, "kCGWindowBounds"),
            ) else {
                continue;
            };
            let (Some(bx), Some(by), Some(bw), Some(bh)) = (
                cf::dict_get_f64(bounds_ref, "X"),
                cf::dict_get_f64(bounds_ref, "Y"),
                cf::dict_get_f64(bounds_ref, "Width"),
                cf::dict_get_f64(bounds_ref, "Height"),
            ) else {
                continue;
            };
            let candidate = ClickWindowCandidate {
                window_id: number as WindowId,
                layer: layer as i32,
                owner_pid: owner_pid as i32,
                alpha: cf::dict_get_f64(dict_ref, "kCGWindowAlpha"),
                bounds: Rect::new(bx, by, bw, bh),
            };
            if let Some(target) = classify_click_candidate(x, y, display, self_pid, candidate) {
                return target;
            }
        }
    }

    ClickTarget::Desktop {
        display_id: display.id,
    }
}

#[cfg(test)]
mod tests {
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
}

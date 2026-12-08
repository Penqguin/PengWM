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
#[path = "tests/cg_window_level.rs"]
mod tests;

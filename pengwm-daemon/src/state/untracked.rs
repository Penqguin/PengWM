use crate::adapter::DisplayInfo;
use pengwm_core::layout::Rect;
use pengwm_core::tree::WindowId;

use super::StateManager;

/// Stacking restoration after visibility transitions (ADR-0002): raises the
/// shown workspace's popups/overlays, then untracked level-0 `float_apps` and
/// popped-out windows so they stay above newly revealed tiles.
impl StateManager {
    /// Capture before the switch's AX writes; logical workspace focus
    /// deliberately has no entry for these overlays.
    pub(super) fn focused_cross_workspace_overlay_on(
        &self,
        monitor: u32,
        displays: &[DisplayInfo],
    ) -> Option<WindowId> {
        if !self.store.has_cross_workspace_overlays() {
            return None;
        }
        let id = self.os_focused_window()?;
        if !self.store.is_cross_workspace_overlay(id) {
            return None;
        }
        let rect = self.os.window_rect(id)?;
        (display_containing_point(displays, rect) == Some(monitor)).then_some(id)
    }

    /// Restore stacking for `monitor`, or every active un-gated monitor when `None`.
    pub(super) fn reveal_stack(&mut self, monitor: Option<u32>) {
        if let Some(monitor) = monitor {
            if !self.display_may_act(monitor) {
                log::debug!(
                    "reveal_stack: display {} on a non-first native desktop — deferred",
                    monitor
                );
                return;
            }
        }
        // Raise workspace popups/overlays first, then cross-workspace overlays on top.
        let shown: Vec<usize> = match monitor {
            Some(mon) => self.displays.visible_on(mon).into_iter().collect(),
            None => self
                .displays
                .active()
                .iter()
                .filter(|(mon, _)| self.display_may_act(**mon))
                .map(|(_, idx)| *idx)
                .collect(),
        };
        for idx in shown {
            for wid in self.workspaces[idx].overlay_iter() {
                log::debug!("reveal_stack: popup {} re-raised", wid);
                self.os.raise_window(wid);
            }
        }
        self.raise_untracked_windows(monitor);
    }

    /// Raise cross-workspace overlays (untracked and popped-out windows) on
    /// `monitor`, or across all un-gated displays when `None`.
    pub(super) fn raise_untracked_windows(&mut self, monitor: Option<u32>) {
        if !self.store.has_cross_workspace_overlays() {
            return;
        }
        if let Some(monitor) = monitor {
            if !self.display_may_act(monitor) {
                return;
            }
        }
        let untracked: Vec<WindowId> = self
            .store
            .all_window_pids()
            .keys()
            .copied()
            .filter(|&wid| self.store.is_cross_workspace_overlay(wid))
            .collect();
        if untracked.is_empty() {
            return;
        }
        let displays = self.os.active_displays();
        let hidden = self.os.windows_are_hidden(&untracked);
        for wid in untracked {
            if hidden.get(&wid) == Some(&true) {
                continue;
            }
            let skip = match monitor {
                Some(monitor) => {
                    let Some(rect) = self.os.window_rect(wid) else {
                        continue;
                    };
                    display_containing_point(&displays, rect) != Some(monitor)
                }
                // Global raise (wake / reveal_all): an overlay sitting on
                // a Space-gated display must not be re-stacked either.
                None if !self.space_gate.has_gated_displays() => false,
                None => {
                    let Some(rect) = self.os.window_rect(wid) else {
                        continue;
                    };
                    display_containing_point(&displays, rect)
                        .is_some_and(|monitor| !self.display_may_act(monitor))
                }
            };
            if skip {
                continue;
            }
            log::debug!("raising untracked window {} (visibility changed)", wid);
            self.os.raise_window(wid);
        }
    }
}

/// ID of the display whose bounds contain `rect`'s center.
pub(super) fn display_containing_point(displays: &[DisplayInfo], rect: Rect) -> Option<u32> {
    let cx = rect.x + rect.width / 2.0;
    let cy = rect.y + rect.height / 2.0;
    for display in displays {
        let (ox, oy) = display.origin;
        let (w, h) = display.size;
        if Rect::new(ox as f64, oy as f64, w as f64, h as f64).contains_point(cx, cy) {
            return Some(display.id);
        }
    }
    None
}

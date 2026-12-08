use crate::adapter::DisplayInfo;
use pengwm_core::layout::Rect;
use pengwm_core::tree::WindowId;

use super::StateManager;

/// Owns the stacking-restoration funnel (ADR-0002). Untracked windows
/// are store-tracked, tree-less overlays: macOS keeps a level ≠ 0 window
/// above the normal layer on its own, but a level-0 `float_apps` window
/// (System Settings) stacks against the newly shown tree after every
/// workspace switch. `reveal_stack` restores stacking at every visibility
/// transition — explicit switches, `reveal_all`
/// and the wake resync: the shown workspace's popups re-assert on top
/// (the switch-back raise, Q9) and the untracked overlays follow, because
/// macOS stacking after un-hide is unspecified.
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

    /// Restore stacking after a visibility change. `monitor` scopes the
    /// pass to the monitor whose visible workspace changed (the
    /// containing-rect resolution is the helper popups share); `None`
    /// restores on every monitor (wake resync / reveal_all: stacking is
    /// globally unset). Previously only the explicit-switch path raised
    /// popups; the other transitions left them buried under the tree.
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
        // Popups of the workspace(s) coming into view are raised first,
        // then the untracked overlays — overlays end above popups, as the
        // explicit switch path always stacked them.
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

    /// Raise untracked windows after a visibility change. `monitor` scopes
    /// the pass to the monitor whose visible workspace changed (the
    /// containing-rect resolution is the helper popups share); `None`
    /// raises on every monitor (wake resync: stacking is globally unset).
    ///
    /// Asks the store's routing verdict or session-local pop-out state,
    /// not the evictable element cache.
    pub(super) fn raise_untracked_windows(&mut self, monitor: Option<u32>) {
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

/// Flat id of the display whose bounds contain `rect`'s center. The shared
/// containment math: arguments in, one answer — no monitor arithmetic at
/// any call site.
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

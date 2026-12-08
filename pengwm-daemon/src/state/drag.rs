use std::collections::HashMap;
use std::time::{Duration, Instant};

use pengwm_core::layout::Rect;
use pengwm_core::tree::WindowId;
use pengwm_core::workspace::{position_of_window, Workspace};

const SWAP_HOLD_DURATION: Duration = Duration::from_secs(2);
const DRAG_IDLE_TIMEOUT: Duration = Duration::from_millis(500);

/// Outcome of `DragState::on_tick` — the caller (StateManager) owns
/// `apply_layout` / workspace mutation, the drag tracker only decides.
#[derive(Debug, PartialEq)]
pub enum DragTickAction {
    /// Swap `drag` and `target` in their workspace.
    Swap {
        workspace_idx: usize,
        drag: WindowId,
        target: WindowId,
    },
    /// No overlap target and idle timeout elapsed — snap back to tiled layout.
    SnapBack {
        workspace_idx: usize,
    },
    None,
}

/// Drag-to-swap state: the window being dragged, the window currently under
/// the cursor, and the two timers that gate the swap vs snap-back. Owns only
/// timer/window ids; tiled layout rects are computed on demand from the
/// dragged window's workspace and borrowed on each `on_moved` call so
/// `window_at_point` hit-testing stays local to this module.
pub struct DragState {
    drag_window: Option<WindowId>,
    overlap_target: Option<WindowId>,
    overlap_start: Option<Instant>,
    last_move: Option<Instant>,
}

impl DragState {
    pub fn new() -> Self {
        Self {
            drag_window: None,
            overlap_target: None,
            overlap_start: None,
            last_move: None,
        }
    }

    pub fn drag_window(&self) -> Option<WindowId> {
        self.drag_window
    }

    #[cfg(test)]
    pub fn overlap_target(&self) -> Option<WindowId> {
        self.overlap_target
    }

    #[cfg(test)]
    pub fn is_idle(&self) -> bool {
        self.drag_window.is_none()
    }

    pub fn clear(&mut self) {
        self.drag_window = None;
        self.overlap_target = None;
        self.overlap_start = None;
        self.last_move = None;
    }

    /// Clear drag state when `window_id` is either the dragged window or the
    /// overlap target so a removed or parked window cannot trigger a stale swap
    /// or snap-back.
    pub(super) fn clear_for_window(&mut self, window_id: WindowId) {
        if self.drag_window == Some(window_id) || self.overlap_target == Some(window_id) {
            self.clear();
        }
    }

    /// Called on every `WindowMoved` AX notification. Updates timers and
    /// recomputes the overlap target via `layout::window_at_point`.
    pub fn on_moved(
        &mut self,
        window_id: WindowId,
        x: f64,
        y: f64,
        workspaces: &[Workspace],
        rects: &HashMap<WindowId, Rect>,
        now: Instant,
    ) {
        self.drag_window = Some(window_id);
        self.last_move = Some(now);

        if position_of_window(workspaces, window_id).is_none() {
            return;
        }

        let Some(r) = rects.get(&window_id) else {
            return;
        };
        let cx = x + r.width / 2.0;
        let cy = y + r.height / 2.0;
        let new_target = pengwm_core::layout::window_at_point(rects, cx, cy, window_id);

        match (self.overlap_target, new_target) {
            (Some(t), Some(nt)) if t == nt => {
                // same target — swap timing handled in on_tick
            }
            (_, Some(nt)) => {
                self.overlap_target = Some(nt);
                self.overlap_start = Some(now);
            }
            (_, None) => {
                self.overlap_target = None;
                self.overlap_start = None;
            }
        }
    }

    /// Called every ~50 ms from `StateManager::on_tick`. Returns the action the
    /// caller should execute (swap or snap-back); the tracker clears itself when
    /// it returns a non-None action.
    pub fn on_tick(
        &mut self,
        now: Instant,
        workspaces: &[Workspace],
        active_workspace_idx: usize,
    ) -> DragTickAction {
        // Check swap hold first — runs even when move notifications stop (user
        // holds window still over a target).
        if let (Some(drag), Some(target)) = (self.drag_window, self.overlap_target) {
            if let Some(start) = self.overlap_start {
                if now.duration_since(start) >= SWAP_HOLD_DURATION {
                    if let Some(ws_idx) = position_of_window(workspaces, drag) {
                        let action = DragTickAction::Swap {
                            workspace_idx: ws_idx,
                            drag,
                            target,
                        };
                        self.clear();
                        return action;
                    }
                    self.clear();
                    return DragTickAction::None;
                }
            }
        }

        // Only snap back when there's no active overlap target — otherwise the
        // 500 ms idle timeout would kill the swap before the 2 s hold.
        if let Some(last_move) = self.last_move {
            if self.overlap_target.is_none() && now.duration_since(last_move) >= DRAG_IDLE_TIMEOUT {
                if self.drag_window.is_some() {
                    let action = DragTickAction::SnapBack {
                        workspace_idx: active_workspace_idx,
                    };
                    self.clear();
                    return action;
                }
                self.clear();
            }
        }

        DragTickAction::None
    }
}

impl Default for DragState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "tests/unit/drag.rs"]
mod tests;

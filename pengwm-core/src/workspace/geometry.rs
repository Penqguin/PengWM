use std::collections::{HashMap, HashSet};

use crate::layout::Rect;
use crate::tree::WindowId;

use super::{Workspace, POPUP_RATIO_MIN};

impl Workspace {
    /// Compute global-coordinate rects for every window using the stored monitor
    /// geometry. Tiling is always computed underneath; when `magnified` is set
    /// the magnified window is overwritten with a centered 75%x75% overlay
    /// (tmux-popup style) inside the display bounds + outer gap. Popup
    /// members are emitted into the same map — tracked but never tiled, each
    /// a centered overlay above the tiling.
    pub fn layout(&self, gap_inner: f64, gap_outer: f64) -> HashMap<WindowId, Rect> {
        let monitor_rect = Rect::new(
            0.0,
            0.0,
            self.monitor_size.0 as f64,
            self.monitor_size.1 as f64,
        );
        let inset = crate::layout::inset_rect(monitor_rect, gap_outer);
        let mut output = HashMap::new();

        if let Some(root) = self.root {
            crate::layout::calculate_layout(root, inset, &self.arena, &mut output, gap_inner);
        }
        if let Some(mag) = self.magnified {
            if output.contains_key(&mag) {
                output.insert(
                    mag,
                    crate::layout::centered_overlay_rect(
                        inset,
                        self.magnify_ratio.clamp(POPUP_RATIO_MIN, 1.0),
                    ),
                );
            }
        }
        let ratio = self.popup_ratio.clamp(POPUP_RATIO_MIN, 1.0);
        for wid in self.overlay_ids() {
            output.insert(wid, crate::layout::centered_overlay_rect(inset, ratio));
        }
        for rect in output.values_mut() {
            *rect = crate::layout::screen_local_to_global(*rect, self.monitor_origin);
        }

        output
    }

    /// Tiled, non-magnified windows sitting along the workspace's top row.
    /// Top-band clamping checks only apply to these windows; magnified tiles,
    /// popups, and pending overlays are excluded.
    pub fn top_edge_tiles(&self, rects: &HashMap<WindowId, Rect>) -> HashSet<WindowId> {
        let tiled_windows = self.all_windows();
        let Some(top_y) = tiled_windows
            .iter()
            .filter(|wid| self.magnified != Some(**wid))
            .filter_map(|wid| rects.get(wid).map(|rect| rect.y))
            .min_by(f64::total_cmp)
        else {
            return HashSet::new();
        };
        tiled_windows
            .into_iter()
            .filter(|wid| self.magnified != Some(*wid))
            .filter(|wid| {
                rects
                    .get(wid)
                    .is_some_and(|rect| (rect.y - top_y).abs() <= 1.0)
            })
            .collect()
    }

    /// Whether `window_id` is a workspace-bound popup member. Popups are
    /// tracked but never tiled; a window is either in the tree or a popup,
    /// never both (`add_popup` refuses tiled ids).
    pub fn is_popup(&self, window_id: WindowId) -> bool {
        self.popups.contains(&window_id)
    }

    /// The popup member ids. Callers exclude these from tree-only funnels
    /// (drag hit-testing, capacity, the misplaced sweep) and raise them on
    /// switch-back reveal.
    pub fn popup_ids(&self) -> Vec<WindowId> {
        self.popups.clone()
    }

    /// Toggle magnify on the focused window: pin it as the overlay, or
    /// unpin if it is already magnified. Pinned across focus changes.
    pub fn toggle_magnify(&mut self) {
        let focused = self.focused_window_id();
        match (focused, self.magnified) {
            (Some(f), Some(m)) if f == m => self.magnified = None,
            (Some(f), _) => self.magnified = Some(f),
            (None, _) => self.magnified = None,
        }
    }

    /// Clear a stale magnify pin (close / untrack path).
    pub fn clear_magnify_if(&mut self, window_id: WindowId) {
        if self.magnified == Some(window_id) {
            self.magnified = None;
        }
    }

    /// Global-coordinate origin of the monitor this workspace tiles on.
    pub fn set_monitor_origin(&mut self, origin: (i32, i32)) {
        self.monitor_origin = origin;
    }

    pub fn monitor_origin(&self) -> (i32, i32) {
        self.monitor_origin
    }

    pub fn monitor_size(&self) -> (u32, u32) {
        self.monitor_size
    }

    pub fn update_monitor_geometry(&mut self, origin: (i32, i32), size: (u32, u32)) {
        self.monitor_origin = origin;
        self.monitor_size = size;
    }

    /// Assign a seat to a live display: the output id and its geometry in
    /// one call. Geometry-when-reseating is the invariant the split-brain
    /// used to break — an assignment without the refresh tiled into no-
    /// man's land (the stale-origin bug) — so callers reseat instead of
    /// assigning, and the pair is unrepresentable.
    pub fn reseat(&mut self, monitor_id: u32, origin: (i32, i32), size: (u32, u32)) {
        self.monitor_id = monitor_id;
        self.monitor_origin = origin;
        self.monitor_size = size;
    }
}

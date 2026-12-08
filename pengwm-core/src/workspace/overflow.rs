use serde::{Deserialize, Serialize};

use super::Workspace;
use crate::tree::WindowId;

/// Declaration order is admission priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum PendingKind {
    Returning,
    Explicit,
    Traveling,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingWindow {
    pub window_id: WindowId,
    pub kind: PendingKind,
    pub order: u64,
}

impl Workspace {
    pub fn owns(&self, id: WindowId) -> bool {
        self.find_window(id).is_some() || self.is_popup(id) || self.pending_window(id).is_some()
    }

    pub fn pending_window(&self, id: WindowId) -> Option<PendingWindow> {
        self.pending.iter().find(|p| p.window_id == id).copied()
    }

    pub fn add_pending(&mut self, window: PendingWindow) {
        if !self.owns(window.window_id) {
            self.pending.push(window);
            self.pending.sort_by_key(|p| p.order);
        }
    }

    pub fn remove_pending(&mut self, id: WindowId) {
        self.pending.retain(|p| p.window_id != id);
        self.clear_overlay_focus(id);
    }

    pub fn clear_overlay_focus(&mut self, id: WindowId) {
        if self.focused_overlay == Some(id) {
            self.focused_overlay = None;
        }
    }

    /// The render set: every window drawn as a centered overlay above
    /// the tiling — pending (overflow) windows plus popups. Not a
    /// membership answer: use `owns` for that.
    pub fn overlay_iter(&self) -> impl Iterator<Item = WindowId> + '_ {
        self.pending
            .iter()
            .map(|p| p.window_id)
            .chain(self.popups.iter().copied())
    }

    /// True when `window_id` is an overlay (pending overflow or popup).
    pub fn is_overlay(&self, window_id: WindowId) -> bool {
        self.is_popup(window_id) || self.pending_window(window_id).is_some()
    }

    /// Fill slots atomically in priority/opening order. Ownership stays here.
    pub fn fill_slots(&mut self, capacity: usize) -> Vec<WindowId> {
        let mut candidates = self.pending.clone();
        candidates.sort_by_key(|p| (p.kind, p.order));
        let available = capacity.saturating_sub(self.window_count());
        let focused = self.focused_window_id();
        let mut admitted = Vec::new();
        for window in candidates.into_iter().take(available) {
            self.remove_pending(window.window_id);
            self.add_window(window.window_id, None);
            admitted.push(window.window_id);
        }
        if let Some(id) = focused.filter(|id| self.owns(*id)) {
            self.focus_window(id);
        }
        admitted
    }

    pub fn cycle_window(&mut self, backward: bool) -> Option<WindowId> {
        let len = self.owned_count();
        if len == 0 {
            return None;
        }
        let current = self
            .focused_window_id()
            .and_then(|id| self.owned_iter().position(|i| i == id));
        let next = match (current, backward) {
            (Some(i), true) => (i + len - 1) % len,
            (Some(i), false) => (i + 1) % len,
            (None, true) => len - 1,
            (None, false) => 0,
        };
        let target = self.owned_iter().nth(next)?;
        self.focus_window(target);
        Some(target)
    }
}

#[cfg(test)]
#[path = "tests/overflow.rs"]
mod tests;

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use pengwm_core::tree::WindowId;
use pengwm_core::workspace::PendingWindow;
#[cfg(test)]
use pengwm_core::workspace::{position_of_member, Workspace};

const RECONCILE_INTERVAL: Duration = Duration::from_secs(1);

/// First-classification-wins routing decision (ADR-0002), retained in the store
/// so AX element-cache eviction never reclassifies a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutingVerdict {
    /// Tiled into a workspace tree (or waiting to tile at capacity).
    Tiled,
    /// Workspace-bound popup: dialogs, floating panels, restricted apps.
    Popup,
    /// Cross-workspace untracked overlay (level-gated or `float_apps`).
    Untracked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ParkReason {
    /// Minimized to the Dock or hidden in place (`AXMinimized`/`AXHidden`).
    Hide,
    /// Native fullscreen (`AXFullScreen`) — macOS owns the geometry now.
    Fullscreen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParkedEntry {
    pub idx: usize,
    pub popup: bool,
    pub pending: Option<PendingWindow>,
    pub reason: ParkReason,
}

/// Tracks window↔PID ownership, parked windows, routing verdicts, and identities.
pub struct WindowStore {
    window_pids: HashMap<WindowId, i32>,
    pid_to_windows: HashMap<i32, Vec<WindowId>>,
    parked: HashMap<WindowId, ParkedEntry>,
    routed: HashMap<WindowId, RoutingVerdict>,
    popped_out: HashSet<WindowId>,
    last_reconcile: Instant,
    orders: HashMap<WindowId, u64>,
    next_order: u64,
    identities: HashMap<WindowId, crate::adapter::LiveWindowIdentity>,
}

impl WindowStore {
    pub fn new() -> Self {
        Self {
            window_pids: HashMap::new(),
            pid_to_windows: HashMap::new(),
            parked: HashMap::new(),
            routed: HashMap::new(),
            popped_out: HashSet::new(),
            orders: HashMap::new(),
            next_order: 0,
            identities: HashMap::new(),
            last_reconcile: Instant::now(),
        }
    }

    #[cfg(test)]
    pub fn with_last_reconcile(last: Instant) -> Self {
        Self {
            last_reconcile: last,
            ..Self::new()
        }
    }

    // -- pid maps -----------------------------------------------------------

    pub fn register(&mut self, window_id: WindowId, pid: i32) {
        if let std::collections::hash_map::Entry::Vacant(e) = self.window_pids.entry(window_id) {
            e.insert(pid);
            self.pid_to_windows.entry(pid).or_default().push(window_id);
        }
        self.parked.remove(&window_id);
        // A re-created window id re-classifies at its next routing —
        // subtree state must never outlive the window that earned it.
        self.routed.remove(&window_id);
        self.popped_out.remove(&window_id);
    }

    pub fn unregister(&mut self, window_id: WindowId) -> Option<i32> {
        let pid = *self.window_pids.get(&window_id)?;
        self.forget_window_state(window_id);
        if let Some(v) = self.pid_to_windows.get_mut(&pid) {
            v.retain(|&w| w != window_id);
            if v.is_empty() {
                self.pid_to_windows.remove(&pid);
            }
        }
        Some(pid)
    }

    pub fn remove_pid(&mut self, pid: i32) -> Vec<WindowId> {
        let windows = self.pid_to_windows.remove(&pid).unwrap_or_default();
        for &wid in &windows {
            self.forget_window_state(wid);
        }
        windows
    }

    fn forget_window_state(&mut self, window_id: WindowId) {
        self.window_pids.remove(&window_id);
        self.parked.remove(&window_id);
        self.routed.remove(&window_id);
        self.popped_out.remove(&window_id);
        self.orders.remove(&window_id);
        self.identities.remove(&window_id);
    }

    pub fn note_identity(
        &mut self,
        id: WindowId,
        identity: Option<crate::adapter::LiveWindowIdentity>,
    ) {
        if let Some(identity) = identity {
            self.identities.insert(id, identity);
        }
    }

    pub fn identity(&self, id: WindowId) -> Option<&crate::adapter::LiveWindowIdentity> {
        self.identities.get(&id)
    }

    pub fn opening_order(&self, id: WindowId) -> Option<u64> {
        self.orders.get(&id).copied()
    }

    pub fn restore_park(&mut self, id: WindowId, entry: ParkedEntry) {
        self.parked.insert(id, entry);
    }

    pub fn order(&mut self, id: WindowId) -> u64 {
        if let Some(order) = self.orders.get(&id) {
            return *order;
        }
        let order = self.next_order;
        self.next_order = self.next_order.saturating_add(1);
        self.orders.insert(id, order);
        order
    }

    pub fn restore_order(&mut self, id: WindowId, order: u64) {
        self.orders.insert(id, order);
        self.next_order = self.next_order.max(order.saturating_add(1));
    }

    pub fn relocate_parked_overflow(&mut self, from: usize, to: usize) -> bool {
        let mut moved = false;
        for entry in self.parked.values_mut() {
            if entry.idx == from
                && entry
                    .pending
                    .is_some_and(|p| p.kind == pengwm_core::workspace::PendingKind::Traveling)
            {
                entry.idx = to;
                moved = true;
            }
        }
        moved
    }

    pub fn parked_entry(&self, id: WindowId) -> Option<ParkedEntry> {
        self.parked.get(&id).copied()
    }

    pub fn contains(&self, window_id: WindowId) -> bool {
        self.window_pids.contains_key(&window_id)
    }

    pub fn pid_for(&self, window_id: WindowId) -> Option<i32> {
        self.window_pids.get(&window_id).copied()
    }

    pub fn windows_for(&self, pid: i32) -> Option<&[WindowId]> {
        self.pid_to_windows.get(&pid).map(|v| v.as_slice())
    }

    pub fn all_pids(&self) -> &HashMap<i32, Vec<WindowId>> {
        &self.pid_to_windows
    }

    pub fn all_window_pids(&self) -> &HashMap<WindowId, i32> {
        &self.window_pids
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.window_pids.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.window_pids.is_empty()
    }

    // -- routing verdict ------------------------------------------------------

    /// Record the routing verdict for a tracked window (first call wins).
    pub fn note_routed(&mut self, window_id: WindowId, verdict: RoutingVerdict) {
        self.routed.entry(window_id).or_insert(verdict);
    }

    pub fn routing_verdict(&self, window_id: WindowId) -> Option<RoutingVerdict> {
        self.routed.get(&window_id).copied()
    }

    pub fn is_untracked(&self, window_id: WindowId) -> bool {
        self.routing_verdict(window_id) == Some(RoutingVerdict::Untracked)
    }

    pub(super) fn is_popped_out(&self, id: WindowId) -> bool {
        self.popped_out.contains(&id)
    }

    pub(super) fn set_popped_out(&mut self, id: WindowId, popped_out: bool) {
        if popped_out {
            debug_assert_eq!(self.routing_verdict(id), Some(RoutingVerdict::Tiled));
            self.popped_out.insert(id);
        } else {
            self.popped_out.remove(&id);
        }
    }

    pub(super) fn is_cross_workspace_overlay(&self, id: WindowId) -> bool {
        self.is_popped_out(id) || self.is_untracked(id)
    }

    pub(super) fn has_cross_workspace_overlays(&self) -> bool {
        !self.popped_out.is_empty()
            || self
                .routed
                .values()
                .any(|v| *v == RoutingVerdict::Untracked)
    }

    // -- parked state ----------------------------------------------------------

    pub fn is_hidden(&self, window_id: WindowId) -> bool {
        self.parked_reason(window_id) == Some(ParkReason::Hide)
    }

    pub fn is_fullscreen_parked(&self, window_id: WindowId) -> bool {
        self.parked_reason(window_id) == Some(ParkReason::Fullscreen)
    }

    pub fn is_parked(&self, window_id: WindowId) -> bool {
        self.parked.contains_key(&window_id)
    }

    fn parked_reason(&self, window_id: WindowId) -> Option<ParkReason> {
        self.parked.get(&window_id).map(|e| e.reason)
    }

    pub fn park_at(
        &mut self,
        window_id: WindowId,
        idx: usize,
        pending: Option<PendingWindow>,
        reason: ParkReason,
    ) {
        self.parked.insert(
            window_id,
            ParkedEntry {
                idx,
                popup: false,
                pending,
                reason,
            },
        );
    }

    #[cfg(test)]
    pub fn park(
        &mut self,
        window_id: WindowId,
        workspaces: &[Workspace],
        reason: ParkReason,
    ) -> Option<usize> {
        let idx = position_of_member(workspaces, window_id)?;
        self.park_at(
            window_id,
            idx,
            workspaces[idx].pending_window(window_id),
            reason,
        );
        Some(idx)
    }

    pub fn park_popup(&mut self, window_id: WindowId, idx: usize) {
        self.parked.insert(
            window_id,
            ParkedEntry {
                idx,
                popup: true,
                pending: None,
                reason: ParkReason::Hide,
            },
        );
    }

    /// Upgrade a fullscreen park to a hidden park when the window is minimized/hidden.
    pub fn upgrade_park_to_hide(&mut self, window_id: WindowId) {
        if let Some(entry) = self.parked.get_mut(&window_id) {
            if entry.reason == ParkReason::Fullscreen {
                entry.reason = ParkReason::Hide;
            }
        }
    }

    pub fn reveal(&mut self, window_id: WindowId) -> Option<ParkedEntry> {
        self.parked.remove(&window_id)
    }

    pub fn parked_idx(&self, window_id: WindowId) -> Option<usize> {
        self.parked.get(&window_id).map(|entry| entry.idx)
    }

    #[cfg(test)]
    pub fn park_insert(&mut self, window_id: WindowId, idx: usize) {
        self.parked.insert(
            window_id,
            ParkedEntry {
                idx,
                popup: false,
                pending: None,
                reason: ParkReason::Hide,
            },
        );
    }

    /// Test helper: reset the reconcile debounce so the next tick runs the
    /// hidden-state reconcile immediately.
    #[cfg(test)]
    pub fn force_reconcile_for_test(&mut self) {
        self.last_reconcile = Instant::now() - RECONCILE_INTERVAL;
    }

    /// Test helper: seed a parked popup entry.
    #[cfg(test)]
    pub fn park_insert_popup(&mut self, window_id: WindowId, idx: usize) {
        self.parked.insert(
            window_id,
            ParkedEntry {
                idx,
                popup: true,
                pending: None,
                reason: ParkReason::Hide,
            },
        );
    }

    #[cfg(test)]
    pub fn fullscreen_park_insert(&mut self, window_id: WindowId, idx: usize) {
        self.parked.insert(
            window_id,
            ParkedEntry {
                idx,
                popup: false,
                pending: None,
                reason: ParkReason::Fullscreen,
            },
        );
    }

    pub fn reveal_all(&mut self) -> Vec<(WindowId, ParkedEntry)> {
        self.parked.drain().collect()
    }

    pub fn fullscreen_parked(&self) -> Vec<WindowId> {
        self.parked
            .iter()
            .filter(|(_, e)| e.reason == ParkReason::Fullscreen)
            .map(|(&wid, _)| wid)
            .collect()
    }

    pub fn hide_parked(&self) -> Vec<WindowId> {
        self.parked
            .iter()
            .filter(|(_, e)| e.reason == ParkReason::Hide)
            .map(|(&wid, _)| wid)
            .collect()
    }

    pub fn should_reconcile(&mut self, now: Instant) -> bool {
        if now.saturating_duration_since(self.last_reconcile) >= RECONCILE_INTERVAL {
            self.last_reconcile = now;
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    pub fn pending_for_reconcile(
        &self,
        workspaces: &[Workspace],
        hidden: &HashMap<WindowId, bool>,
    ) -> (Vec<WindowId>, Vec<WindowId>) {
        let members: HashSet<WindowId> = workspaces.iter().flat_map(|ws| ws.owned_iter()).collect();
        self.pending_for_reconcile_with_members(&members, hidden)
    }

    /// Compute `(to_hide, to_show)` against a pre-collected membership set and
    /// batched OS hidden verdicts (fullscreen-parked windows are excluded).
    pub fn pending_for_reconcile_with_members(
        &self,
        members: &HashSet<WindowId>,
        hidden: &HashMap<WindowId, bool>,
    ) -> (Vec<WindowId>, Vec<WindowId>) {
        let mut to_hide = Vec::new();
        let mut to_show = Vec::new();
        for &wid in self.window_pids.keys() {
            let hidden_now = hidden.get(&wid).copied().unwrap_or(false);
            let member = members.contains(&wid);
            if hidden_now && member {
                to_hide.push(wid);
            } else if !hidden_now && self.is_hidden(wid) {
                // Hide-parked only: fullscreen-parked windows leave this
                // reconcile — their reveal is owned by the fullscreen exit
                // probe (`reconcile_fullscreen_windows`), which must not be
                // shortcut by the hidden-verdict map saying "not hidden".
                to_show.push(wid);
            }
        }
        (to_hide, to_show)
    }

    #[cfg(test)]
    pub fn inject(&mut self, window_id: WindowId, pid: i32) {
        self.window_pids.insert(window_id, pid);
        self.pid_to_windows.entry(pid).or_default().push(window_id);
    }

    /// Test helper: replace the entire window list for `pid` (used to fake
    /// `active_workspace_idx` routing in overflow tests).
    #[cfg(test)]
    pub fn set_windows_for_pid(&mut self, pid: i32, windows: Vec<WindowId>) {
        // Remove old entries for this pid
        if let Some(old) = self.pid_to_windows.remove(&pid) {
            for wid in old {
                self.window_pids.remove(&wid);
            }
        }
        for &wid in &windows {
            self.window_pids.insert(wid, pid);
        }
        if !windows.is_empty() {
            self.pid_to_windows.insert(pid, windows);
        }
    }
}

impl Default for WindowStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "tests/unit/store.rs"]
mod tests;

use std::collections::BTreeMap;

use crate::config::WorkspaceEntry;
use pengwm_core::tree::{Direction, WindowId};
use pengwm_core::workspace::Workspace;

use crate::adapter::DisplayInfo;

/// Owns the display ↔ workspace registry: `active_workspaces` (which flat
/// workspace index is visible per monitor) and the `workspace_entries` that
/// define the named workspace set cloned per display. `Vec<Workspace>` itself
/// stays on `StateManager` and is borrowed per call — so `WindowStore`,
/// `DragState` doesn't need to reach through a registry.
/// `active` is a `BTreeMap` so iteration order is deterministic (no HashMap
/// random fallback in `active_workspace_idx`). Also owns the routing policy
/// (`max_tiles` + per-monitor overflow/routing) so callers have one interface
/// for "workspaces on monitor X" (Q1 deepening).
pub struct DisplaySet {
    active: BTreeMap<u32, usize>,
    entries: Vec<WorkspaceEntry>,
    max_tiles: usize,
    focused_output: Option<u32>,
}

impl DisplaySet {
    #[cfg(test)]
    pub fn new(entries: Vec<WorkspaceEntry>) -> Self {
        Self {
            active: BTreeMap::new(),
            entries,
            max_tiles: 4,
            focused_output: None,
        }
    }

    pub fn with_max_tiles(entries: Vec<WorkspaceEntry>, max_tiles: usize) -> Self {
        Self {
            active: BTreeMap::new(),
            entries,
            max_tiles: max_tiles.max(1),
            focused_output: None,
        }
    }

    pub fn focused_output(&self) -> Option<u32> {
        self.focused_output
    }

    pub fn set_focused_output(&mut self, monitor: u32) {
        self.focused_output = Some(monitor);
    }

    pub fn active(&self) -> &BTreeMap<u32, usize> {
        &self.active
    }

    pub fn active_mut(&mut self) -> &mut BTreeMap<u32, usize> {
        &mut self.active
    }

    pub fn set_entries(&mut self, entries: Vec<WorkspaceEntry>) {
        self.entries = entries;
    }

    pub fn max_tiles(&self) -> usize {
        self.max_tiles
    }

    pub fn set_max_tiles(&mut self, n: usize) {
        self.max_tiles = n.max(1);
    }

    // -- global pool helpers (one tree per name; `monitor_id` is assignment) --

    /// Flat index of the visible workspace on `monitor`, if any.
    pub fn visible_on(&self, monitor: u32) -> Option<usize> {
        self.active.get(&monitor).copied()
    }

    /// Whether flat workspace `idx` is the visible one on its monitor.
    /// Moved up from `StateManager::is_workspace_visible` so visibility
    /// reads sit with the `active` map they query (locality).
    pub fn is_visible(&self, idx: usize, workspaces: &[Workspace]) -> bool {
        if idx >= workspaces.len() {
            return false;
        }
        let mon = workspaces[idx].monitor_id;
        self.active.get(&mon).copied() == Some(idx)
    }

    /// Visible workspace on `monitor`, falling back to the first workspace
    /// owned by that monitor. Unifies the active-or-first fallback
    /// duplicated in focus/move-to-display (locality).
    pub fn visible_or_first(&self, monitor: u32, workspaces: &[Workspace]) -> Option<usize> {
        match self.active.get(&monitor).copied() {
            Some(idx) if idx < workspaces.len() => Some(idx),
            _ => workspaces.iter().position(|ws| ws.monitor_id == monitor),
        }
    }

    /// Resolve a 1-based global workspace id `n` (from `Command::Workspace`)
    /// into a flat workspace index. Global config order, any output (#1/Q4).
    pub fn resolve_workspace(&self, n: usize, workspaces: &[Workspace]) -> Option<usize> {
        if n == 0 || n > workspaces.len() {
            return None;
        }
        Some(n - 1)
    }

    /// Decide a switch to global workspace `target` from the focused output
    /// (#1/Q2): no-op when already shown here; swap assignment when visible
    /// on another output (the other output falls back to the workspace just
    /// left); plain pull when hidden. Mutates `active` + seats (via
    /// `reseat`, id + geometry in one call, from the `displays` snapshot)
    /// and answers what the caller must hide, re-layout and focus —
    /// DisplaySet answers, commands execute. `focus_first` selects
    /// spatial-first over MRU; empty destinations answer `focus: None`. The
    /// answer never mutates `focused_node`. Pure over the snapshot: no
    /// `OsAdapter` in the planner, so tests drive display vectors.
    pub fn plan_switch(
        &mut self,
        target: usize,
        workspaces: &mut [Workspace],
        displays: &[DisplayInfo],
        focus_first: bool,
    ) -> Option<SwitchDecision> {
        if target >= workspaces.len() {
            return None;
        }
        let here = self.focused_output?;
        let current = self.active.get(&here).copied()?;
        if target == current || current >= workspaces.len() {
            return None;
        }
        let other_output = self
            .active
            .iter()
            .find(|(_, &idx)| idx == target)
            .map(|(&mon, _)| mon);
        match other_output {
            Some(other) if other != here => {
                // i3 rule: a workspace stays attached to the output it is
                // visible on; switching to it moves *focus* to that output —
                // never the workspace. The old behavior (reseat both trees,
                // rewrite every window's rect cross-display) requires
                // per-window cross-display AX writes that WindowServer can
                // silently drop (err=0 with an unchanged readback — observed
                // with AirPlay Sidecar displays), stranding one workspace
                // stacked exactly over another. A workspace only moves
                // between outputs by an explicit command now.
                self.set_focused_output(other);
                let focus = Self::switch_focus(&workspaces[target], focus_first);
                Some(SwitchDecision {
                    show: target,
                    hide: None,
                    relayout: None,
                    focus,
                    focus_only: true,
                })
            }
            _ => {
                // Pull a hidden workspace onto the focused output.
                if let Some(info) = displays.iter().find(|d| d.id == here) {
                    workspaces[target].reseat(info.id, info.origin, info.size);
                }
                self.active.insert(here, target);
                let focus = Self::switch_focus(&workspaces[target], focus_first);
                Some(SwitchDecision {
                    show: target,
                    hide: Some(current),
                    relayout: Some(target),
                    focus,
                    focus_only: false,
                })
            }
        }
    }

    /// Answer a switch's focus target without mutating `focused_node`:
    /// spatial-first when `focus_first` is set, else the workspace's MRU
    /// with a spatial-first fallback for a stale focused node. `None` when
    /// the destination holds no windows, so the caller issues no AX call.
    fn switch_focus(ws: &Workspace, focus_first: bool) -> Option<WindowId> {
        if ws.window_count() == 0 {
            return ws.focused_window_id().or_else(|| ws.overlay_iter().last());
        }
        if focus_first {
            ws.first_window_id()
        } else {
            ws.focused_window_id().or_else(|| ws.first_window_id())
        }
    }

    /// Visible-or-first workspace on the display in `direction` from
    /// `current`'s monitor. `None` when there is no display that way, or it
    /// owns no workspace. Answers the first half of both cross-display
    /// commands so neither re-branches on direction + fallback. Pure over
    /// the display snapshot the caller already fetched.
    pub fn direction_target(
        &self,
        workspaces: &[Workspace],
        current: usize,
        direction: Direction,
        displays: &[DisplayInfo],
    ) -> Option<usize> {
        if current >= workspaces.len() {
            return None;
        }
        let current_mon = workspaces[current].monitor_id;
        let target_mon = Self::display_in_direction(displays, current_mon, direction)?;
        self.visible_or_first(target_mon, workspaces)
    }

    /// Active workspace for commands: the visible workspace on `focused_output`,
    /// falling back to the first active seat in deterministic `BTreeMap` order.
    pub fn active_workspace_idx(&self, workspaces: &[Workspace]) -> usize {
        if let Some(mon) = self.focused_output {
            if let Some(&idx) = self.active.get(&mon) {
                if idx < workspaces.len() {
                    return idx;
                }
            }
        }
        self.active.values().next().copied().unwrap_or(0)
    }

    /// Name of the configured workspace an app is assigned to, matched
    /// case-insensitively against bundle id first, then app display name.
    /// Identity arrives as already-fetched options — the planner stays
    /// FFI-free.
    pub fn configured_workspace_name(
        &self,
        bundle: Option<&str>,
        app_name: Option<&str>,
    ) -> Option<&str> {
        if self.entries.is_empty() {
            return None;
        }
        self.entries
            .iter()
            .find(|entry| {
                entry.apps.iter().any(|app| {
                    bundle.is_some_and(|b| b.eq_ignore_ascii_case(app))
                        || app_name.is_some_and(|n| n.eq_ignore_ascii_case(app))
                })
            })
            .map(|e| e.name.as_str())
    }

    /// Flat workspace index by **name** — the one name→index conversion.
    /// First match wins: duplicate names are a config mistake this
    /// resolves deterministically (and the placement ask and config
    /// routing both resolve through here, so a rename orphaning a saved
    /// record fails in exactly one way).
    pub fn index_of_name(&self, workspaces: &[Workspace], name: &str) -> Option<usize> {
        workspaces.iter().position(|ws| ws.name == name)
    }

    /// Flat workspace index a new window should land in: the global
    /// workspace matching the app's configured name (#1/Q5), wherever it
    /// currently lives. No auto-pull: the window lands there even when it
    /// is hidden on another output. `None` when the app isn't assigned.
    /// Identity arrives as already-fetched options (see
    /// `configured_workspace_name`).
    pub fn routed_workspace_idx(
        &self,
        workspaces: &[Workspace],
        bundle: Option<&str>,
        app_name: Option<&str>,
    ) -> Option<usize> {
        let name = self.configured_workspace_name(bundle, app_name)?;
        self.index_of_name(workspaces, name)
    }

    /// Closest display in `direction` from `from`, by center-to-center vector,
    /// over an already-fetched display list. Pure math — the FFI-free seam
    /// `sync_with` proved for sync applies to direction too.
    fn display_in_direction(
        displays: &[DisplayInfo],
        from: u32,
        direction: Direction,
    ) -> Option<u32> {
        let from_disp = displays.iter().find(|d| d.id == from)?;
        let from_cx = from_disp.origin.0 as f64 + from_disp.size.0 as f64 / 2.0;
        let from_cy = from_disp.origin.1 as f64 + from_disp.size.1 as f64 / 2.0;
        let mut best: Option<(u32, f64)> = None;
        for d in displays {
            if d.id == from {
                continue;
            }
            let cx = d.origin.0 as f64 + d.size.0 as f64 / 2.0;
            let cy = d.origin.1 as f64 + d.size.1 as f64 / 2.0;
            let dx = cx - from_cx;
            let dy = cy - from_cy;
            let is_match = match direction {
                Direction::Left => dx < 0.0 && dx.abs() >= dy.abs(),
                Direction::Right => dx > 0.0 && dx.abs() >= dy.abs(),
                Direction::Up => dy < 0.0 && dy.abs() > dx.abs(),
                Direction::Down => dy > 0.0 && dy.abs() > dx.abs(),
            };
            if !is_match {
                continue;
            }
            let dist = dx * dx + dy * dy;
            if best.map(|(_, bd)| dist < bd).unwrap_or(true) {
                best = Some((d.id, dist));
            }
        }
        best.map(|(id, _)| id)
    }

    /// Initialize the global pool: one `Workspace` per config entry, each
    /// output showing exactly one workspace. `monitor` affinity is an
    /// initial-output hint (#1/Q3); output `i` initially shows entry `i`
    /// (wrapping), the rest are hidden. Sets `focused_output` to `primary_id`.
    /// Returns the number of workspaces created (for tests).
    pub fn init_workspaces(
        &mut self,
        workspaces: &mut Vec<Workspace>,
        displays: &[DisplayInfo],
        primary_id: u32,
    ) -> usize {
        workspaces.clear();
        self.active.clear();
        if displays.is_empty() {
            return 0;
        }
        let primary = displays
            .iter()
            .find(|d| d.id == primary_id)
            .or_else(|| displays.first())
            .unwrap();
        // One tree per entry; home output = hint match else primary.
        for entry in &self.entries {
            let home = displays
                .iter()
                .find(|d| Self::entry_applies_to_display(entry, d))
                .map(|d| d.id);
            // `entry_applies_to_display` returns true for hint-less entries on
            // every display, so `find` yields the first display — re-point
            // hint-less entries at primary for a stable home.
            let home_id = match &entry.monitor {
                None => primary.id,
                Some(_) => home.unwrap_or(primary.id),
            };
            let info = displays.iter().find(|d| d.id == home_id).unwrap_or(primary);
            workspaces.push(Workspace::new(
                entry.name.clone(),
                home_id,
                info.origin,
                info.size,
            ));
        }
        // Output i shows entry i (wrapping); reseat onto the output.
        for (i, display) in displays.iter().enumerate() {
            if workspaces.is_empty() {
                break;
            }
            let idx = i % workspaces.len();
            workspaces[idx].reseat(display.id, display.origin, display.size);
            self.active.insert(display.id, idx);
        }
        self.focused_output = Some(primary.id);
        workspaces.len()
    }

    pub fn entry_applies_to_display(entry: &WorkspaceEntry, display: &DisplayInfo) -> bool {
        match &entry.monitor {
            None => true,
            Some(crate::config::MonitorRef::Index(id)) => *id == display.id,
            Some(crate::config::MonitorRef::Name(name)) => {
                // DisplayInfo has no name yet; allow numeric string match for
                // back-compat. A real display-name resolver can be added once
                // OsAdapter exposes display names.
                name == &display.id.to_string()
            }
        }
    }

    /// One healing pass over the whole topology — the single owner of seat
    /// assignment (`Workspace.monitor_id` + display geometry). Polls the
    /// adapter's *live* display list and makes the pool match it: dead seats
    /// leave `active`, orphaned workspaces are remapped to primary, a newly
    /// live output is seated with the first hidden workspace, and every
    /// workspace on a live output reads that output's current geometry.
    /// Replacing `on_added`/`on_removed`/`on_resized` (which trusted one
    /// CG event each): a missed, dropped, or out-of-order event costs one
    /// call of this — a hotplug hint, the tick, or a wake resync — and the
    /// topology is healed. Answers a `TopologySync`; the caller executes.
    pub fn sync(
        &mut self,
        workspaces: &mut [Workspace],
        infos: &[DisplayInfo],
        mut primary: u32,
    ) -> TopologySync {
        if !infos.iter().any(|d| d.id == primary) {
            primary = infos.first().map(|d| d.id).unwrap_or(primary);
        }
        self.sync_with(workspaces, infos, primary)
    }

    /// True when `self.active` and `workspaces` already match `infos` in both
    /// display IDs and monitor geometries, so `sync_with` would be a no-op.
    /// Zero heap allocations.
    pub fn is_in_sync(&self, workspaces: &[Workspace], infos: &[DisplayInfo]) -> bool {
        if workspaces.is_empty() || infos.is_empty() {
            return true;
        }
        if self
            .active
            .keys()
            .any(|id| !infos.iter().any(|d| d.id == *id))
        {
            return false;
        }
        if workspaces
            .iter()
            .any(|ws| !infos.iter().any(|d| d.id == ws.monitor_id))
        {
            return false;
        }
        let has_unseated_live = infos.iter().any(|info| !self.active.contains_key(&info.id));
        if has_unseated_live {
            let has_owned_unseated = infos.iter().any(|info| {
                !self.active.contains_key(&info.id)
                    && workspaces.iter().any(|ws| ws.monitor_id == info.id)
            });
            let has_hidden_ws =
                (0..workspaces.len()).any(|i| !self.active.values().any(|&v| v == i));
            if has_owned_unseated || has_hidden_ws {
                return false;
            }
        }
        for info in infos {
            for ws in workspaces {
                if ws.monitor_id == info.id
                    && (ws.monitor_origin() != info.origin || ws.monitor_size() != info.size)
                {
                    return false;
                }
            }
        }
        true
    }

    /// The pure planner behind `sync`, driven by an already-retrieved display
    /// snapshot. `bootstrap::assemble` (no `OsAdapter` in scope) feeds this
    /// its query result; tests drive the same math with mock values.
    pub fn sync_with(
        &mut self,
        workspaces: &mut [Workspace],
        infos: &[DisplayInfo],
        primary_id: u32,
    ) -> TopologySync {
        if self.is_in_sync(workspaces, infos) {
            return TopologySync::empty();
        }

        let mut was_inline = [0usize; 16];
        let mut was_len = 0usize;
        let mut was_overflow: Vec<usize> = Vec::new();
        for &idx in self.active.values() {
            if was_inline[..was_len].contains(&idx) || was_overflow.contains(&idx) {
                continue;
            }
            if was_len < was_inline.len() {
                was_inline[was_len] = idx;
                was_len += 1;
            } else {
                was_overflow.push(idx);
            }
        }

        let mut changed = false;
        let mut shown: Vec<usize> = Vec::new();
        let mut geometry_changed: Vec<usize> = Vec::new();

        // 1. Purge dead seats: a display that vanished in reality cannot keep
        //    a visible-workspace claim.
        let mut dead_focused = false;
        self.active.retain(|id, _| {
            let keep = infos.iter().any(|d| d.id == *id);
            if !keep {
                changed = true;
                // Focus follows a seat that died: answer switches ("here") on a
                // surviving output instead of an id the adapter can never return.
                if self.focused_output == Some(*id) {
                    dead_focused = true;
                }
            }
            keep
        });
        if dead_focused {
            self.focused_output = Some(primary_id);
        }

        // 2. Orphans → primary. A workspace whose display is gone must not
        //    keep retrying writes into no-man's land; its seat is merely
        //    hidden on primary (never pulled onto a busy output). The bare
        //    id write is deliberate: primary's current geometry is unknown
        //    here, and the geometry-heal pass that follows reads it.
        for ws in workspaces.iter_mut() {
            if !infos.iter().any(|d| d.id == ws.monitor_id) {
                ws.monitor_id = primary_id;
                changed = true;
            }
        }

        // 3. Every live output owns exactly one workspace: by existing
        //    assignment first, then the first hidden workspace re-pointed at
        //    real geometry (what `plan_switch` does on a pull). An output the
        //    pool cannot serve stays unmanaged rather than claiming a
        //    workspace whose geometry belongs to another display.
        for info in infos {
            if self.active.contains_key(&info.id) {
                continue;
            }
            if let Some(idx) = workspaces.iter().position(|ws| ws.monitor_id == info.id) {
                self.active.insert(info.id, idx);
                shown.push(idx);
                changed = true;
            } else if let Some(idx) =
                (0..workspaces.len()).find(|i| !self.active.values().any(|v| v == i))
            {
                workspaces[idx].reseat(info.id, info.origin, info.size);
                self.active.insert(info.id, idx);
                shown.push(idx);
                changed = true;
            }
        }

        // 4. Geometry self-heals: every workspace on a live output reads that
        //    output's current geometry (resizes, insets, AirPlay resolution
        //    drift) — visible ones get re-laid out, hidden ones get re-parked.
        for info in infos {
            for (i, ws) in workspaces.iter_mut().enumerate() {
                if ws.monitor_id == info.id
                    && (ws.monitor_origin() != info.origin || ws.monitor_size() != info.size)
                {
                    ws.update_monitor_geometry(info.origin, info.size);
                    if !geometry_changed.contains(&i) {
                        geometry_changed.push(i);
                    }
                    changed = true;
                }
            }
        }

        if !changed {
            return TopologySync::empty();
        }

        // 5. Broadcast the membership changes the pass made.
        let is_now_visible = |idx: usize| self.active.values().any(|&v| v == idx);
        let hidden = was_inline[..was_len]
            .iter()
            .chain(was_overflow.iter())
            .copied()
            .filter(|&idx| !is_now_visible(idx))
            .collect();
        let repark = geometry_changed
            .into_iter()
            .filter(|&idx| !is_now_visible(idx))
            .collect();
        let mut relayout = Vec::new();
        for &idx in self.active.values() {
            if !relayout.contains(&idx) {
                relayout.push(idx);
            }
        }
        TopologySync {
            shown,
            hidden,
            repark,
            relayout,
        }
    }
}

/// A decided workspace switch: `show` becomes visible on the focused output,
/// `hide` is the now-hidden sibling to park offscreen, `relayout` the
/// workspace needing `apply_layout`, `focus` the window the caller must
/// raise via the `OsAdapter` seam (`None` when the destination is empty).
/// `focus_only` marks the i3 cross-output case: the workspace is visible on
/// another output, so focus moves there and nothing is hidden, re-seated or
/// re-laid-out. Answered (plus assignment mutation) by `DisplaySet`,
/// executed by the caller.
#[derive(Debug)]
pub struct SwitchDecision {
    pub show: usize,
    pub hide: Option<usize>,
    pub relayout: Option<usize>,
    pub focus: Option<WindowId>,
    pub focus_only: bool,
}

/// A decided topology sync: `shown` are workspaces newly seated on a live
/// output, `hidden` are the ones that just lost their seat (park offscreen),
/// `repark` are already-hidden workspaces whose geometry healed (their parked
/// windows sit at dead coordinates — re-park them at the fresh geometry),
/// `relayout` the visible set needing `apply_layout`. Answered by
/// `DisplaySet` (one `sync` pass), executed by the caller: hide + re-park +
/// layout + bar stay with `StateManager`.
#[derive(Debug)]
pub struct TopologySync {
    pub shown: Vec<usize>,
    pub hidden: Vec<usize>,
    pub repark: Vec<usize>,
    pub relayout: Vec<usize>,
}

impl TopologySync {
    pub fn empty() -> Self {
        Self {
            shown: Vec::new(),
            hidden: Vec::new(),
            repark: Vec::new(),
            relayout: Vec::new(),
        }
    }

    /// True when the pass changed nothing: callers skip the whole
    /// hide/repark/layout/publish machinery. A topology poll that saw the
    /// same topology as before answers `empty` — that is what makes the
    /// tick's repeated sync cheap.
    pub fn is_noop(&self) -> bool {
        self.shown.is_empty()
            && self.hidden.is_empty()
            && self.repark.is_empty()
            && self.relayout.is_empty()
    }
}

#[cfg(test)]
#[path = "tests/unit/display.rs"]
mod tests;

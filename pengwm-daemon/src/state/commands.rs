use std::sync::mpsc;
use std::time::{Duration, Instant};

use pengwm_core::command::{Command, DaemonResponse};
use pengwm_core::tree::{Direction, WindowId};

use super::StateManager;

/// `Command` dispatch for IPC, keybinds, and config-watcher events.
impl StateManager {
    /// Handle one `Command` from any surface (IPC, keybind, config watcher).
    /// `tx` is `None` for fire-and-forget sources; the reply is only sent when
    /// a caller is waiting on it.
    pub fn on_command(&mut self, cmd: Command, tx: Option<mpsc::SyncSender<DaemonResponse>>) {
        self.on_command_at(cmd, tx, Instant::now());
    }

    pub(super) fn on_command_at(
        &mut self,
        cmd: Command,
        tx: Option<mpsc::SyncSender<DaemonResponse>>,
        now: Instant,
    ) {
        // Commands cannot afford the tick throttle: a swipe that just
        // landed on Desktop 2 must refuse the next keybind immediately.
        self.refresh_space_gate(now, true);
        if Self::command_reconciles_focus(&cmd) {
            self.reconcile_os_focus_for_command(now);
        }
        if self.command_refused_by_space_gate(&cmd) {
            log::info!(
                "command {:?} refused — the acting display is in Space limbo",
                cmd
            );
            if let Some(tx) = tx {
                let _ = tx.try_send(DaemonResponse::Ack);
            }
            return;
        }
        match cmd {
            Command::Focus { direction } => self.focus_command_at(direction, now),
            Command::CycleWindow { backward } => {
                let idx = self.active_workspace_idx();
                if let Some(id) = self.workspaces[idx].cycle_window(backward) {
                    self.os.focus_window(id);
                    self.note_wm_focused_window(id, now);
                }
            }
            Command::MoveWindow { direction } => self.swap_command(direction),
            Command::Split { direction } => {
                let idx = self.active_workspace_idx();
                self.cancel_drag_for_workspace(idx);
                let ws = &mut self.workspaces[idx];
                ws.apply_split_direction(direction);
                self.apply_layout(idx);
            }
            Command::Workspace { id } => self.switch_workspace_at(id, now),
            Command::MoveWindowToWorkspace { id } => {
                let n = id as usize;
                if n != 0 {
                    if let Some(target) = self.displays.resolve_workspace(n, &self.workspaces) {
                        self.move_focused_to_workspace(target);
                    }
                }
            }
            Command::FocusDisplay { direction } => {
                self.focus_display(direction, now);
            }
            Command::MoveWindowToDisplay { direction } => {
                self.move_window_to_display(direction);
            }
            Command::Close => {
                let idx = self.active_workspace_idx();
                if let Some(wid) = self.workspaces[idx].focused_window_id() {
                    self.os.close_window(wid);
                }
            }
            Command::CycleLayout => {
                let idx = self.active_workspace_idx();
                self.cancel_drag_for_workspace(idx);
                let ratio = self.main_ratio;
                self.workspaces[idx].cycle_preset(ratio);
                self.apply_layout(idx);
            }
            Command::TogglePopout => self.toggle_popout(),
            Command::ToggleMagnify => {
                let idx = self.active_workspace_idx();
                self.cancel_drag_for_workspace(idx);
                let ws = &mut self.workspaces[idx];
                ws.toggle_magnify();
                self.apply_layout(idx);
            }
            Command::SelectLayout { preset } => {
                let idx = self.active_workspace_idx();
                self.cancel_drag_for_workspace(idx);
                let ratio = self.main_ratio;
                self.workspaces[idx].apply_preset(preset, ratio);
                self.apply_layout(idx);
            }
            Command::ResizePane { direction } => {
                let idx = self.active_workspace_idx();
                self.cancel_drag_for_workspace(idx);
                self.workspaces[idx].resize_focused(direction);
                self.apply_layout(idx);
            }
            Command::SetGapOuter { pixels } => {
                self.cancel_drag();
                self.gap_outer = pixels.max(0) as f64;
                self.apply_layout(self.active_workspace_idx());
            }
            Command::SetGapInner { pixels } => {
                self.cancel_drag();
                self.gap_inner = pixels.max(0) as f64;
                self.apply_layout(self.active_workspace_idx());
            }
            Command::ReloadConfig => {
                self.cancel_drag();
                self.reload_config();
            }
            Command::QueryState => {
                let info = self
                    .workspaces
                    .iter()
                    .map(|ws| pengwm_core::command::WorkspaceInfo {
                        name: ws.name.clone(),
                        monitor_id: ws.monitor_id,
                        window_count: ws.owned_count(),
                        focused_window: ws.focused_window_id(),
                    })
                    .collect();
                if let Some(tx) = tx {
                    let _ = tx.try_send(DaemonResponse::State { workspaces: info });
                }
                return;
            }
            Command::Quit => {
                // Ack the caller (`pengwm quit`), then flush the IPC response
                // before the main loop shuts down and exits.
                if let Some(tx) = tx {
                    let _ = tx.try_send(DaemonResponse::Ack);
                }
                log::info!("Quit requested — shutting down daemon");
                if let Err(e) = self.save_default_session() {
                    log::warn!("Failed to save session on quit: {}", e);
                }
                std::thread::sleep(Duration::from_millis(150));
                self.shutdown_requested = true;
                return;
            }
            Command::RevealAll => {
                log::info!("RevealAll requested — retiling hidden windows");
                self.reveal_all();
            }
        }
        if let Some(tx) = tx {
            let _ = tx.try_send(DaemonResponse::Ack);
        }
        self.publish_bar_state();
    }

    fn switch_workspace_at(&mut self, id: u32, now: Instant) {
        let n = id as usize;
        if n == 0 {
            return;
        }
        let current_idx = self.active_workspace_idx();
        if current_idx >= self.workspaces.len() {
            return;
        }
        if self.displays.focused_output().is_none() {
            self.displays
                .set_focused_output(self.workspaces[current_idx].monitor_id);
        }
        let Some(target) = self.displays.resolve_workspace(n, &self.workspaces) else {
            log::debug!(
                "Workspace id {} out of range (has {} workspaces)",
                n,
                self.workspaces.len()
            );
            return;
        };
        let acting_mon = self
            .displays
            .visible_monitor_of(target)
            .unwrap_or(self.workspaces[current_idx].monitor_id);
        if !self.display_may_act(acting_mon) {
            log::info!(
                "Workspace switch to {} refused — display {} is in Space limbo",
                n,
                acting_mon
            );
            self.flash_locked_pill(acting_mon);
            return;
        }
        let display_snapshot = self.os.active_displays();
        let Some(dec) = self.displays.plan_switch(
            target,
            &mut self.workspaces,
            &display_snapshot,
            self.focus_first_on_switch,
        ) else {
            if target == current_idx {
                self.flash_workspace_pills();
            }
            return;
        };

        self.cancel_drag_for_workspace(current_idx);
        self.cancel_drag_for_workspace(dec.show);
        if let Some(idx) = dec.hide {
            self.cancel_drag_for_workspace(idx);
        }
        if let Some(idx) = dec.relayout {
            self.cancel_drag_for_workspace(idx);
        }

        let previous_window = if self.workspace_may_act(current_idx) {
            self.workspaces[current_idx]
                .focused_window_id()
                .or_else(|| self.observed_os_window())
        } else {
            self.observed_os_window()
                .or_else(|| self.workspaces[current_idx].focused_window_id())
        };
        let retained_overlay = (!dec.focus_only)
            .then(|| {
                self.focused_cross_workspace_overlay_on(
                    self.workspaces[dec.show].monitor_id,
                    &display_snapshot,
                )
            })
            .flatten();
        let carried_focus = self.workspaces[current_idx]
            .focused_window_id()
            .filter(|id| {
                self.workspaces[current_idx]
                    .pending_window(*id)
                    .is_some_and(|p| p.kind == pengwm_core::workspace::PendingKind::Traveling)
            });

        self.carry_overflow_at(current_idx, dec.show, now);
        // Only focus a carried traveling overlay if `carry_overflow_at`
        // actually moved it to `dec.show` (it skips Space-limbo / blackout ends).
        let carried_focus = carried_focus.filter(|id| {
            self.workspaces[dec.show].find_window(*id).is_some()
                || self.workspaces[dec.show].pending_window(*id).is_some()
        });
        let focus = carried_focus
            .or(dec.focus)
            .or_else(|| self.workspaces[dec.show].focused_window_id());
        if let Some(idx) = dec.hide {
            self.hide_workspace_at(idx, now);
        }
        if let Some(wid) = focus {
            self.workspaces[dec.show].focus_window(wid);
        }
        if let Some(idx) = dec.relayout {
            self.apply_layout_at(idx, now);
        }
        if dec.focus_only {
            self.apply_layout_at(dec.show, now);
            self.apply_layout_at(current_idx, now);
        }
        if let Some(wid) = focus.filter(|_| retained_overlay.is_none()) {
            self.os.focus_window(wid);
            self.note_wm_focused_window(wid, now);
        } else if focus.is_none() && retained_overlay.is_none() {
            self.note_empty_output_selected();
        }
        if !dec.focus_only {
            self.reveal_stack(Some(self.workspaces[dec.show].monitor_id));
        }
        if let Some(wid) = retained_overlay {
            // AXRaise restores stacking but doesn't guarantee keyboard focus,
            // especially when several overlays are present.
            self.os.focus_window(wid);
            self.note_wm_focused_window(wid, now);
        }
        self.protect_workspace_switch_from(now, previous_window);
        self.flash_workspace_pills();
    }

    #[cfg(test)]
    pub(super) fn focus_command(&mut self, direction: Direction) {
        self.focus_command_at(direction, Instant::now());
    }

    pub(super) fn focus_command_at(&mut self, direction: Direction, now: Instant) {
        if !self.active_display_may_act() {
            return;
        }
        let idx = self.active_workspace_idx();
        let ws = &mut self.workspaces[idx];
        ws.focus_neighbor(direction);
        if let Some(wid) = ws.focused_window_id() {
            self.os.focus_window(wid);
            self.note_wm_focused_window(wid, now);
        }
    }

    pub(super) fn swap_command(&mut self, direction: Direction) {
        let idx = self.active_workspace_idx();
        self.cancel_drag_for_workspace(idx);
        // A focused overlay is not a tree member — the tree swap has no
        // neighbor for it. The directional move carries it to the
        // neighboring workspace instead (spec 0003: every overlay is
        // usable through the move commands), never a silent no-op.
        if let Some(wid) = self.workspaces[idx].focused_window_id() {
            if self.workspaces[idx].pending_window(wid).is_some() {
                self.move_pending_overlay(idx, direction, wid, Instant::now());
                return;
            }
        }
        let ws = &mut self.workspaces[idx];
        ws.swap_window(direction);
        self.apply_layout(idx);
    }

    pub(super) fn move_focused_to_workspace(&mut self, target: usize) {
        let current = self.active_workspace_idx();
        if target == current || current >= self.workspaces.len() || target >= self.workspaces.len()
        {
            return;
        }
        if !self.workspace_may_act(current) {
            log::info!(
                "move to workspace {} refused — source display {} is in Space limbo",
                target,
                self.workspaces[current].monitor_id
            );
            return;
        }
        let target_visible_mon = self.displays.visible_monitor_of(target);
        if let Some(target_mon) = target_visible_mon {
            if !self.display_may_act(target_mon) {
                log::info!(
                    "move to workspace {} refused — target display {} is in Space limbo",
                    target,
                    target_mon
                );
                return;
            }
        }
        let Some(wid) = self.workspaces[current].focused_window_id() else {
            return;
        };
        if target_visible_mon.is_none() && !self.workspace_may_act(target) {
            let mon_id = self.workspaces[current].monitor_id;
            let origin = self.workspaces[current].monitor_origin();
            let size = self.workspaces[current].monitor_size();
            self.workspaces[target].reseat(mon_id, origin, size);
            self.drain_deferred_hides(Instant::now());
        }
        self.transfer_window(current, target, wid);
        self.workspaces[target].focus_window(wid);
    }

    fn managed_direction_target(&self, current_idx: usize, direction: Direction) -> Option<usize> {
        let displays = self.os.active_displays();
        self.displays
            .direction_target(&self.workspaces, current_idx, direction, &displays, |mon| {
                self.display_may_act(mon)
            })
    }

    /// Move a focused pending overlay to the display in `direction`.
    /// Destination selection and command-specific focus stay with the command.
    fn move_pending_overlay(
        &mut self,
        idx: usize,
        direction: Direction,
        id: WindowId,
        now: Instant,
    ) {
        let Some(target) = self.managed_direction_target(idx, direction) else {
            return;
        };
        if !self.transfer_pending_window(idx, target, id) {
            return;
        }
        self.workspaces[target].focus_window(id);
        if self.displays.is_visible(target, &self.workspaces) && self.workspace_may_act(target) {
            self.os.focus_window(id);
            self.note_wm_focused_window(id, now);
        }
    }

    fn focus_display(&mut self, direction: Direction, now: Instant) {
        let current_idx = self.active_workspace_idx();
        if current_idx >= self.workspaces.len() {
            return;
        }
        let Some(target_idx) = self.managed_direction_target(current_idx, direction) else {
            log::debug!(
                "focus_display {:?} no target from workspace {}",
                direction,
                current_idx
            );
            return;
        };
        // Always land focused_output even when the target workspace is empty.
        let target_mon = self.workspaces[target_idx].monitor_id;
        if !self.display_may_act(target_mon) {
            log::info!(
                "focus_display {:?} refused — display {} is in Space limbo",
                direction,
                target_mon
            );
            return;
        }
        self.displays.set_focused_output(target_mon);
        if let Some(wid) = self.workspaces[target_idx].focused_window_id() {
            log::debug!(
                "focus_display {:?} workspace {} -> {} wid {}",
                direction,
                current_idx,
                target_idx,
                wid
            );
            self.os.focus_window(wid);
            self.note_wm_focused_window(wid, now);
        } else {
            log::debug!(
                "focus_display {:?} target {} has no windows",
                direction,
                target_idx
            );
            self.note_empty_output_selected();
        }
    }

    /// Move the focused window onto the visible workspace of the display in
    /// `direction`; focus stays on the source output.
    fn move_window_to_display(&mut self, direction: Direction) {
        let current_idx = self.active_workspace_idx();
        if current_idx >= self.workspaces.len() {
            return;
        }
        let Some(target_idx) = self.managed_direction_target(current_idx, direction) else {
            return;
        };
        self.move_focused_to_workspace(target_idx);
    }

    fn command_reconciles_focus(cmd: &Command) -> bool {
        matches!(
            cmd,
            Command::Focus { .. }
                | Command::CycleWindow { .. }
                | Command::MoveWindow { .. }
                | Command::Split { .. }
                | Command::Workspace { .. }
                | Command::MoveWindowToWorkspace { .. }
                | Command::FocusDisplay { .. }
                | Command::MoveWindowToDisplay { .. }
                | Command::Close
                | Command::CycleLayout
                | Command::TogglePopout
                | Command::ToggleMagnify
                | Command::SelectLayout { .. }
                | Command::ResizePane { .. }
        )
    }

    /// Refuse active-workspace commands while the focused display is in Space
    /// limbo (non-first desktop or fullscreen). Commands with their own target
    /// resolution (`Workspace`, `FocusDisplay`, `MoveWindowToDisplay`,
    /// `MoveWindowToWorkspace`, `TogglePopout`) gate at the resolved ends.
    fn command_refused_by_space_gate(&self, cmd: &Command) -> bool {
        let acts_on_active = matches!(
            cmd,
            Command::Focus { .. }
                | Command::CycleWindow { .. }
                | Command::MoveWindow { .. }
                | Command::Split { .. }
                | Command::Close
                | Command::CycleLayout
                | Command::ToggleMagnify
                | Command::SelectLayout { .. }
                | Command::ResizePane { .. }
        );
        acts_on_active && !self.active_display_may_act()
    }
}

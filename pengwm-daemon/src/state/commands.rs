use std::sync::mpsc;
use std::time::{Duration, Instant};

use pengwm_core::command::{Command, DaemonResponse};
use pengwm_core::tree::{Direction, WindowId};

use super::StateManager;

/// Owns the `Command` dispatch: the single vocabulary every surface (IPC,
/// keybinds, config watcher) feeds into `StateManager::on_command`.
/// Per-monitor switch, overflow carry and cross-display moves live here;
/// the focus module owns switch protection. `StateManager` retains the
/// workspace tree, `DisplaySet`, layout application and `UiHandle` — this module only
/// orchestrates them. The three helpers exercised directly by
/// `state::tests` are `pub(super)`; the rest is private to the module.
impl StateManager {
    /// Handle one `Command` from any surface (IPC, keybind, config watcher).
    /// `tx` is `None` for fire-and-forget sources; the reply is only sent when
    /// a caller is waiting on it.
    pub fn on_command(&mut self, cmd: Command, tx: Option<mpsc::SyncSender<DaemonResponse>>) {
        let now = Instant::now();
        // Commands cannot afford the tick throttle: a swipe that just
        // landed on Desktop 2 must refuse the next keybind immediately.
        self.refresh_space_gate(now, true);
        if Self::command_reconciles_focus(&cmd) {
            self.reconcile_os_focus_for_command(now);
        }
        if self.command_refused_by_space_gate(&cmd) {
            log::info!(
                "command {:?} refused — the acting display shows a non-first native desktop",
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
                let ws = &mut self.workspaces[idx];
                ws.apply_split_direction(direction);
                self.apply_layout(idx);
            }
            Command::Workspace { id } => {
                // Global: id is a 1-based index into config order, any output.
                // A switch to a workspace visible on another output moves
                // *focus* there (i3 rule) — the workspace only moves between
                // outputs by an explicit command.
                let n = id as usize;
                if n != 0 {
                    let current_idx = self.active_workspace_idx();
                    if current_idx < self.workspaces.len() {
                        if let Some(mon) = self
                            .displays
                            .focused_output()
                            .or_else(|| self.workspaces.get(current_idx).map(|ws| ws.monitor_id))
                        {
                            self.displays.set_focused_output(mon);
                        }
                        if let Some(target) = self.displays.resolve_workspace(n, &self.workspaces) {
                            let focus_first = self.focus_first_on_switch;
                            let display_snapshot = self.os.active_displays();
                            if !self.workspace_may_act(target) {
                                log::info!(
                                    "Workspace switch to {} refused — its display shows a non-first native desktop",
                                    n
                                );
                            } else if let Some(dec) = self.displays.plan_switch(
                                target,
                                &mut self.workspaces,
                                &display_snapshot,
                                focus_first,
                            ) {
                                let previous_window = self.workspaces[current_idx]
                                    .focused_window_id()
                                    .or_else(|| self.observed_os_window());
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
                                self.carry_overflow(current_idx, dec.show);
                                let focus = carried_focus
                                    .or(dec.focus)
                                    .or_else(|| self.workspaces[dec.show].focused_window_id());
                                for &idx in &dec.hide {
                                    self.hide_workspace(idx);
                                }
                                // Record the answered focus in the tree, then
                                // re-layout, then raise — DisplaySet answers,
                                // commands execute.
                                if let Some(wid) = focus {
                                    self.workspaces[dec.show].focus_window(wid);
                                }
                                for &idx in &dec.relayout {
                                    self.apply_layout(idx);
                                }
                                if dec.focus_only {
                                    self.apply_layout(dec.show);
                                    self.apply_layout(current_idx);
                                }
                                if let Some(wid) = focus.filter(|_| retained_overlay.is_none()) {
                                    self.os.focus_window(wid);
                                    self.note_wm_focused_window(wid, now);
                                } else if focus.is_none() && retained_overlay.is_none() {
                                    self.note_empty_output_selected();
                                }
                                // Stacking for every monitor whose visible
                                // workspace changed: normally the focused
                                // output shows `dec.show`. A focus-only
                                // cross-output switch changed nothing
                                // visible — both outputs already show what
                                // they showed. ADR-0002's raise funnel
                                // covers every said monitor.
                                if !dec.focus_only {
                                    self.reveal_stack(Some(self.workspaces[dec.show].monitor_id));
                                    if let Some(other) =
                                        dec.relayout.iter().copied().find(|&i| i != dec.show)
                                    {
                                        self.reveal_stack(Some(self.workspaces[other].monitor_id));
                                    }
                                }
                                if let Some(wid) = retained_overlay {
                                    // AXRaise restores stacking but doesn't guarantee
                                    // keyboard focus, especially with several overlays.
                                    self.os.focus_window(wid);
                                    self.note_wm_focused_window(wid, now);
                                }
                                self.protect_workspace_switch_from(now, previous_window);
                                self.flash_workspace_pills();
                            } else if target == current_idx {
                                self.flash_workspace_pills();
                            }
                        } else {
                            log::debug!(
                                "Workspace id {} out of range (has {} workspaces)",
                                n,
                                self.workspaces.len()
                            );
                        }
                    }
                }
            }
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
                let ratio = self.main_ratio;
                self.workspaces[idx].cycle_preset(ratio);
                self.apply_layout(idx);
            }
            Command::TogglePopout => self.toggle_popout(),
            Command::ToggleMagnify => {
                let idx = self.active_workspace_idx();
                let ws = &mut self.workspaces[idx];
                ws.toggle_magnify();
                self.apply_layout(idx);
            }
            Command::SelectLayout { preset } => {
                let idx = self.active_workspace_idx();
                let ratio = self.main_ratio;
                self.workspaces[idx].apply_preset(preset, ratio);
                self.apply_layout(idx);
            }
            Command::ResizePane { direction } => {
                let idx = self.active_workspace_idx();
                self.workspaces[idx].resize_focused(direction);
                self.apply_layout(idx);
            }
            Command::SetGapOuter { pixels } => {
                self.gap_outer = pixels.max(0) as f64;
                self.apply_layout(self.active_workspace_idx());
            }
            Command::SetGapInner { pixels } => {
                self.gap_inner = pixels.max(0) as f64;
                self.apply_layout(self.active_workspace_idx());
            }
            Command::ReloadConfig => {
                self.reload_config();
            }
            Command::QueryState => {
                let info = self
                    .workspaces
                    .iter()
                    .map(|ws| pengwm_core::command::WorkspaceInfo {
                        name: ws.name.clone(),
                        monitor_id: ws.monitor_id,
                        window_count: ws.all_owned().len(),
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
                // Persist session (topology + active + placements + gaps)
                // atomically before exit. The persistence module owns the
                // target path (real file in prod, harness tempdir in tests),
                // so this funnel runs unconditionally and tests exercise the
                // real round trip.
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
        if target == current {
            return;
        }
        // Both ends must be managed surfaces: the source acts, and the
        // destination would receive (and be hidden on) a gated display.
        if !self.workspace_may_act(current) || !self.workspace_may_act(target) {
            log::info!(
                "move to workspace {} refused — a display shows a non-first native desktop",
                target
            );
            return;
        }
        let window_id = self.workspaces[current].focused_window_id();
        if let Some(wid) = window_id {
            self.transfer_window(current, target, wid);
            self.workspaces[target].focus_window(wid);
        }
        self.publish_bar_state();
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
        let displays = self.os.active_displays();
        let Some(target) =
            self.displays
                .direction_target(&self.workspaces, idx, direction, &displays)
        else {
            return;
        };
        if !self.transfer_pending_window(idx, target, id) {
            return;
        }
        // The moved window keeps focus across the move, like the tree
        // swap keeps the (re)focused tile and an explicit move focuses
        // its target after the transition completes.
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
        let displays = self.os.active_displays();
        let target_idx = match self.displays.direction_target(
            &self.workspaces,
            current_idx,
            direction,
            &displays,
        ) {
            Some(idx) => idx,
            None => {
                log::debug!(
                    "focus_display {:?} no target from workspace {}",
                    direction,
                    current_idx
                );
                return;
            }
        };
        // Bookkeeping first: focus always lands, even on an empty workspace
        // (#2/Q9) — otherwise the next switch/move resolves on a stale output.
        let target_mon = self.workspaces[target_idx].monitor_id;
        if !self.display_may_act(target_mon) {
            log::info!(
                "focus_display {:?} refused — display {} shows a non-first native desktop",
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
            self.publish_bar_state();
        }
    }

    /// Throw the focused window onto the visible workspace of the display in
    /// `direction`. Full targets receive a bound overlay; focus
    /// stays on the source output (#2/Q11).
    fn move_window_to_display(&mut self, direction: Direction) {
        let current_idx = self.active_workspace_idx();
        if current_idx >= self.workspaces.len() {
            return;
        }
        let displays = self.os.active_displays();
        let target_idx = match self.displays.direction_target(
            &self.workspaces,
            current_idx,
            direction,
            &displays,
        ) {
            Some(idx) => idx,
            None => return,
        };
        if target_idx == current_idx {
            return;
        }
        // The move acts on the source desktop and lands on the target's
        // visible one: both must be managed surfaces.
        if !self.workspace_may_act(current_idx) || !self.workspace_may_act(target_idx) {
            log::info!(
                "move_window_to_display {:?} refused — a display shows a non-first native desktop",
                direction
            );
            return;
        }
        let wid = match self.workspaces[current_idx].focused_window_id() {
            Some(id) => id,
            None => return,
        };
        log::debug!(
            "move_window_to_display {:?} wid {} workspace {} -> {}",
            direction,
            wid,
            current_idx,
            target_idx,
        );
        self.transfer_window(current_idx, target_idx, wid);
        self.workspaces[target_idx].focus_window(wid);
        self.publish_bar_state();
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

    /// Commands that act on the focused workspace are refused wholesale
    /// while its display shows a non-first native desktop (Q7). Commands
    /// with their own target resolution (`Workspace`, `FocusDisplay`,
    /// `MoveWindowToDisplay`, `MoveWindowToWorkspace`, `TogglePopout`) gate at the
    /// resolved ends; global, model-only commands (`SetGap*`,
    /// `RevealAll`, `ReloadConfig`, `QueryState`, `Quit`)
    /// stay available — their OS writes are gated by the write paths.
    fn command_refused_by_space_gate(&self, cmd: &Command) -> bool {
        let acts_on_active = matches!(
            cmd,
            Command::Focus { .. }
                | Command::CycleWindow { .. }
                | Command::MoveWindow { .. }
                | Command::Split { .. }
                | Command::MoveWindowToWorkspace { .. }
                | Command::Close
                | Command::CycleLayout
                | Command::ToggleMagnify
                | Command::SelectLayout { .. }
                | Command::ResizePane { .. }
        );
        acts_on_active && !self.active_display_may_act()
    }
}

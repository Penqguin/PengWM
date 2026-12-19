use std::sync::Arc;

use crate::tree::{Direction, SplitDirection, WindowId};
use crate::workspace::LayoutPreset;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Command {
    Focus {
        direction: Direction,
    },
    MoveWindow {
        direction: Direction,
    },
    Split {
        direction: SplitDirection,
    },
    Workspace {
        id: u32,
    },
    MoveWindowToWorkspace {
        id: u32,
    },
    FocusDisplay {
        direction: Direction,
    },
    MoveWindowToDisplay {
        direction: Direction,
    },
    Close,
    /// Advance the active workspace to the next preset in
    /// `LayoutPreset::all()` order (wrapping, per-workspace).
    CycleLayout,
    CycleWindow {
        backward: bool,
    },
    /// Toggle tmux-popup style magnify on the focused window.
    ToggleMagnify,
    /// Pop the macOS-focused tileable window out of tiling, or put it back.
    TogglePopout,
    /// Rearrange the active workspace into a named tmux-style preset.
    SelectLayout {
        preset: LayoutPreset,
    },
    /// Push the divider one step toward `direction` (arrow-side edge moves
    /// with the arrow; outward press at the edge shrinks).
    ResizePane {
        direction: Direction,
    },
    SetGapOuter {
        pixels: i32,
    },
    SetGapInner {
        pixels: i32,
    },
    ReloadConfig,
    QueryState,
    /// Shut the daemon down (and the menubar with it, plus the LaunchAgent
    /// job itself so the daemon stays quit). Used by the menubar's Quit item
    /// and `pengwm quit`.
    Quit,
    /// Re-tile all hidden windows back into their remembered workspaces.
    /// Daemon-down safety net counterpart to the bottom-edge clamped hide.
    RevealAll,
}

impl Command {
    /// Parse one kebab-case action string from keybind config (e.g.
    /// `move-window-left`, `cycle-layout`, `workspace-3`).
    pub fn parse_action(s: &str) -> Option<Command> {
        let fixed = match s {
            "cycle-window" => Command::CycleWindow { backward: false },
            "cycle-window-backward" => Command::CycleWindow { backward: true },
            "split-horizontal" => Command::Split {
                direction: SplitDirection::Horizontal,
            },
            "split-vertical" => Command::Split {
                direction: SplitDirection::Vertical,
            },
            "close" => Command::Close,
            "cycle-layout" => Command::CycleLayout,
            "toggle-magnify" => Command::ToggleMagnify,
            "toggle-popout" => Command::TogglePopout,
            "reload-config" => Command::ReloadConfig,
            "query-state" => Command::QueryState,
            "quit" => Command::Quit,
            "reveal-all" => Command::RevealAll,
            _ => return Self::parse_parameterized_action(s),
        };
        Some(fixed)
    }

    fn parse_parameterized_action(s: &str) -> Option<Command> {
        if let Some(d) = s.strip_prefix("focus-display-") {
            return parse_direction(d).map(|direction| Command::FocusDisplay { direction });
        }
        if let Some(d) = s.strip_prefix("focus-") {
            return parse_direction(d).map(|direction| Command::Focus { direction });
        }
        if let Some(d) = s.strip_prefix("move-window-to-display-") {
            return parse_direction(d).map(|direction| Command::MoveWindowToDisplay { direction });
        }
        if let Some(n) = s.strip_prefix("move-window-to-workspace-") {
            return Command::parse_id(n).map(|id| Command::MoveWindowToWorkspace { id });
        }
        if let Some(d) = s.strip_prefix("move-window-") {
            return parse_direction(d).map(|direction| Command::MoveWindow { direction });
        }
        if let Some(d) = s.strip_prefix("resize-pane-") {
            return parse_direction(d).map(|direction| Command::ResizePane { direction });
        }
        if let Some(name) = s.strip_prefix("select-layout-") {
            return LayoutPreset::all()
                .into_iter()
                .find(|p| p.name() == name)
                .map(|preset| Command::SelectLayout { preset });
        }
        if let Some(n) = s.strip_prefix("workspace-") {
            return Command::parse_id(n).map(|id| Command::Workspace { id });
        }
        if let Some(n) = s.strip_prefix("set-gap-outer-") {
            return n
                .parse::<i32>()
                .ok()
                .map(|pixels| Command::SetGapOuter { pixels });
        }
        if let Some(n) = s.strip_prefix("set-gap-inner-") {
            return n
                .parse::<i32>()
                .ok()
                .map(|pixels| Command::SetGapInner { pixels });
        }
        None
    }

    /// True for commands that are safe to fire repeatedly while a prefix is
    /// armed (resize, focus, …). One-shot commands (close, quit, …) always
    /// disarm the prefix so a stray repeat can't destroy anything.
    pub fn is_repeatable(&self) -> bool {
        matches!(
            self,
            Command::Focus { .. }
                | Command::MoveWindow { .. }
                | Command::Split { .. }
                | Command::ResizePane { .. }
                | Command::SelectLayout { .. }
                | Command::CycleLayout
                | Command::CycleWindow { .. }
                | Command::FocusDisplay { .. }
                | Command::MoveWindowToDisplay { .. }
        )
    }

    fn parse_id(n: &str) -> Option<u32> {
        n.parse::<u32>().ok().filter(|&n| n > 0)
    }
}

fn parse_direction(s: &str) -> Option<Direction> {
    match s {
        "left" => Some(Direction::Left),
        "right" => Some(Direction::Right),
        "up" => Some(Direction::Up),
        "down" => Some(Direction::Down),
        _ => None,
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub enum DaemonResponse {
    Ack,
    State { workspaces: Vec<WorkspaceInfo> },
    Error { message: String },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WorkspaceInfo {
    pub name: String,
    pub monitor_id: u32,
    pub window_count: usize,
    pub focused_window: Option<WindowId>,
}

/// Messages the daemon pushes to the in-process UI layer (`menubar` + `hud`).
#[derive(Debug, Clone)]
pub enum BarMessage {
    State(BarState),
    Pill {
        cards: Vec<PillCard>,
        duration_ms: u64,
    },
    PillHide,
    /// Remove ineligible displays without extending surviving pills.
    PillRetain {
        display_ids: Vec<u32>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct PillCard {
    pub display_id: u32,
    pub number: usize,
    pub name: String,
    pub focused: bool,
    pub locked: bool,
}

impl PillCard {
    pub fn label(&self) -> String {
        if self.locked {
            format!("{} · {} · locked", self.number, self.name)
        } else {
            format!("{} · {}", self.number, self.name)
        }
    }
}

#[derive(Debug, Clone)]
pub struct BarWorkspace {
    pub name: String,
    pub window_count: usize,
    pub active: bool,
    pub locked: bool,
    /// Display names of the apps owning each window in this workspace (e.g.
    /// `["Safari", "Terminal"]`). One entry per window; consumers that only
    /// need counts ignore it.
    pub windows: Vec<Arc<str>>,
}

#[derive(Debug, Clone)]
pub struct BarState {
    pub workspaces: Vec<BarWorkspace>,
    /// Index into `workspaces` of the currently focused workspace.
    pub active_workspace: usize,
}

#[cfg(test)]
#[path = "tests/command.rs"]
mod tests;

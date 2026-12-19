use pengwm_core::command::{BarMessage, PillCard};

use super::StateManager;

impl StateManager {
    pub(super) fn configure_pills(&mut self, enabled: bool, duration_ms: u64) {
        self.pill_enabled = enabled;
        self.pill_duration_ms = duration_ms.max(1);
        if !enabled {
            self.ui.send(BarMessage::PillHide);
        }
    }

    pub(super) fn retain_workspace_pills(&self) {
        if !self.pill_enabled {
            return;
        }
        let display_ids = self
            .os
            .active_displays()
            .into_iter()
            .filter(|display| {
                self.displays.active().contains_key(&display.id) && self.display_may_act(display.id)
            })
            .map(|display| display.id)
            .collect();
        self.ui.send(BarMessage::PillRetain { display_ids });
    }

    pub(super) fn flash_workspace_pills(&self) {
        if !self.pill_enabled {
            return;
        }
        let active = self.displays.active();
        let focused = self.displays.focused_output();
        let mut cards = Vec::new();
        for display in self.os.active_displays() {
            if !self.display_may_act(display.id) {
                continue;
            }
            let Some(&index) = active.get(&display.id) else {
                continue;
            };
            let Some(workspace) = self.workspaces.get(index) else {
                continue;
            };
            cards.push(PillCard {
                display_id: display.id,
                number: index + 1,
                name: workspace.name.clone(),
                focused: focused == Some(display.id),
                locked: false,
            });
        }
        self.ui.send(BarMessage::Pill {
            cards,
            duration_ms: self.pill_duration_ms.max(1),
        });
    }

    pub(super) fn flash_locked_pill(&self, monitor_id: u32) {
        if !self.pill_enabled || !self.locked_indicator {
            return;
        }
        let Some(index) = self.displays.visible_on(monitor_id) else {
            return;
        };
        let Some(workspace) = self.workspaces.get(index) else {
            return;
        };
        self.ui.send(BarMessage::Pill {
            cards: vec![PillCard {
                display_id: monitor_id,
                number: index + 1,
                name: workspace.name.clone(),
                focused: true,
                locked: true,
            }],
            duration_ms: self.pill_duration_ms.max(1),
        });
    }
}

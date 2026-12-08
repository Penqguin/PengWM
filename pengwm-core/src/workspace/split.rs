use crate::tree::{NodeData, SplitDirection};

use super::Workspace;

impl Workspace {
    /// Record the split direction for the next window added (focus is
    /// window-centric; split-container focus is unused).
    pub fn apply_split_direction(&mut self, direction: SplitDirection) {
        self.pending_split = Some(direction);
    }

    pub(super) fn next_direction(&self) -> SplitDirection {
        let default = if self.is_widescreen() {
            SplitDirection::Vertical
        } else {
            SplitDirection::Horizontal
        };
        let focused = match self.focused_node {
            Some(id) => id,
            None => return default,
        };
        match self
            .arena
            .get(focused)
            .and_then(|n| n.parent)
            .and_then(|pid| self.arena.get(pid))
            .map(|p| &p.data)
        {
            Some(NodeData::Split { direction, .. }) => match direction {
                SplitDirection::Horizontal => SplitDirection::Vertical,
                SplitDirection::Vertical => SplitDirection::Horizontal,
            },
            _ => default,
        }
    }

    fn is_widescreen(&self) -> bool {
        self.monitor_size.0 > self.monitor_size.1
    }
}

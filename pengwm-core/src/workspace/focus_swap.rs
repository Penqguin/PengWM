use crate::tree::{Direction, NodeData, NodeId, SplitDirection, WindowId};

use super::Workspace;

impl Workspace {
    pub fn focus_window(&mut self, window_id: WindowId) {
        if self.is_overlay(window_id) {
            self.focused_overlay = Some(window_id);
            return;
        }
        let node_id = match self.find_window(window_id) {
            Some(id) => id,
            None => return,
        };
        self.set_focused_node(node_id);
    }

    pub fn focus_neighbor(&mut self, direction: Direction) {
        let from = match self.focused_node {
            Some(id) => id,
            None => return,
        };
        let target = match self.find_neighbor(from, direction) {
            Some(id) => id,
            None => return,
        };
        self.set_focused_node(target);
    }

    pub fn swap_windows_by_id(&mut self, dragged_id: WindowId, target_id: WindowId) -> bool {
        let Some(dragged_node) = self.find_window(dragged_id) else {
            return false;
        };
        let Some(target_node) = self.find_window(target_id) else {
            return false;
        };
        if dragged_node == target_node {
            return false;
        }
        self.swap_node_data(dragged_node, target_node);
        true
    }

    pub fn swap_window(&mut self, direction: Direction) {
        if self.focused_overlay.is_some() {
            return;
        }
        let Some(focused) = self.focused_node else {
            return;
        };
        let Some(target) = self.find_neighbor(focused, direction) else {
            return;
        };
        self.swap_node_data(focused, target);
    }

    fn swap_node_data(&mut self, from: NodeId, target: NodeId) {
        let from_data = self.arena.get(from).unwrap().data.clone();
        let target_data = self.arena.get(target).unwrap().data.clone();
        self.arena.get_mut(from).unwrap().data = target_data;
        self.arena.get_mut(target).unwrap().data = from_data;
        self.focused_node = Some(target);
    }

    pub fn find_window(&self, window_id: WindowId) -> Option<NodeId> {
        self.arena.find_window(window_id)
    }

    #[cfg(test)]
    pub fn all_windows(&self) -> Vec<WindowId> {
        self.arena.all_windows()
    }

    /// Iterate over every owned window: tree members, pending overlays,
    /// and workspace-bound popups, without allocating.
    pub fn owned_iter(&self) -> impl Iterator<Item = WindowId> + '_ {
        self.arena
            .windows_iter()
            .map(|(wid, _)| wid)
            .chain(self.overlay_iter())
    }

    /// Count of every window the workspace owns: tree members, pending
    /// overlays, and popups. `window_count` stays tree-only — popups and
    /// pending windows never consume `max_tiles`.
    pub fn owned_count(&self) -> usize {
        self.window_count() + self.pending.len() + self.popups.len()
    }

    /// True when the workspace owns no windows (no tree nodes, pending
    /// overlays, or popups).
    pub fn is_empty(&self) -> bool {
        self.root.is_none() && self.pending.is_empty() && self.popups.is_empty()
    }

    /// Every window the workspace owns: tree members, pending overlays,
    /// and workspace-bound popups.
    #[cfg(test)]
    pub fn all_owned(&self) -> Vec<WindowId> {
        self.owned_iter().collect()
    }

    pub fn window_count(&self) -> usize {
        // Count in place — `all_windows()` allocates a throwaway `Vec`,
        // and this runs per overflow-routing step and per bar publish.
        self.arena.windows_iter().count()
    }

    pub fn focused_window_id(&self) -> Option<WindowId> {
        self.focused_overlay.or_else(|| {
            self.focused_node.and_then(|nid| {
                if let NodeData::Window { window_id, .. } = &self.arena.get(nid)?.data {
                    Some(*window_id)
                } else {
                    None
                }
            })
        })
    }

    /// Spatial-first window id without mutating focus. Lets `DisplaySet`
    /// answer a switch's focus target while tree mutation stays with the
    /// caller (answers vs executes seam).
    pub fn first_window_id(&self) -> Option<WindowId> {
        let root = self.root?;
        let leaf = self.leftmost_leaf(root);
        if let NodeData::Window { window_id, .. } = &self.arena.get(leaf)?.data {
            Some(*window_id)
        } else {
            None
        }
    }

    pub(super) fn set_focused_node(&mut self, node_id: NodeId) {
        self.focused_overlay = None;
        self.focused_node = Some(node_id);
    }

    pub(super) fn focus_nearest_leaf(&mut self) {
        match self.root {
            Some(root_id) => {
                let leaf = self.leftmost_leaf(root_id);
                self.set_focused_node(leaf);
            }
            None => {
                self.focused_node = None;
            }
        }
    }

    pub(super) fn find_ancestor_split(
        &self,
        from_node: NodeId,
        target_axis: SplitDirection,
    ) -> Option<(NodeId, NodeId)> {
        let mut current = from_node;
        loop {
            let pid = self.arena.get(current)?.parent?;
            let parent = self.arena.get(pid)?;
            if matches!(&parent.data, NodeData::Split { direction, .. } if *direction == target_axis)
            {
                return Some((pid, current));
            }
            current = pid;
        }
    }

    fn find_neighbor(&self, from_node: NodeId, direction: Direction) -> Option<NodeId> {
        let is_forward = direction.is_forward();
        let (split_id, branch_id) = self.find_ancestor_split(from_node, direction.axis())?;

        let split = self.arena.get(split_id)?;
        let pos = split.children.iter().position(|&c| c == branch_id)?;
        let n_children = split.children.len();

        let target_pos = if is_forward {
            (pos + 1) % n_children
        } else if pos == 0 {
            n_children - 1
        } else {
            pos - 1
        };

        Some(self.edge_leaf(split.children[target_pos], is_forward))
    }

    fn leftmost_leaf(&self, node_id: NodeId) -> NodeId {
        self.edge_leaf(node_id, true)
    }

    fn edge_leaf(&self, node_id: NodeId, leftmost: bool) -> NodeId {
        let node = self.arena.get(node_id).unwrap();
        match &node.data {
            NodeData::Window { .. } => node_id,
            NodeData::Split { .. } => {
                let child = if leftmost {
                    node.children.first()
                } else {
                    node.children.last()
                };
                match child {
                    Some(&c) => self.edge_leaf(c, leftmost),
                    None => node_id,
                }
            }
        }
    }
}

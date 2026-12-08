use serde::{Deserialize, Serialize};

pub type NodeId = u64;

pub type WindowId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    pub fn axis(&self) -> SplitDirection {
        match self {
            Direction::Left | Direction::Right => SplitDirection::Vertical,
            Direction::Up | Direction::Down => SplitDirection::Horizontal,
        }
    }

    pub fn is_forward(&self) -> bool {
        matches!(self, Direction::Right | Direction::Down)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum SplitDirection {
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, Serialize)]
pub enum NodeData {
    Window {
        window_id: WindowId,
    },
    Split {
        direction: SplitDirection,
        ratios: Vec<f64>,
    },
}

impl<'de> Deserialize<'de> for NodeData {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        enum NodeDataCompat {
            Window {
                window_id: WindowId,
                // Accept legacy `state.toml` v1 files that persisted `is_focused`.
                #[serde(default, rename = "is_focused")]
                _is_focused: serde::de::IgnoredAny,
            },
            Split {
                direction: SplitDirection,
                ratios: Vec<f64>,
            },
        }

        match NodeDataCompat::deserialize(deserializer)? {
            NodeDataCompat::Window { window_id, .. } => Ok(NodeData::Window { window_id }),
            NodeDataCompat::Split { direction, ratios } => {
                Ok(NodeData::Split { direction, ratios })
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Node {
    pub id: NodeId,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub data: NodeData,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Arena {
    pub(crate) nodes: std::collections::HashMap<NodeId, Node>,
    next_id: NodeId,
}

impl Default for Arena {
    fn default() -> Self {
        Self::new()
    }
}

impl Arena {
    /// Equal shares for `n` children — the ratio length invariant lives
    /// beside the node type it guards.
    pub(crate) fn equal_shares(n: usize) -> Vec<f64> {
        vec![1.0 / n as f64; n]
    }

    pub fn new() -> Self {
        Self {
            nodes: std::collections::HashMap::new(),
            next_id: 1,
        }
    }

    pub fn alloc(&mut self, data: NodeData) -> NodeId {
        let id = self.next_id;
        self.next_id += 1;
        let node = Node {
            id,
            parent: None,
            children: Vec::new(),
            data,
        };
        self.nodes.insert(id, node);
        id
    }

    pub fn get(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(&id)
    }

    pub fn get_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        self.nodes.get_mut(&id)
    }

    pub(crate) fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn descendants(&self, id: NodeId) -> Vec<NodeId> {
        let mut result = Vec::new();
        let mut stack = vec![id];
        while let Some(current) = stack.pop() {
            if let Some(node) = self.nodes.get(&current) {
                for &child in &node.children {
                    result.push(child);
                    stack.push(child);
                }
            }
        }
        result
    }

    pub fn remove(&mut self, id: NodeId) -> Option<Node> {
        let descendants = self.descendants(id);
        if let Some(node) = self.nodes.get(&id) {
            if let Some(parent_id) = node.parent {
                if let Some(parent) = self.nodes.get_mut(&parent_id) {
                    parent.children.retain(|&c| c != id);
                }
            }
        }
        let root_node = self.nodes.remove(&id);
        for desc_id in descendants {
            self.nodes.remove(&desc_id);
        }
        root_node
    }

    // -- child-list mutation ---------------------------------------------------
    // The interface for building trees. Children lists and split ratios are
    // wired together here, by construction — call sites splicing `children`
    // by hand and remembering `insert_balanced`/`rebalance_ratios` afterwards
    // were the reason the ratio invariant drifted, whatever the drift rescue
    // branch pretended.

    /// Allocate a split with equal shares for `children`, wiring every
    /// child's parent and the split's own parent. The one constructor for
    /// split nodes — `ratios.len() == children.len()` holds by construction.
    pub fn alloc_split(
        &mut self,
        direction: SplitDirection,
        parent: Option<NodeId>,
        children: &[NodeId],
    ) -> NodeId {
        let id = self.alloc(NodeData::Split {
            direction,
            ratios: Self::equal_shares(children.len()),
        });
        for &child in children {
            self.nodes.get_mut(&child).unwrap().parent = Some(id);
        }
        self.set_children(id, children);
        if let Some(pid) = parent {
            self.nodes.get_mut(&id).unwrap().parent = Some(pid);
        }
        id
    }

    /// Point `parent`'s children at `children` (each child's parent field
    /// follows). Pure wiring — split shares are *not* touched; callers
    /// pick their policy (`equalize` for re-equalize, slot splices for
    /// preserve).
    pub fn set_children(&mut self, parent: NodeId, children: &[NodeId]) {
        for &child in children {
            self.nodes.get_mut(&child).unwrap().parent = Some(parent);
        }
        self.nodes
            .get_mut(&parent)
            .expect("set_children: parent exists")
            .children = children.to_vec();
    }

    /// Re-equalize a split's shares across its children. The policy half
    /// of `set_children` — the share-preserving operations (removals, slot
    /// splices) never call it. Drift is repaired here too: the vector is
    /// rebuilt, not patched, so a drifted length costs the design, and no
    /// caller needs a rescue branch.
    pub fn equalize(&mut self, split_id: NodeId) {
        let n = self
            .nodes
            .get(&split_id)
            .map(|n| n.children.len())
            .unwrap_or(0);
        if n == 0 {
            return;
        }
        if let Some(node) = self.nodes.get_mut(&split_id) {
            if let NodeData::Split { ref mut ratios, .. } = &mut node.data {
                *ratios = Self::equal_shares(n);
            }
        }
    }

    /// Append `child` under `parent` and, for a split parent, make room:
    /// the survivors' shares scale down by one slot and the newcomer takes
    /// an equal slice (preserves relative sizes — no re-equalize). A drifted
    /// ratio vector is resorted to equal shares here, at the container.
    pub fn attach(&mut self, parent: NodeId, child: NodeId) {
        self.nodes.get_mut(&child).unwrap().parent = Some(parent);
        let (is_split, n) = match self.nodes.get(&parent) {
            Some(node) => (
                matches!(node.data, NodeData::Split { .. }),
                node.children.len() + 1,
            ),
            None => (false, 0),
        };
        self.nodes.get_mut(&parent).unwrap().children.push(child);
        if is_split {
            if let Some(node) = self.nodes.get_mut(&parent) {
                if let NodeData::Split { ref mut ratios, .. } = &mut node.data {
                    if ratios.len() + 1 == n {
                        let scale = (n - 1) as f64 / n as f64;
                        for r in ratios.iter_mut() {
                            *r *= scale;
                        }
                        ratios.push(1.0 / n as f64);
                    } else {
                        // Lengths drifted out of sync — restore at the
                        // container, once, where the invariant belongs.
                        *ratios = Self::equal_shares(n);
                    }
                }
            }
        }
    }

    /// Swap `old` for `new` in `parent`'s children and re-parent `new`.
    /// Ratio counts are unchanged.
    pub fn replace_child(&mut self, parent: NodeId, old: NodeId, new: NodeId) -> bool {
        let Some(slot) = self
            .nodes
            .get(&parent)
            .and_then(|node| node.children.iter().position(|&c| c == old))
        else {
            return false;
        };
        self.nodes.get_mut(&parent).unwrap().children[slot] = new;
        self.nodes.get_mut(&new).unwrap().parent = Some(parent);
        true
    }

    /// Find the node that holds `window_id`, if any. Encapsulates the scan so
    /// `Workspace` doesn't reach into `nodes` directly.
    pub fn find_window(&self, window_id: WindowId) -> Option<NodeId> {
        for (id, node) in &self.nodes {
            if let NodeData::Window { window_id: wid, .. } = &node.data {
                if *wid == window_id {
                    return Some(*id);
                }
            }
        }
        None
    }

    /// All window ids currently in the arena.
    #[cfg(test)]
    pub fn all_windows(&self) -> Vec<WindowId> {
        self.nodes
            .values()
            .filter_map(|n| {
                if let NodeData::Window { window_id, .. } = &n.data {
                    Some(*window_id)
                } else {
                    None
                }
            })
            .collect()
    }

    /// Iterate over window nodes (window_id, node_id) pairs.
    pub fn windows_iter(&self) -> impl Iterator<Item = (WindowId, NodeId)> + '_ {
        self.nodes.iter().filter_map(|(id, node)| {
            if let NodeData::Window { window_id, .. } = &node.data {
                Some((*window_id, *id))
            } else {
                None
            }
        })
    }
}

#[cfg(test)]
#[path = "tests/tree.rs"]
mod tests;

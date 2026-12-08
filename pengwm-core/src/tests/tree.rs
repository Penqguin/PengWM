use super::*;

fn split_ratios(node: &Node) -> Option<&[f64]> {
    match &node.data {
        NodeData::Split { ratios, .. } => Some(ratios),
        NodeData::Window { .. } => None,
    }
}

#[test]
fn arena_alloc_and_get() {
    let mut arena = Arena::new();
    let id = arena.alloc(NodeData::Window { window_id: 42 });
    assert_eq!(arena.len(), 1);
    let node = arena.get(id).unwrap();
    assert_eq!(node.id, id);
    assert!(node.parent.is_none());
    assert!(node.children.is_empty());
}

#[test]
fn arena_remove_leaf_updates_parent() {
    let mut arena = Arena::new();
    let child_a = arena.alloc(NodeData::Window { window_id: 1 });
    let child_b = arena.alloc(NodeData::Window { window_id: 2 });
    let parent = arena.alloc_split(SplitDirection::Vertical, None, &[child_a, child_b]);

    arena.remove(child_a);
    assert_eq!(arena.len(), 2);
    let p = arena.get(parent).unwrap();
    assert_eq!(p.children, vec![child_b]);
}

#[test]
fn arena_remove_subtree_removes_all() {
    let mut arena = Arena::new();
    let b = arena.alloc(NodeData::Window { window_id: 1 });
    let c = arena.alloc(NodeData::Window { window_id: 2 });
    let a = arena.alloc_split(SplitDirection::Vertical, None, &[b, c]);

    arena.remove(a);
    assert_eq!(arena.len(), 0);
}

#[test]
fn arena_descendants_nested() {
    let mut arena = Arena::new();
    let leaf_a = arena.alloc(NodeData::Window { window_id: 1 });
    let leaf_b = arena.alloc(NodeData::Window { window_id: 2 });
    let inner = arena.alloc_split(SplitDirection::Horizontal, None, &[leaf_a, leaf_b]);
    let root = arena.alloc_split(SplitDirection::Vertical, None, &[inner]);

    let desc = arena.descendants(root);
    assert_eq!(desc.len(), 3);
    assert!(desc.contains(&inner));
    assert!(desc.contains(&leaf_a));
    assert!(desc.contains(&leaf_b));
}

#[test]
fn alloc_split_wires_parents_and_equal_shares() {
    let mut arena = Arena::new();
    let a = arena.alloc(NodeData::Window { window_id: 1 });
    let b = arena.alloc(NodeData::Window { window_id: 2 });
    let s = arena.alloc_split(SplitDirection::Vertical, None, &[a, b]);
    assert_eq!(arena.get(s).unwrap().children, vec![a, b]);
    assert!(arena.get(s).unwrap().parent.is_none());
    assert_eq!(arena.get(a).unwrap().parent, Some(s));
    assert_eq!(
        split_ratios(arena.get(s).unwrap()),
        Some(&[0.5, 0.5][..]),
        "shares match the child count by construction"
    );
}

#[test]
fn attach_scales_shares_and_reparents() {
    let mut arena = Arena::new();
    let a = arena.alloc(NodeData::Window { window_id: 1 });
    let s = arena.alloc_split(SplitDirection::Vertical, None, &[a]);
    let c = arena.alloc(NodeData::Window { window_id: 9 });
    arena.attach(s, c);
    assert_eq!(arena.get(c).unwrap().parent, Some(s));
    // Two equal children after the attach: survivors scaled, newcomer equal.
    assert_eq!(split_ratios(arena.get(s).unwrap()), Some(&[0.5, 0.5][..]));
}

#[test]
fn replace_child_swaps_slot_and_reparents() {
    let mut arena = Arena::new();
    let a = arena.alloc(NodeData::Window { window_id: 1 });
    let b = arena.alloc(NodeData::Window { window_id: 2 });
    let s = arena.alloc_split(SplitDirection::Vertical, None, &[a]);
    assert!(arena.replace_child(s, a, b));
    assert_eq!(arena.get(s).unwrap().children, vec![b]);
    assert_eq!(arena.get(b).unwrap().parent, Some(s));
    // The old child's parent is the caller's business — in add_window
    // the replaced child was just re-parented to its new split, and
    // clearing here would destroy that wiring.
    assert_eq!(arena.get(a).unwrap().parent, Some(s));
    assert!(
        !arena.replace_child(s, a, b),
        "missing old child is a no-op"
    );
}

#[test]
fn set_children_wires_parents_without_touching_shares() {
    let mut arena = Arena::new();
    let a = arena.alloc(NodeData::Window { window_id: 1 });
    let b = arena.alloc(NodeData::Window { window_id: 2 });
    let s = arena.alloc(NodeData::Split {
        direction: SplitDirection::Vertical,
        ratios: vec![0.75],
    });
    arena.set_children(s, &[a, b]);
    assert_eq!(arena.get(s).unwrap().children, vec![a, b]);
    assert_eq!(
        split_ratios(arena.get(s).unwrap()),
        Some(&[0.75][..]),
        "wiring is not re-equalizing: share policy stays with the caller"
    );
    arena.equalize(s);
    assert_eq!(split_ratios(arena.get(s).unwrap()), Some(&[0.5, 0.5][..]));
}

//! Saved-query library tree: ordering, visible rows, ids, move rules, folder picker.
//! Port of `queryTree.ts`.
//!
//! The library's node type lives in `lumio-core::query_library::QueryNode`; callers map each node
//! to a [`TreeNode`] view (id, parent, folder flag, name) — only those fields matter here.

use std::cmp::Ordering;
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeNode {
    pub id: u32,
    pub parent_id: Option<u32>,
    pub is_folder: bool,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TreeRow<'a> {
    pub node: &'a TreeNode,
    pub depth: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderOption {
    pub id: Option<u32>,
    pub label: String,
}

/// `Intl.Collator(undefined, { sensitivity: "base" })` stand-in: case-insensitive; equal names
/// keep their input order (stable sort). Assumption: accents are not folded (ICU would).
fn base_compare(a: &str, b: &str) -> Ordering {
    a.to_lowercase().cmp(&b.to_lowercase())
}

/// Children of `parent_id`: folders first, then case-insensitive alphabetical.
pub fn children_of(nodes: &[TreeNode], parent_id: Option<u32>) -> Vec<&TreeNode> {
    let mut v: Vec<&TreeNode> = nodes.iter().filter(|n| n.parent_id == parent_id).collect();
    v.sort_by(|a, b| b.is_folder.cmp(&a.is_folder).then_with(|| base_compare(&a.name, &b.name)));
    v
}

/// Depth-first visible rows; children of folders not in `expanded` are skipped.
pub fn visible_rows<'a>(nodes: &'a [TreeNode], expanded: &HashSet<u32>) -> Vec<TreeRow<'a>> {
    fn walk<'a>(nodes: &'a [TreeNode], expanded: &HashSet<u32>, parent: Option<u32>, depth: usize, out: &mut Vec<TreeRow<'a>>) {
        for n in children_of(nodes, parent) {
            out.push(TreeRow { node: n, depth });
            if n.is_folder && expanded.contains(&n.id) {
                walk(nodes, expanded, Some(n.id), depth + 1, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(nodes, expanded, None, 0, &mut out);
    out
}

/// max(id) + 1 (1 on empty).
pub fn next_id(nodes: &[TreeNode]) -> u32 {
    nodes.iter().map(|n| n.id).max().unwrap_or(0) + 1
}

/// Ids of every node under `id` (any depth), excluding `id` itself.
pub fn descendant_ids(nodes: &[TreeNode], id: u32) -> Vec<u32> {
    let mut out = Vec::new();
    let mut stack = vec![id];
    while let Some(cur) = stack.pop() {
        for n in nodes.iter().filter(|n| n.parent_id == Some(cur)) {
            out.push(n.id);
            stack.push(n.id);
        }
    }
    out
}

/// Number of saved queries anywhere inside folder `folder_id` (for the delete confirm).
pub fn query_count_in(nodes: &[TreeNode], folder_id: u32) -> usize {
    let inside: HashSet<u32> = descendant_ids(nodes, folder_id).into_iter().collect();
    nodes.iter().filter(|n| !n.is_folder && inside.contains(&n.id)).count()
}

/// False when the target is the node itself, one of its descendants, a query, or unknown.
pub fn can_move(nodes: &[TreeNode], id: u32, new_parent_id: Option<u32>) -> bool {
    let Some(target_id) = new_parent_id else { return true };
    if target_id == id {
        return false;
    }
    match nodes.iter().find(|n| n.id == target_id) {
        Some(t) if t.is_folder => !descendant_ids(nodes, id).contains(&target_id),
        _ => false,
    }
}

/// Root + all folders depth-first; labels are NBSP-indented (3 per level) for a flat picker.
pub fn folder_options(nodes: &[TreeNode], root_label: &str) -> Vec<FolderOption> {
    fn walk(nodes: &[TreeNode], parent: Option<u32>, depth: usize, out: &mut Vec<FolderOption>) {
        for n in children_of(nodes, parent).into_iter().filter(|n| n.is_folder) {
            out.push(FolderOption { id: Some(n.id), label: format!("{}{}", "\u{a0}".repeat(depth * 3), n.name) });
            walk(nodes, Some(n.id), depth + 1, out);
        }
    }
    let mut out = vec![FolderOption { id: None, label: root_label.to_string() }];
    walk(nodes, None, 0, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(id: u32, parent_id: Option<u32>, name: &str) -> TreeNode {
        TreeNode { id, parent_id, is_folder: true, name: name.into() }
    }
    fn q(id: u32, parent_id: Option<u32>, name: &str) -> TreeNode {
        TreeNode { id, parent_id, is_folder: false, name: name.into() }
    }
    // root: folder B(1), folder a(2), query z(3), query A(4); inside B: folder C(5), query d(6)
    fn nodes() -> Vec<TreeNode> {
        vec![f(1, None, "B"), f(2, None, "a"), q(3, None, "z"), q(4, None, "A"), f(5, Some(1), "C"), q(6, Some(1), "d")]
    }
    fn ids(v: &[&TreeNode]) -> Vec<u32> {
        v.iter().map(|n| n.id).collect()
    }

    #[test]
    fn children_sort_folders_first_then_case_insensitive() {
        assert_eq!(ids(&children_of(&nodes(), None)), [2, 1, 4, 3]);
    }
    #[test]
    fn visible_rows_skip_children_of_collapsed_folders() {
        let n = nodes();
        let rows: Vec<u32> = visible_rows(&n, &HashSet::new()).iter().map(|r| r.node.id).collect();
        assert_eq!(rows, [2, 1, 4, 3]);
    }
    #[test]
    fn visible_rows_include_expanded_children_with_depth() {
        let n = nodes();
        let rows = visible_rows(&n, &HashSet::from([1]));
        assert_eq!(rows.iter().map(|r| r.node.id).collect::<Vec<_>>(), [2, 1, 5, 6, 4, 3]);
        assert_eq!(rows.iter().find(|r| r.node.id == 5).unwrap().depth, 1);
        assert_eq!(rows.iter().find(|r| r.node.id == 1).unwrap().depth, 0);
    }
    #[test]
    fn next_id_is_max_plus_1() {
        assert_eq!(next_id(&nodes()), 7);
        assert_eq!(next_id(&[]), 1);
    }
    #[test]
    fn descendant_ids_collects_nested_children_only() {
        let mut d = descendant_ids(&nodes(), 1);
        d.sort();
        assert_eq!(d, [5, 6]);
        assert!(descendant_ids(&nodes(), 5).is_empty());
    }
    #[test]
    fn query_count_in_counts_only_queries() {
        assert_eq!(query_count_in(&nodes(), 1), 1);
        assert_eq!(query_count_in(&nodes(), 2), 0);
    }
    #[test]
    fn can_move_to_root_and_unrelated_folder() {
        assert!(can_move(&nodes(), 6, None));
        assert!(can_move(&nodes(), 3, Some(5)));
    }
    #[test]
    fn can_move_rejects_self_descendant_query_and_unknown() {
        let n = nodes();
        for t in [1, 5, 3, 99] {
            assert!(!can_move(&n, 1, Some(t)), "{t}");
        }
    }
    #[test]
    fn folder_options_list_root_then_folders_indented() {
        let opts = folder_options(&nodes(), "(root)");
        assert_eq!(opts.iter().map(|o| o.id).collect::<Vec<_>>(), [None, Some(2), Some(1), Some(5)]);
        assert_eq!(opts[0].label, "(root)");
        assert_eq!(opts[3].label.trim_start(), "C");
        assert!(opts[3].label.chars().count() > 1);
    }
}

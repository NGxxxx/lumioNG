//! The saved-query library (port of `stores/queryLibrary.svelte.ts`): one per app, stored by the
//! core in the 0.6.0 files (`saved_queries/manifest.json` + one file per query, migrated from
//! `query_library.json`). A library that failed to load blocks every write so the file stays
//! recoverable. The list operations are pure functions over the node list.

use std::collections::HashSet;

use lumio_core::query_library::QueryNode;
use lumio_domain::query_tree::{can_move, descendant_ids, next_id, visible_rows, TreeNode};

use crate::SavedQueryRow;

pub fn tree_nodes(nodes: &[QueryNode]) -> Vec<TreeNode> {
    nodes
        .iter()
        .map(|n| match n {
            QueryNode::Folder { id, parent_id, name } => TreeNode { id: *id, parent_id: *parent_id, is_folder: true, name: name.clone() },
            QueryNode::Query { id, parent_id, name, .. } => TreeNode { id: *id, parent_id: *parent_id, is_folder: false, name: name.clone() },
        })
        .collect()
}

pub fn node_id(n: &QueryNode) -> u32 {
    match n {
        QueryNode::Folder { id, .. } | QueryNode::Query { id, .. } => *id,
    }
}

pub fn node_name(n: &QueryNode) -> &str {
    match n {
        QueryNode::Folder { name, .. } | QueryNode::Query { name, .. } => name,
    }
}

/// Adds a saved query; returns its id.
pub fn add_query(nodes: &mut Vec<QueryNode>, name: &str, statement: &str, db: Option<String>, parent_id: Option<u32>, now_ms: i64) -> u32 {
    let id = next_id(&tree_nodes(nodes));
    nodes.push(QueryNode::Query { id, parent_id, name: name.into(), statement: statement.into(), db, updated_at: now_ms });
    id
}

pub fn add_folder(nodes: &mut Vec<QueryNode>, name: &str, parent_id: Option<u32>) -> u32 {
    let id = next_id(&tree_nodes(nodes));
    nodes.push(QueryNode::Folder { id, parent_id, name: name.into() });
    id
}

/// Overwrites a saved query's statement and db; false when `id` is no (longer a) query.
pub fn overwrite(nodes: &mut [QueryNode], target: u32, new_statement: &str, new_db: Option<String>, now_ms: i64) -> bool {
    for n in nodes.iter_mut() {
        if let QueryNode::Query { id, statement, db, updated_at, .. } = n {
            if *id == target {
                *statement = new_statement.into();
                *db = new_db;
                *updated_at = now_ms;
                return true;
            }
        }
    }
    false
}

pub fn rename(nodes: &mut [QueryNode], target: u32, new_name: &str) {
    for n in nodes.iter_mut() {
        match n {
            QueryNode::Folder { id, name, .. } | QueryNode::Query { id, name, .. } if *id == target => *name = new_name.into(),
            _ => {}
        }
    }
}

/// Removes a node and (for a folder) everything inside it.
pub fn remove(nodes: &mut Vec<QueryNode>, target: u32) {
    let mut gone: HashSet<u32> = descendant_ids(&tree_nodes(nodes), target).into_iter().collect();
    gone.insert(target);
    nodes.retain(|n| !gone.contains(&node_id(n)));
}

/// Moves a node under `new_parent` (`None` = root) when allowed.
pub fn move_node(nodes: &mut [QueryNode], target: u32, new_parent: Option<u32>) -> bool {
    if !can_move(&tree_nodes(nodes), target, new_parent) {
        return false;
    }
    for n in nodes.iter_mut() {
        match n {
            QueryNode::Folder { id, parent_id, .. } | QueryNode::Query { id, parent_id, .. } if *id == target => {
                if *parent_id == new_parent {
                    return false;
                }
                *parent_id = new_parent;
                return true;
            }
            _ => {}
        }
    }
    false
}

/// The name of saved query `id` (`None` when it is gone: Save falls back to Save as).
pub fn query_name(nodes: &[QueryNode], target: u32) -> Option<String> {
    nodes.iter().find_map(|n| match n {
        QueryNode::Query { id, name, .. } if *id == target => Some(name.clone()),
        _ => None,
    })
}

pub fn rows(nodes: &[QueryNode], expanded: &HashSet<u32>) -> Vec<SavedQueryRow> {
    let tree = tree_nodes(nodes);
    visible_rows(&tree, expanded)
        .into_iter()
        .map(|r| SavedQueryRow {
            id: r.node.id as i32,
            depth: r.depth as i32,
            folder: r.node.is_folder,
            name: r.node.name.as_str().into(),
            expanded: expanded.contains(&r.node.id),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // queryLibrary.test.ts
    #[test]
    fn save_overwrite_rename_move_and_remove() {
        let mut nodes = Vec::new();
        let f = add_folder(&mut nodes, "Reports", None);
        let q = add_query(&mut nodes, "Top", "db.a.find()", Some("shop".into()), Some(f), 1);
        assert_eq!((f, q), (1, 2));
        assert!(overwrite(&mut nodes, q, "db.b.find()", None, 2));
        assert!(!overwrite(&mut nodes, f, "x", None, 3), "a folder is not a query");
        assert!(matches!(&nodes[1], QueryNode::Query { statement, db: None, updated_at: 2, .. } if statement == "db.b.find()"));
        rename(&mut nodes, q, "Top 10");
        assert_eq!(query_name(&nodes, q).as_deref(), Some("Top 10"));
        assert!(move_node(&mut nodes, q, None));
        assert!(!move_node(&mut nodes, q, None), "already there");
        assert!(!move_node(&mut nodes, f, Some(f)), "not into itself");
        assert!(move_node(&mut nodes, q, Some(f)));
        let rows_closed = rows(&nodes, &HashSet::new());
        assert_eq!(rows_closed.len(), 1, "children of a closed folder are hidden");
        let open: HashSet<u32> = [f].into();
        let r = rows(&nodes, &open);
        assert_eq!((r.len(), r[1].depth, r[1].name.as_str()), (2, 1, "Top 10"));
        remove(&mut nodes, f);
        assert!(nodes.is_empty(), "removing a folder removes what is inside");
        assert_eq!(query_name(&nodes, q), None);
    }
}

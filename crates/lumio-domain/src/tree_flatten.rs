//! Flatten documents + an expansion set into the visible rows of the Tree view.
//! Row paths are `#<docIndex>` then dot segments. Port of `treeFlatten.ts`.
use std::collections::HashSet;

use serde_json::Value;

use crate::doc::Doc;
use crate::extjson::{container_kind, ContainerKind};

/// The value a tree row shows: the whole document (depth 0) or one field/element.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RowValue<'a> {
    Doc(&'a Doc),
    Field(&'a Value),
}

/// One visible row. Borrows the documents, so building rows never copies values.
#[derive(Debug, Clone, PartialEq)]
pub struct TreeRow<'a> {
    pub path: String,
    pub key: String,
    pub value: RowValue<'a>,
    pub depth: usize,
    pub doc_index: usize,
    pub expandable: bool,
    /// Children of a plain container; `None` for leaves (ExtJSON wrappers included).
    pub child_count: Option<usize>,
}

/// Children as `(key, value)` pairs for plain containers; `None` for leaves.
fn children_of(value: &Value) -> Option<Vec<(String, &Value)>> {
    match (container_kind(value)?, value) {
        (ContainerKind::Array, Value::Array(a)) => Some(a.iter().enumerate().map(|(i, v)| (i.to_string(), v)).collect()),
        (ContainerKind::Object, Value::Object(o)) => Some(o.iter().map(|(k, v)| (k.clone(), v)).collect()),
        _ => None,
    }
}

fn fields_of(doc: &Doc) -> impl Iterator<Item = (&String, &Value)> {
    doc.iter().filter(|(k, _)| k.as_str() != "_id")
}

#[allow(clippy::too_many_arguments)]
fn push_node<'a>(
    rows: &mut Vec<TreeRow<'a>>,
    open: &HashSet<String>,
    path: String,
    key: String,
    value: &'a Value,
    depth: usize,
    doc_index: usize,
) {
    let children = children_of(value);
    let is_open = children.is_some() && open.contains(&path);
    rows.push(TreeRow {
        path: path.clone(),
        key,
        value: RowValue::Field(value),
        depth,
        doc_index,
        expandable: children.as_ref().is_some_and(|c| !c.is_empty()),
        child_count: children.as_ref().map(Vec::len),
    });
    if let (true, Some(children)) = (is_open, children) {
        for (k, v) in children {
            push_node(rows, open, format!("{path}.{k}"), k, v, depth + 1, doc_index);
        }
    }
}

/// Visible rows: one per document, plus the children of every open path whose ancestors are open.
pub fn flatten_docs<'a>(docs: &'a [Doc], open: &HashSet<String>) -> Vec<TreeRow<'a>> {
    let mut rows = Vec::new();
    for (i, doc) in docs.iter().enumerate() {
        let path = format!("#{i}");
        let is_open = open.contains(&path);
        rows.push(TreeRow {
            path: path.clone(),
            key: String::new(),
            value: RowValue::Doc(doc),
            depth: 0,
            doc_index: i,
            expandable: true,
            child_count: Some(fields_of(doc).count()),
        });
        if is_open {
            for (k, v) in fields_of(doc) {
                push_node(&mut rows, open, format!("{path}.{k}"), k.clone(), v, 1, i);
            }
        }
    }
    rows
}

/// `"#0.address.city"` → `"address.city"`; a doc row (`"#0"`) yields `""`.
pub fn field_path(row_path: &str) -> &str {
    row_path.split_once('.').map_or("", |(_, rest)| rest)
}

fn collect_expandable_paths(value: &Value, path: String, acc: &mut HashSet<String>) {
    let Some(children) = children_of(value) else { return };
    if children.is_empty() {
        return;
    }
    for (k, v) in children {
        collect_expandable_paths(v, format!("{path}.{k}"), acc);
    }
    acc.insert(path);
}

/// Every row path needed in `open` to fully expand one document ("Expand full depth").
pub fn full_depth_paths(doc: &Doc, doc_index: usize) -> HashSet<String> {
    let path = format!("#{doc_index}");
    let mut acc = HashSet::new();
    for (k, v) in fields_of(doc) {
        collect_expandable_paths(v, format!("{path}.{k}"), &mut acc);
    }
    acc.insert(path);
    acc
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn docs() -> Vec<Doc> {
        [
            json!({
                "_id": {"$oid": "aabbcc"},
                "name": "Ada",
                "address": {"city": "Hanoi", "geo": {"lat": 21, "lng": 105}},
                "tags": ["a", "b"],
                "empty": {},
            }),
            json!({"_id": {"$oid": "ddeeff"}, "n": {"$numberInt": "5"}}),
        ]
        .into_iter()
        .map(|v| v.as_object().unwrap().clone())
        .collect()
    }

    fn set(paths: &[&str]) -> HashSet<String> {
        paths.iter().map(|s| s.to_string()).collect()
    }

    fn paths(rows: &[TreeRow]) -> Vec<String> {
        rows.iter().map(|r| r.path.clone()).collect()
    }

    fn find<'r, 'a>(rows: &'r [TreeRow<'a>], p: &str) -> &'r TreeRow<'a> {
        rows.iter().find(|r| r.path == p).unwrap()
    }

    #[test]
    fn collapsed_default_one_row_per_doc() {
        let d = docs();
        let rows = flatten_docs(&d, &set(&[]));
        assert_eq!(paths(&rows), ["#0", "#1"]);
        assert_eq!(rows[0].depth, 0);
        assert_eq!(rows[0].doc_index, 0);
        assert!(rows[0].expandable);
        assert_eq!(rows[0].child_count, Some(4)); // _id excluded
    }

    #[test]
    fn expanding_doc_emits_top_level_fields() {
        let d = docs();
        let rows = flatten_docs(&d, &set(&["#0"]));
        assert_eq!(paths(&rows), ["#0", "#0.name", "#0.address", "#0.tags", "#0.empty", "#1"]);
        let a = &rows[2];
        assert_eq!(a.key, "address");
        assert_eq!(a.depth, 1);
        assert_eq!(a.doc_index, 0);
        assert!(a.expandable);
        assert_eq!(a.child_count, Some(2));
    }

    #[test]
    fn nested_expansion_is_depth_first() {
        let d = docs();
        let rows = flatten_docs(&d, &set(&["#0", "#0.address", "#0.address.geo", "#0.tags"]));
        assert_eq!(
            paths(&rows),
            [
                "#0",
                "#0.name",
                "#0.address",
                "#0.address.city",
                "#0.address.geo",
                "#0.address.geo.lat",
                "#0.address.geo.lng",
                "#0.tags",
                "#0.tags.0",
                "#0.tags.1",
                "#0.empty",
                "#1"
            ]
        );
        let tag0 = find(&rows, "#0.tags.0");
        assert_eq!(tag0.key, "0");
        assert_eq!(tag0.depth, 2);
        assert_eq!(tag0.value, RowValue::Field(&json!("a")));
    }

    #[test]
    fn open_paths_under_collapsed_ancestors_emit_nothing() {
        let d = docs();
        assert_eq!(paths(&flatten_docs(&d, &set(&["#0.address"]))), ["#0", "#1"]);
    }

    #[test]
    fn wrappers_are_leaves_and_empty_containers_not_expandable() {
        let d = docs();
        let rows = flatten_docs(&d, &set(&["#0", "#1"]));
        let n = find(&rows, "#1.n");
        assert!(!n.expandable);
        assert_eq!(n.child_count, None);
        let e = find(&rows, "#0.empty");
        assert!(!e.expandable);
        assert_eq!(e.child_count, Some(0));
    }

    #[test]
    fn string_leaves_report_no_child_count() {
        let d = docs();
        let rows = flatten_docs(&d, &set(&["#0"]));
        let name = find(&rows, "#0.name");
        assert!(!name.expandable);
        assert_eq!(name.child_count, None);
    }

    #[test]
    fn full_depth_collects_every_container() {
        let d = docs();
        // "#0.empty" is excluded: no children, so not expandable.
        assert_eq!(full_depth_paths(&d[0], 0), set(&["#0", "#0.address", "#0.address.geo", "#0.tags"]));
    }

    #[test]
    fn full_depth_paths_show_every_leaf() {
        let d = docs();
        let rows = flatten_docs(&d, &full_depth_paths(&d[0], 0));
        assert_eq!(
            paths(&rows),
            [
                "#0",
                "#0.name",
                "#0.address",
                "#0.address.city",
                "#0.address.geo",
                "#0.address.geo.lat",
                "#0.address.geo.lng",
                "#0.tags",
                "#0.tags.0",
                "#0.tags.1",
                "#0.empty",
                "#1"
            ]
        );
    }

    #[test]
    fn full_depth_without_containers_is_doc_row_only() {
        let d = docs();
        assert_eq!(full_depth_paths(&d[1], 1), set(&["#1"]));
    }

    #[test]
    fn field_path_strips_doc_prefix() {
        assert_eq!(field_path("#0.address.city"), "address.city");
        assert_eq!(field_path("#12.tags.3"), "tags.3");
    }
    #[test]
    fn field_path_of_doc_row_is_empty() {
        assert_eq!(field_path("#0"), "");
    }
}

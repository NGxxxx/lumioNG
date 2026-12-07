//! Flattens one editable document into virtualized tree rows, plus immutable path-based
//! mutation. Port of `editTree.ts`.
use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::doc::Doc;
use crate::extjson::{container_kind, ContainerKind};

/// Path segment: an object key or an array index.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PathSegment {
    Key(String),
    Index(usize),
}

impl From<&str> for PathSegment {
    fn from(s: &str) -> Self {
        PathSegment::Key(s.to_string())
    }
}

impl From<usize> for PathSegment {
    fn from(i: usize) -> Self {
        PathSegment::Index(i)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldRow<'a> {
    /// Dot-joined, display-only unique id (row key, `open`/error-path set member).
    pub path: String,
    /// Key path from the document root — the authoritative address for get/set/remove/insert.
    pub segments: Vec<PathSegment>,
    pub key: String,
    pub value: &'a Value,
    pub depth: usize,
    pub locked: bool,
    pub removable: bool,
    pub expandable: bool,
    pub child_count: Option<usize>,
}

/// Synthetic trailing "add field"/"add item" row for an open container (or the root).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdderRow {
    pub path: String,
    /// Segments of the CONTAINER to insert into (empty = the root document).
    pub segments: Vec<PathSegment>,
    pub depth: usize,
    pub is_array: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EditRow<'a> {
    Field(FieldRow<'a>),
    Adder(AdderRow),
}

/// Child count and array-ness of a plain container, without materializing entries.
fn child_count_of(value: &Value) -> Option<(usize, bool)> {
    match (container_kind(value)?, value) {
        (ContainerKind::Array, Value::Array(a)) => Some((a.len(), true)),
        (ContainerKind::Object, Value::Object(o)) => Some((o.len(), false)),
        _ => None,
    }
}

/// Children as `(key, segment, value)` for plain containers; empty for leaves.
fn children_of(value: &Value) -> Vec<(String, PathSegment, &Value)> {
    match (container_kind(value), value) {
        (Some(ContainerKind::Array), Value::Array(a)) => {
            a.iter().enumerate().map(|(i, v)| (i.to_string(), PathSegment::Index(i), v)).collect()
        }
        (Some(ContainerKind::Object), Value::Object(o)) => {
            o.iter().map(|(k, v)| (k.clone(), PathSegment::Key(k.clone()), v)).collect()
        }
        _ => Vec::new(),
    }
}

struct Walk<'o> {
    open: &'o HashSet<String>,
}

impl Walk<'_> {
    #[allow(clippy::too_many_arguments)]
    fn walk<'a>(
        &self,
        rows: &mut Vec<EditRow<'a>>,
        value: &'a Value,
        segments: Vec<PathSegment>,
        path: String,
        depth: usize,
        key: String,
        locked: bool,
    ) {
        let info = child_count_of(value);
        let is_open = info.is_some() && self.open.contains(&path);
        rows.push(EditRow::Field(FieldRow {
            path: path.clone(),
            segments: segments.clone(),
            key,
            value,
            depth,
            locked,
            removable: !locked,
            expandable: info.is_some_and(|(n, _)| n > 0),
            child_count: info.map(|(n, _)| n),
        }));
        let Some((_, is_array)) = info.filter(|_| is_open) else { return };
        for (k, seg, v) in children_of(value) {
            let mut child_segs = segments.clone();
            child_segs.push(seg);
            self.walk(rows, v, child_segs, format!("{path}.{k}"), depth + 1, k, false);
        }
        if !locked {
            rows.push(EditRow::Adder(AdderRow { path: format!("{path}.__add"), segments, depth: depth + 1, is_array }));
        }
    }
}

/// The document's own fields (depth 0) plus whatever is open beneath, ending with a root adder
/// row; `locked_keys` applies only at depth 0.
pub fn flatten_editable_doc<'a, S: AsRef<str>>(
    root: &'a Doc,
    open: &HashSet<String>,
    locked_keys: &[S],
) -> Vec<EditRow<'a>> {
    let w = Walk { open };
    let mut rows = Vec::new();
    for (key, value) in root {
        let locked = locked_keys.iter().any(|k| k.as_ref() == key);
        w.walk(&mut rows, value, vec![PathSegment::Key(key.clone())], key.clone(), 0, key.clone(), locked);
    }
    rows.push(EditRow::Adder(AdderRow { path: "__add".into(), segments: vec![], depth: 0, is_array: false }));
    rows
}

fn collect_expandable_paths(value: &Value, path: String, acc: &mut HashSet<String>) {
    if !child_count_of(value).is_some_and(|(n, _)| n > 0) {
        return;
    }
    for (k, _, v) in children_of(value) {
        collect_expandable_paths(v, format!("{path}.{k}"), acc);
    }
    acc.insert(path);
}

/// Every row path needed in `open` to fully expand the document ("Expand all").
pub fn all_expandable_paths(root: &Doc) -> HashSet<String> {
    let mut acc = HashSet::new();
    for (k, v) in root {
        collect_expandable_paths(v, k.clone(), &mut acc);
    }
    acc
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldMatch {
    pub path: String,
    pub segments: Vec<PathSegment>,
    pub key: String,
}

fn collect_field_matches(
    value: &Value,
    segments: Vec<PathSegment>,
    path: String,
    key: &str,
    query: &str,
    acc: &mut Vec<FieldMatch>,
) {
    if key.to_lowercase().contains(query) {
        acc.push(FieldMatch { path: path.clone(), segments: segments.clone(), key: key.to_string() });
    }
    for (k, seg, v) in children_of(value) {
        let mut child_segs = segments.clone();
        child_segs.push(seg);
        collect_field_matches(v, child_segs, format!("{path}.{k}"), &k, query, acc);
    }
}

/// Every field at any depth whose key contains `query` (case-insensitive). One full pass — run
/// once per (debounced) search, not per keystroke.
pub fn find_field_matches(root: &Doc, query: &str) -> Vec<FieldMatch> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut acc = Vec::new();
    for (k, v) in root {
        collect_field_matches(v, vec![PathSegment::Key(k.clone())], k.clone(), k, &q, &mut acc);
    }
    acc
}

/// Ancestor paths of `path` (excluding itself) — add these to `open` to reveal it.
pub fn ancestor_paths_of(path: &str) -> Vec<String> {
    let parts: Vec<&str> = path.split('.').collect();
    (1..parts.len()).map(|i| parts[..i].join(".")).collect()
}

fn step<'a>(cur: &'a Value, seg: &PathSegment) -> Option<&'a Value> {
    match (cur, seg) {
        (Value::Object(o), PathSegment::Key(k)) => o.get(k),
        (Value::Object(o), PathSegment::Index(i)) => o.get(&i.to_string()),
        (Value::Array(a), PathSegment::Index(i)) => a.get(*i),
        (Value::Array(a), PathSegment::Key(k)) => {
            let i: usize = k.parse().ok()?;
            (i.to_string() == *k).then(|| a.get(i)).flatten()
        }
        _ => None,
    }
}

/// Value at a segment path (`None` if any intermediate is missing or a scalar).
pub fn get_at_path<'a>(root: &'a Value, segments: &[PathSegment]) -> Option<&'a Value> {
    segments.iter().try_fold(root, step)
}

/// Keys of the object at `segments` (empty for a missing/non-object value or an array).
pub fn existing_keys_at(root: &Value, segments: &[PathSegment]) -> Vec<String> {
    match get_at_path(root, segments) {
        Some(Value::Object(o)) => o.keys().cloned().collect(),
        _ => Vec::new(),
    }
}

/// Immutably rebuild `root` along `segments`, applying `at_target` to the node at that path.
/// ASSUMPTION: where JS would throw (an index into a non-array) the node is left unchanged; a key
/// into a non-object starts from an empty object (JS `{...undefined}`).
fn rebuild_along(root: Option<&Value>, segments: &[PathSegment], at_target: &dyn Fn(Option<&Value>) -> Value) -> Value {
    let Some((seg, rest)) = segments.split_first() else { return at_target(root) };
    match seg {
        PathSegment::Index(i) => {
            let Some(Value::Array(a)) = root else { return root.cloned().unwrap_or(Value::Null) };
            let mut arr = a.clone();
            let next = rebuild_along(arr.get(*i), rest, at_target);
            if *i < arr.len() {
                arr[*i] = next;
            } else {
                // JS leaves holes, which serialize as null.
                arr.resize(*i, Value::Null);
                arr.push(next);
            }
            Value::Array(arr)
        }
        PathSegment::Key(k) => {
            let mut obj = match root {
                Some(Value::Object(o)) => o.clone(),
                _ => Map::new(),
            };
            let next = rebuild_along(obj.get(k), rest, at_target);
            obj.insert(k.clone(), next);
            Value::Object(obj)
        }
    }
}

/// Immutably replace the value at `segments` (empty = replace the whole root).
pub fn set_at_path(root: &Value, segments: &[PathSegment], value: Value) -> Value {
    rebuild_along(Some(root), segments, &|_| value.clone())
}

/// Immutably remove the key/index addressed by `segments` (no-op when empty).
pub fn remove_at_path(root: &Value, segments: &[PathSegment]) -> Value {
    let Some((last, parent)) = segments.split_last() else { return root.clone() };
    rebuild_along(Some(root), parent, &|node| match (node, last) {
        (Some(Value::Array(a)), PathSegment::Index(i)) => {
            let mut arr = a.clone();
            if *i < arr.len() {
                arr.remove(*i);
            }
            Value::Array(arr)
        }
        (Some(Value::Object(o)), PathSegment::Key(k)) => {
            let mut obj = o.clone();
            obj.shift_remove(k);
            Value::Object(obj)
        }
        (Some(Value::Object(o)), PathSegment::Index(i)) => {
            let mut obj = o.clone();
            obj.shift_remove(&i.to_string());
            Value::Object(obj)
        }
        (n, _) => n.cloned().unwrap_or(Value::Null),
    })
}

/// Immutably insert into the container at `segments` (empty = root): a keyed field for an object
/// (`key: Some`) or an appended item for an array (`key: None`).
pub fn insert_at_path(root: &Value, segments: &[PathSegment], key: Option<&str>, value: Value) -> Value {
    rebuild_along(Some(root), segments, &|node| match (key, node) {
        (None, Some(Value::Array(a))) => {
            let mut arr = a.clone();
            arr.push(value.clone());
            Value::Array(arr)
        }
        // ASSUMPTION: appending to a non-array throws in JS; leave the node unchanged.
        (None, n) => n.cloned().unwrap_or(Value::Null),
        (Some(k), n) => {
            let mut obj = match n {
                Some(Value::Object(o)) => o.clone(),
                _ => Map::new(),
            };
            obj.insert(k.to_string(), value.clone());
            Value::Object(obj)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc(v: Value) -> Doc {
        v.as_object().unwrap().clone()
    }
    fn sample() -> Doc {
        doc(json!({"_id": {"$oid": "507f1f77bcf86cd799439011"}, "name": "Ann", "address": {"city": "Hue", "zip": "1000"}, "tags": ["a", "b"]}))
    }
    fn set(v: &[&str]) -> HashSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }
    fn field_paths(rows: &[EditRow]) -> Vec<String> {
        rows.iter()
            .filter_map(|r| match r {
                EditRow::Field(f) => Some(f.path.clone()),
                EditRow::Adder(_) => None,
            })
            .collect()
    }
    fn field<'r, 'a>(rows: &'r [EditRow<'a>], path: &str) -> &'r FieldRow<'a> {
        rows.iter()
            .find_map(|r| match r {
                EditRow::Field(f) if f.path == path => Some(f),
                _ => None,
            })
            .unwrap()
    }
    fn adder<'r>(rows: &'r [EditRow], path: &str) -> Option<&'r AdderRow> {
        rows.iter().find_map(|r| match r {
            EditRow::Adder(a) if a.path == path => Some(a),
            _ => None,
        })
    }
    fn segs(v: &[PathSegment]) -> Vec<PathSegment> {
        v.to_vec()
    }
    fn k(s: &str) -> PathSegment {
        PathSegment::Key(s.into())
    }
    fn i(n: usize) -> PathSegment {
        PathSegment::Index(n)
    }
    fn m(path: &str, segments: Vec<PathSegment>, key: &str) -> FieldMatch {
        FieldMatch { path: path.into(), segments, key: key.into() }
    }

    // flattenEditableDoc
    #[test]
    fn depth0_rows_collapsed_with_root_adder() {
        let d = sample();
        let rows = flatten_editable_doc(&d, &set(&[]), &["_id"]);
        assert_eq!(field_paths(&rows), ["_id", "name", "address", "tags"]);
        assert_eq!(
            rows.last(),
            Some(&EditRow::Adder(AdderRow { path: "__add".into(), segments: vec![], depth: 0, is_array: false }))
        );
    }
    #[test]
    fn id_locked_others_removable() {
        let d = sample();
        let rows = flatten_editable_doc(&d, &set(&[]), &["_id"]);
        let id = field(&rows, "_id");
        assert!(id.locked && !id.removable);
        let name = field(&rows, "name");
        assert!(!name.locked && name.removable);
    }
    #[test]
    fn open_container_expands_with_adder() {
        let d = sample();
        let rows = flatten_editable_doc(&d, &set(&["address"]), &["_id"]);
        let paths = field_paths(&rows);
        assert!(paths.contains(&"address.city".into()));
        assert!(paths.contains(&"address.zip".into()));
        assert!(!paths.contains(&"tags.0".into()));
        assert!(!adder(&rows, "address.__add").unwrap().is_array);
    }
    #[test]
    fn array_items_numeric_segments_and_array_adder() {
        let d = sample();
        let rows = flatten_editable_doc(&d, &set(&["tags"]), &["_id"]);
        let item0 = field(&rows, "tags.0");
        assert_eq!(item0.segments, [k("tags"), i(0)]);
        assert_eq!(item0.key, "0");
        let a = adder(&rows, "tags.__add").unwrap();
        assert!(a.is_array);
        assert_eq!(a.segments, [k("tags")]);
    }
    #[test]
    fn nested_containers_default_closed() {
        let d = doc(json!({"a": {"b": {"c": {"d": 1}}}}));
        let paths = field_paths(&flatten_editable_doc(&d, &set(&["a"]), &[] as &[&str]));
        assert!(paths.contains(&"a.b".into()));
        assert!(!paths.contains(&"a.b.c".into()));
    }
    #[test]
    fn locked_field_has_no_adder() {
        let d = doc(json!({"_id": {"x": 1}}));
        assert!(adder(&flatten_editable_doc(&d, &set(&["_id"]), &["_id"]), "_id.__add").is_none());
    }

    // allExpandablePaths
    #[test]
    fn expandable_every_container() {
        assert_eq!(all_expandable_paths(&sample()), set(&["address", "tags"]));
    }
    #[test]
    fn expandable_recurses() {
        assert_eq!(all_expandable_paths(&doc(json!({"a": {"b": {"c": {"d": 1}}}}))), set(&["a", "a.b", "a.b.c"]));
    }
    #[test]
    fn expandable_skips_empty() {
        assert!(all_expandable_paths(&doc(json!({"empty": {}, "emptyArr": []}))).is_empty());
    }
    #[test]
    fn expandable_flat_doc() {
        assert!(all_expandable_paths(&doc(json!({"a": 1, "b": "x"}))).is_empty());
    }

    // findFieldMatches
    #[test]
    fn find_depth0_exact() {
        assert_eq!(find_field_matches(&sample(), "name"), [m("name", vec![k("name")], "name")]);
    }
    #[test]
    fn find_nested_case_insensitive() {
        assert_eq!(find_field_matches(&sample(), "CIT"), [m("address.city", vec![k("address"), k("city")], "city")]);
    }
    #[test]
    fn find_every_depth() {
        let d = doc(json!({"a": {"name": 1}, "name": 2, "other": {"nested": {"name": 3}}}));
        let paths: Vec<String> = find_field_matches(&d, "name").into_iter().map(|x| x.path).collect();
        assert_eq!(paths, ["a.name", "name", "other.nested.name"]);
    }
    #[test]
    fn find_blank_query() {
        assert!(find_field_matches(&sample(), "").is_empty());
        assert!(find_field_matches(&sample(), "   ").is_empty());
    }
    #[test]
    fn find_nothing() {
        assert!(find_field_matches(&sample(), "nope").is_empty());
    }
    #[test]
    fn find_array_items_numeric_segment() {
        let d = doc(json!({"tags": ["a", "b"]}));
        assert_eq!(find_field_matches(&d, "tags"), [m("tags", vec![k("tags")], "tags")]);
        assert_eq!(find_field_matches(&d, "0"), [m("tags.0", vec![k("tags"), i(0)], "0")]);
    }

    // ancestorPathsOf
    #[test]
    fn ancestors_of_dotted() {
        assert_eq!(ancestor_paths_of("a.b.c"), ["a", "a.b"]);
    }
    #[test]
    fn ancestors_of_depth0() {
        assert!(ancestor_paths_of("name").is_empty());
    }

    // getAtPath / existingKeysAt
    fn nav_doc() -> Value {
        json!({"address": {"city": "Hue"}, "tags": ["a", "b"]})
    }
    #[test]
    fn get_nested_values() {
        assert_eq!(get_at_path(&nav_doc(), &[k("address"), k("city")]), Some(&json!("Hue")));
        assert_eq!(get_at_path(&nav_doc(), &[k("tags"), i(1)]), Some(&json!("b")));
    }
    #[test]
    fn get_through_missing_or_scalar() {
        assert_eq!(get_at_path(&nav_doc(), &[k("missing"), k("x")]), None);
        assert_eq!(get_at_path(&nav_doc(), &[k("address"), k("city"), k("x")]), None);
    }
    #[test]
    fn existing_keys() {
        assert_eq!(existing_keys_at(&nav_doc(), &[k("address")]), ["city"]);
        assert!(existing_keys_at(&nav_doc(), &[k("tags")]).is_empty());
        assert!(existing_keys_at(&nav_doc(), &[k("nope")]).is_empty());
    }

    // setAtPath
    #[test]
    fn set_replaces_root() {
        assert_eq!(set_at_path(&json!({"a": 1}), &[], json!({"b": 2})), json!({"b": 2}));
    }
    #[test]
    fn set_nested_keeps_siblings() {
        let d = json!({"address": {"city": "Hue", "zip": "1000"}, "name": "x"});
        assert_eq!(
            set_at_path(&d, &[k("address"), k("city")], json!("Hanoi")),
            json!({"address": {"city": "Hanoi", "zip": "1000"}, "name": "x"})
        );
    }
    #[test]
    fn set_array_element() {
        assert_eq!(set_at_path(&json!({"tags": ["a", "b"]}), &segs(&[k("tags"), i(1)]), json!("z")), json!({"tags": ["a", "z"]}));
    }
    /// Rust borrows forbid mutating `root`; checked anyway for parity.
    #[test]
    fn set_does_not_mutate() {
        let d = json!({"address": {"city": "Hue"}});
        let next = set_at_path(&d, &[k("address"), k("city")], json!("Hanoi"));
        assert_eq!(d, json!({"address": {"city": "Hue"}}));
        assert_ne!(next, d);
    }

    // removeAtPath
    #[test]
    fn remove_top_level_key() {
        assert_eq!(remove_at_path(&json!({"a": 1, "b": 2}), &[k("a")]), json!({"b": 2}));
    }
    #[test]
    fn remove_nested_key() {
        assert_eq!(remove_at_path(&json!({"x": {"a": 1, "b": 2}}), &[k("x"), k("a")]), json!({"x": {"b": 2}}));
    }
    #[test]
    fn remove_array_element_shifts() {
        assert_eq!(remove_at_path(&json!({"tags": ["a", "b", "c"]}), &[k("tags"), i(1)]), json!({"tags": ["a", "c"]}));
    }

    // insertAtPath
    #[test]
    fn insert_root_field() {
        assert_eq!(insert_at_path(&json!({"a": 1}), &[], Some("b"), json!(2)), json!({"a": 1, "b": 2}));
    }
    #[test]
    fn insert_nested_field() {
        assert_eq!(insert_at_path(&json!({"x": {"a": 1}}), &[k("x")], Some("b"), json!(2)), json!({"x": {"a": 1, "b": 2}}));
    }
    #[test]
    fn insert_appends_to_array() {
        assert_eq!(insert_at_path(&json!({"tags": ["a"]}), &[k("tags")], None, json!("b")), json!({"tags": ["a", "b"]}));
    }
}

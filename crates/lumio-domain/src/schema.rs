//! Infer schema (types, presence) from a document sample and merge it with display columns.
//! Port of `schema.ts`.
use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use crate::doc::Doc;
use crate::extjson::{bson_type_of, container_kind, BsonType, ContainerKind};

/// One path segment step: object key, or a canonical array index (`"1"`, not `"01"`).
fn step<'a>(cur: &'a Value, seg: &str) -> Option<&'a Value> {
    match cur {
        Value::Object(o) => o.get(seg),
        Value::Array(a) => {
            let i: usize = seg.parse().ok()?;
            if i.to_string() != seg {
                return None;
            }
            a.get(i)
        }
        _ => None,
    }
}

/// Value at pre-split path segments; `None` on a scalar/missing key mid-path or empty `segments`.
pub fn get_by_segments<'a, S: AsRef<str>>(doc: &'a Doc, segments: &[S]) -> Option<&'a Value> {
    let (first, rest) = segments.split_first()?;
    let mut cur = doc.get(first.as_ref())?;
    for seg in rest {
        cur = step(cur, seg.as_ref())?;
    }
    Some(cur)
}

/// Value at a dot-path; `None` when a scalar or missing key is hit mid-path.
pub fn get_by_path<'a>(doc: &'a Doc, path: &str) -> Option<&'a Value> {
    let segs: Vec<&str> = path.split('.').collect();
    get_by_segments(doc, &segs)
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldSchema {
    pub path: String,
    pub ty: BsonType,
    pub mixed: bool,
    pub presence: f64,
    /// Every type seen, most frequent first — only set when `mixed`.
    pub types: Option<Vec<BsonType>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CollectionSchema {
    pub sample_size: usize,
    pub fields: Vec<FieldSchema>,
}

/// Display column. Metadata is set only for schema-inferred columns; row-derived columns have `None`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ColumnField {
    pub path: String,
    pub ty: Option<BsonType>,
    pub mixed: Option<bool>,
    pub presence: Option<f64>,
}

impl ColumnField {
    /// A column with no metadata.
    pub fn new(path: impl Into<String>) -> Self {
        ColumnField { path: path.into(), ..Default::default() }
    }
}

/// Non-empty plain object (not an ExtJSON wrapper) — recurse into children.
fn as_container(v: &Value) -> Option<&Map<String, Value>> {
    match (container_kind(v), v) {
        (Some(ContainerKind::Object), Value::Object(o)) if !o.is_empty() => Some(o),
        _ => None,
    }
}

/// Call `cb(path, value)` for every leaf dot-path in a document, depth-first.
fn walk_leaves(doc: &Doc, cb: &mut dyn FnMut(&str, &Value)) {
    fn recurse(obj: &Map<String, Value>, prefix: &str, cb: &mut dyn FnMut(&str, &Value)) {
        for (k, v) in obj {
            let path = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
            match as_container(v) {
                Some(o) => recurse(o, &path, cb),
                None => cb(&path, v),
            }
        }
    }
    recurse(doc, "", cb);
}

fn id_first(mut paths: Vec<String>) -> Vec<String> {
    if let Some(i) = paths.iter().position(|p| p == "_id") {
        let id = paths.remove(i);
        paths.insert(0, id);
    }
    paths
}

/// All leaf dot-paths across `docs`, in discovery order, `_id` first.
pub fn flatten_paths(docs: &[Doc]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut order = Vec::new();
    for d in docs {
        walk_leaves(d, &mut |path, _| {
            if !seen.contains(path) {
                seen.insert(path.to_string());
                order.push(path.to_string());
            }
        });
    }
    id_first(order)
}

/// Keep only top-level field names (no `.`), minus `exclude` (e.g. `"_id"` for a NEW field name).
pub fn top_level_field_names<S: AsRef<str>>(paths: &[String], exclude: &[S]) -> Vec<String> {
    paths
        .iter()
        .filter(|p| !p.contains('.') && !exclude.iter().any(|e| e.as_ref() == p.as_str()))
        .cloned()
        .collect()
}

/// Dominant type, mixed flag and presence ratio per leaf dot-path of a sample.
pub fn infer_schema(docs: &[Doc]) -> CollectionSchema {
    let mut order: Vec<String> = Vec::new();
    // Per path: types in first-seen order with counts (ties resolve to the first seen, like JS Map).
    let mut tally: HashMap<String, Vec<(BsonType, usize)>> = HashMap::new();
    let mut present: HashMap<String, usize> = HashMap::new();
    for d in docs {
        walk_leaves(d, &mut |path, value| {
            let m = tally.entry(path.to_string()).or_insert_with(|| {
                order.push(path.to_string());
                Vec::new()
            });
            let t = bson_type_of(value);
            match m.iter_mut().find(|(x, _)| *x == t) {
                Some((_, c)) => *c += 1,
                None => m.push((t, 1)),
            }
            *present.entry(path.to_string()).or_default() += 1;
        });
    }
    let sample_size = docs.len();
    let fields = id_first(order)
        .into_iter()
        .map(|path| {
            let m = &tally[&path];
            let mut ty = BsonType::Unknown;
            let mut max = 0;
            for &(t, c) in m {
                if c > max {
                    max = c;
                    ty = t;
                }
            }
            let mixed = m.len() > 1;
            let types = mixed.then(|| {
                let mut sorted = m.clone();
                sorted.sort_by_key(|&(_, c)| std::cmp::Reverse(c)); // stable, like JS sort
                sorted.into_iter().map(|(t, _)| t).collect()
            });
            let presence =
                if sample_size == 0 { 0.0 } else { present.get(&path).copied().unwrap_or(0) as f64 / sample_size as f64 };
            FieldSchema { path, ty, mixed, presence, types }
        })
        .collect();
    CollectionSchema { sample_size, fields }
}

/// Display columns = schema fields (with metadata) plus extra paths found only in `docs` (no metadata).
pub fn merge_columns(schema: Option<&CollectionSchema>, docs: &[Doc]) -> Vec<ColumnField> {
    let mut base: Vec<ColumnField> = schema
        .map(|s| {
            s.fields
                .iter()
                .map(|f| ColumnField {
                    path: f.path.clone(),
                    ty: Some(f.ty),
                    mixed: Some(f.mixed),
                    presence: Some(f.presence),
                })
                .collect()
        })
        .unwrap_or_default();
    let known: HashSet<String> = base.iter().map(|c| c.path.clone()).collect();
    base.extend(flatten_paths(docs).into_iter().filter(|p| !known.contains(p)).map(ColumnField::new));
    base
}

/// Collapse columns deeper than `max_depth` into their prefix (type object); `None` = unlimited.
/// Dedupes, keeping first-seen order and the first column's metadata.
pub fn limit_columns_to_depth(cols: &[ColumnField], max_depth: Option<usize>) -> Vec<ColumnField> {
    let Some(max_depth) = max_depth else { return cols.to_vec() };
    let mut out: Vec<ColumnField> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for c in cols {
        let segs: Vec<&str> = c.path.split('.').collect();
        if segs.len() <= max_depth {
            if seen.insert(c.path.clone()) {
                out.push(c.clone());
            }
        } else {
            let prefix = segs[..max_depth].join(".");
            if seen.insert(prefix.clone()) {
                out.push(ColumnField { path: prefix, ty: Some(BsonType::Object), ..Default::default() });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc(v: Value) -> Doc {
        v.as_object().unwrap().clone()
    }
    fn docs(vs: Vec<Value>) -> Vec<Doc> {
        vs.into_iter().map(doc).collect()
    }
    fn col(path: &str, ty: Option<BsonType>) -> ColumnField {
        ColumnField { path: path.into(), ty, ..Default::default() }
    }

    // getByPath
    #[test]
    fn get_top_level() {
        assert_eq!(get_by_path(&doc(json!({"name": "a"})), "name"), Some(&json!("a")));
    }
    #[test]
    fn get_nested() {
        assert_eq!(get_by_path(&doc(json!({"address": {"city": "HCM"}})), "address.city"), Some(&json!("HCM")));
    }
    #[test]
    fn get_missing() {
        assert_eq!(get_by_path(&doc(json!({"address": {"city": "HCM"}})), "address.zip"), None);
        assert_eq!(get_by_path(&doc(json!({"x": 1})), "y"), None);
    }
    #[test]
    fn get_scalar_mid_path() {
        assert_eq!(get_by_path(&doc(json!({"a": 5})), "a.b"), None);
        assert_eq!(get_by_path(&doc(json!({"a": [1, 2]})), "a.b"), None);
    }
    #[test]
    fn get_array_index() {
        assert_eq!(get_by_path(&doc(json!({"tags": ["a", "b"]})), "tags.1"), Some(&json!("b")));
        assert_eq!(get_by_path(&doc(json!({"a": [{"b": 1}]})), "a.0.b"), Some(&json!(1)));
    }

    // getBySegments
    #[test]
    fn segments_nested() {
        assert_eq!(get_by_segments(&doc(json!({"address": {"city": "HCM"}})), &["address", "city"]), Some(&json!("HCM")));
    }
    #[test]
    fn segments_missing_and_scalar() {
        assert_eq!(get_by_segments(&doc(json!({"address": {"city": "HCM"}})), &["address", "zip"]), None);
        assert_eq!(get_by_segments(&doc(json!({"a": 5})), &["a", "b"]), None);
        assert_eq!(get_by_segments(&doc(json!({"a": [1, 2]})), &["a", "b"]), None);
    }

    // flattenPaths
    #[test]
    fn flatten_id_first() {
        assert_eq!(flatten_paths(&docs(vec![json!({"name": "a", "_id": {"$oid": "1"}})])), ["_id", "name"]);
    }
    #[test]
    fn flatten_nested_to_dot_paths() {
        let d = docs(vec![json!({"_id": {"$oid": "1"}, "address": {"city": "HCM", "zip": "70000"}})]);
        assert_eq!(flatten_paths(&d), ["_id", "address.city", "address.zip"]);
    }
    #[test]
    fn flatten_array_is_leaf() {
        let d = docs(vec![json!({"_id": {"$oid": "1"}, "tags": ["x", "y"], "items": [{"a": 1}]})]);
        assert_eq!(flatten_paths(&d), ["_id", "tags", "items"]);
    }
    #[test]
    fn flatten_empty_object_is_leaf() {
        assert_eq!(flatten_paths(&docs(vec![json!({"meta": {}})])), ["meta"]);
    }
    #[test]
    fn flatten_merges_in_discovery_order() {
        let d = docs(vec![json!({"_id": {"$oid": "1"}, "a": 1}), json!({"_id": {"$oid": "2"}, "b": 2})]);
        assert_eq!(flatten_paths(&d), ["_id", "a", "b"]);
    }

    // inferSchema
    #[test]
    fn infer_dominant_type_and_presence() {
        let s = infer_schema(&docs(vec![
            json!({"_id": {"$oid": "1"}, "name": "a", "age": {"$numberInt": "1"}}),
            json!({"_id": {"$oid": "2"}, "name": "b"}),
        ]));
        assert_eq!(s.sample_size, 2);
        let name = s.fields.iter().find(|f| f.path == "name").unwrap();
        assert_eq!((name.ty, name.mixed, name.presence), (BsonType::String, false, 1.0));
        let age = s.fields.iter().find(|f| f.path == "age").unwrap();
        assert_eq!((age.ty, age.presence), (BsonType::Int, 0.5));
    }
    #[test]
    fn infer_id_first() {
        let s = infer_schema(&docs(vec![json!({"a": 1, "_id": {"$oid": "1"}})]));
        assert_eq!(s.fields[0].path, "_id");
    }
    #[test]
    fn infer_mixed() {
        let s = infer_schema(&docs(vec![json!({"x": "s"}), json!({"x": {"$numberInt": "1"}}), json!({"x": "t"})]));
        let x = s.fields.iter().find(|f| f.path == "x").unwrap();
        assert_eq!((x.ty, x.mixed), (BsonType::String, true));
        assert_eq!(x.types, Some(vec![BsonType::String, BsonType::Int]));
    }
    #[test]
    fn infer_wrappers_are_typed_leaves() {
        let s = infer_schema(&docs(vec![json!({
            "oid": {"$oid": "1"},
            "when": {"$date": "2020-01-01T00:00:00Z"},
            "big": {"$numberLong": "9"},
            "bin": {"$binary": {"base64": "AAAA", "subType": "00"}},
        })]));
        let paths: Vec<&str> = s.fields.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["oid", "when", "big", "bin"]);
        let ty = |p: &str| s.fields.iter().find(|f| f.path == p).unwrap().ty;
        assert_eq!(ty("oid"), BsonType::ObjectId);
        assert_eq!(ty("when"), BsonType::Date);
        assert_eq!(ty("big"), BsonType::Long);
        assert_eq!(ty("bin"), BsonType::Binary);
    }
    #[test]
    fn infer_parent_and_child_paths() {
        let s = infer_schema(&docs(vec![json!({"a": 5}), json!({"a": {"b": 1}})]));
        let paths: Vec<&str> = s.fields.iter().map(|f| f.path.as_str()).collect();
        assert!(paths.contains(&"a"));
        assert!(paths.contains(&"a.b"));
    }
    #[test]
    fn infer_empty() {
        assert_eq!(infer_schema(&[]), CollectionSchema { sample_size: 0, fields: vec![] });
    }

    // mergeColumns
    #[test]
    fn merge_null_schema_row_derived() {
        let cols = merge_columns(None, &docs(vec![json!({"_id": {"$oid": "1"}, "x": 1})]));
        let paths: Vec<&str> = cols.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(paths, ["_id", "x"]);
        assert_eq!(cols[1].ty, None);
    }
    #[test]
    fn merge_extras_appended_last() {
        let schema = infer_schema(&docs(vec![json!({"_id": {"$oid": "1"}, "x": 1})]));
        let cols = merge_columns(Some(&schema), &docs(vec![json!({"_id": {"$oid": "1"}, "x": 1, "extra": 9})]));
        assert_eq!(cols.last().unwrap().path, "extra");
        assert_eq!(cols.last().unwrap().ty, None);
        assert!(cols.iter().find(|c| c.path == "x").unwrap().ty.is_some());
    }

    // limitColumnsToDepth
    #[test]
    fn limit_none_unchanged() {
        let cols = vec![ColumnField::new("_id"), ColumnField::new("a.b.c")];
        assert_eq!(limit_columns_to_depth(&cols, None), cols);
    }
    #[test]
    fn limit_collapses_deeper() {
        let cols = vec![
            col("_id", Some(BsonType::ObjectId)),
            col("name", Some(BsonType::String)),
            col("address.city", Some(BsonType::String)),
        ];
        assert_eq!(
            limit_columns_to_depth(&cols, Some(1)),
            vec![
                col("_id", Some(BsonType::ObjectId)),
                col("name", Some(BsonType::String)),
                col("address", Some(BsonType::Object))
            ]
        );
    }
    #[test]
    fn limit_dedupes_first_seen() {
        let cols: Vec<ColumnField> = ["a.b.c", "z", "a.b.d", "a.x"].into_iter().map(ColumnField::new).collect();
        assert_eq!(limit_columns_to_depth(&cols, Some(1)), vec![col("a", Some(BsonType::Object)), ColumnField::new("z")]);
    }
    #[test]
    fn limit_depth_two() {
        let cols: Vec<ColumnField> = ["a.b.c.d", "a.b.e", "a.k"].into_iter().map(ColumnField::new).collect();
        assert_eq!(limit_columns_to_depth(&cols, Some(2)), vec![col("a.b", Some(BsonType::Object)), ColumnField::new("a.k")]);
    }
    #[test]
    fn limit_first_column_keeps_metadata() {
        let first = ColumnField { path: "a".into(), ty: Some(BsonType::String), mixed: Some(true), presence: Some(0.5) };
        let cols = vec![first.clone(), ColumnField::new("a.b")];
        assert_eq!(limit_columns_to_depth(&cols, Some(1)), vec![first]);
    }

    // topLevelFieldNames
    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }
    const NONE: [&str; 0] = [];
    #[test]
    fn top_level_none_dotted() {
        assert_eq!(top_level_field_names(&s(&["name", "age"]), &NONE), ["name", "age"]);
    }
    #[test]
    fn top_level_drops_dotted() {
        assert_eq!(top_level_field_names(&s(&["name", "customer.address.city", "age"]), &NONE), ["name", "age"]);
    }
    #[test]
    fn top_level_all_dotted() {
        assert!(top_level_field_names(&s(&["customer.address.city", "a.b"]), &NONE).is_empty());
    }
    #[test]
    fn top_level_empty_input() {
        assert!(top_level_field_names(&[], &NONE).is_empty());
    }
    #[test]
    fn top_level_default_exclude() {
        assert_eq!(top_level_field_names(&s(&["_id", "name"]), &NONE), ["_id", "name"]);
    }
    #[test]
    fn top_level_exclude() {
        assert_eq!(top_level_field_names(&s(&["_id", "name", "customer.address.city"]), &["_id"]), ["name"]);
    }
}

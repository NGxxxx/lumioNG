//! Model of a MongoDB `$jsonSchema` for the visual validator editor: parse/serialize both ways,
//! sample-derived schemas, and immutable tree edits. Keywords the editor does not model live in
//! `extra`. Port of `jsonSchemaModel.ts`.

use serde_json::{Map, Value};

use crate::extjson::BsonType;
use crate::js_compat::js_number_value;
use crate::schema::CollectionSchema;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SchemaNode {
    pub bson_type: Vec<String>,
    pub required: Vec<String>,
    /// Ordered properties (name, node).
    pub properties: Vec<(String, SchemaNode)>,
    pub items: Option<Box<SchemaNode>>,
    pub enum_: Option<Vec<Value>>,
    pub minimum: Option<f64>,
    pub maximum: Option<f64>,
    pub min_length: Option<f64>,
    pub max_length: Option<f64>,
    pub pattern: Option<String>,
    pub description: Option<String>,
    /// Every keyword the editor does not understand (oneOf, additionalProperties, title, …), verbatim.
    pub extra: Map<String, Value>,
}

impl SchemaNode {
    pub fn property(&self, name: &str) -> Option<&SchemaNode> {
        self.properties.iter().find(|(n, _)| n == name).map(|(_, c)| c)
    }
    fn property_mut(&mut self, name: &str) -> Option<&mut SchemaNode> {
        self.properties.iter_mut().find(|(n, _)| n == name).map(|(_, c)| c)
    }
    fn has_property(&self, name: &str) -> bool {
        self.property(name).is_some()
    }
}

/// Path step that enters `items`; any other step is a property name.
pub const ITEMS: &str = "[]";

pub fn empty_node() -> SchemaNode {
    SchemaNode::default()
}

fn str_vec(v: &Value) -> Option<Vec<String>> {
    v.as_array()?.iter().map(|x| x.as_str().map(str::to_string)).collect()
}

/// `$jsonSchema` value → tree. Total: anything unrecognised stays in `extra`. A numeric keyword that
/// is an Extended JSON wrapper (`{$numberLong: …}`) stays verbatim in `extra`; only plain numbers
/// fill the typed field. The round trip is exact except: a one-element bsonType array becomes a
/// string, and empty `required` / `properties` are dropped.
pub fn parse_json_schema(json: &Value) -> SchemaNode {
    let mut node = empty_node();
    let Some(o) = json.as_object() else { return node };
    for (k, v) in o {
        let ok = match k.as_str() {
            "bsonType" => match v {
                Value::String(s) => {
                    node.bson_type = vec![s.clone()];
                    true
                }
                _ => str_vec(v).map(|xs| node.bson_type = xs).is_some(),
            },
            "required" => str_vec(v).map(|xs| node.required = xs).is_some(),
            "properties" => match v.as_object() {
                Some(p) if p.values().all(Value::is_object) => {
                    node.properties = p.iter().map(|(n, c)| (n.clone(), parse_json_schema(c))).collect();
                    true
                }
                _ => false,
            },
            "items" => v.is_object() && {
                node.items = Some(Box::new(parse_json_schema(v)));
                true
            },
            "enum" => v.as_array().map(|a| node.enum_ = Some(a.clone())).is_some(),
            "minimum" | "maximum" | "minLength" | "maxLength" => match v {
                Value::Number(n) => {
                    let n = n.as_f64();
                    match k.as_str() {
                        "minimum" => node.minimum = n,
                        "maximum" => node.maximum = n,
                        "minLength" => node.min_length = n,
                        _ => node.max_length = n,
                    }
                    true
                }
                _ => false,
            },
            "pattern" | "description" => match v {
                Value::String(s) => {
                    if k == "pattern" {
                        node.pattern = Some(s.clone());
                    } else {
                        node.description = Some(s.clone());
                    }
                    true
                }
                _ => false,
            },
            _ => false,
        };
        if !ok {
            node.extra.insert(k.clone(), v.clone());
        }
    }
    node
}

/// Tree → `$jsonSchema` value (empty fields omitted; a single bsonType is written as a string).
/// `extra` keys come first, modelled keys override them in place.
pub fn to_json_schema(node: &SchemaNode) -> Value {
    let mut out = node.extra.clone();
    match node.bson_type.as_slice() {
        [] => {}
        [one] => {
            out.insert("bsonType".into(), Value::from(one.clone()));
        }
        many => {
            out.insert("bsonType".into(), Value::from(many.to_vec()));
        }
    }
    if let Some(d) = &node.description {
        out.insert("description".into(), Value::from(d.clone()));
    }
    if let Some(e) = &node.enum_ {
        out.insert("enum".into(), Value::Array(e.clone()));
    }
    for (k, v) in [("minimum", node.minimum), ("maximum", node.maximum), ("minLength", node.min_length), ("maxLength", node.max_length)] {
        if let Some(n) = v {
            out.insert(k.into(), js_number_value(n));
        }
    }
    if let Some(p) = &node.pattern {
        out.insert("pattern".into(), Value::from(p.clone()));
    }
    if !node.required.is_empty() {
        out.insert("required".into(), Value::from(node.required.clone()));
    }
    if !node.properties.is_empty() {
        let props: Map<String, Value> = node.properties.iter().map(|(n, c)| (n.clone(), to_json_schema(c))).collect();
        out.insert("properties".into(), Value::Object(props));
    }
    if let Some(i) = &node.items {
        out.insert("items".into(), to_json_schema(i));
    }
    Value::Object(out)
}

/// Our display type → `$jsonSchema` bsonType alias (`unknown` has none).
fn bson_name(t: BsonType) -> Option<&'static str> {
    match t {
        BsonType::Unknown => None,
        BsonType::Binary => Some("binData"),
        BsonType::Code => Some("javascript"),
        other => Some(other.as_str()),
    }
}

/// Schema from sampled field stats: a field present in ≥ `required_threshold` (0..1; 0.99 in
/// 0.6.0) of the sample is required; several types give a bsonType array; dotted paths nest.
pub fn from_sampled_schema(schema: &CollectionSchema, required_threshold: f64) -> SchemaNode {
    let mut root = SchemaNode { bson_type: vec!["object".into()], ..empty_node() };
    for f in &schema.fields {
        let segs: Vec<&str> = f.path.split('.').collect();
        let mut cur = &mut root;
        for (i, seg) in segs.iter().enumerate() {
            let last = i == segs.len() - 1;
            if !cur.has_property(seg) {
                let child = SchemaNode { bson_type: if last { Vec::new() } else { vec!["object".into()] }, ..empty_node() };
                cur.properties.push((seg.to_string(), child));
            }
            let required = f.presence >= required_threshold;
            if last {
                if required {
                    cur.required.push(seg.to_string());
                }
            } else if required && !cur.required.iter().any(|r| r == seg) {
                cur.required.push(seg.to_string());
            }
            let child = cur.property_mut(seg).expect("just ensured");
            if last {
                let types = match &f.types {
                    Some(t) if !t.is_empty() => t.clone(),
                    _ => vec![f.ty],
                };
                // A leaf that is also a parent elsewhere keeps "object" alongside its own type.
                let mut names: Vec<String> = Vec::new();
                let parent = (!child.properties.is_empty()).then_some("object");
                for n in types.into_iter().filter_map(bson_name).chain(parent) {
                    if !names.iter().any(|x| x == n) {
                        names.push(n.to_string());
                    }
                }
                child.bson_type = names;
            }
            cur = child;
        }
    }
    root
}

// ── immutable edits ──────────────────────────────────────────────────────────

fn map_at<S: AsRef<str>>(node: &SchemaNode, path: &[S], f: &mut dyn FnMut(&SchemaNode) -> SchemaNode) -> SchemaNode {
    let Some((head, rest)) = path.split_first() else { return f(node) };
    let head = head.as_ref();
    let mut out = node.clone();
    if head == ITEMS {
        if let Some(items) = &node.items {
            out.items = Some(Box::new(map_at(items, rest, f)));
        }
    } else if let Some(child) = node.property(head) {
        let new_child = map_at(child, rest, f);
        *out.property_mut(head).expect("exists") = new_child;
    }
    out
}

pub fn get_at<'a, S: AsRef<str>>(node: &'a SchemaNode, path: &[S]) -> Option<&'a SchemaNode> {
    path.iter().try_fold(node, |cur, seg| if seg.as_ref() == ITEMS { cur.items.as_deref() } else { cur.property(seg.as_ref()) })
}

/// A shallow patch for [`update_at`]: `None` = untouched; `Some(None)` = clear.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SchemaPatch {
    pub bson_type: Option<Vec<String>>,
    pub required: Option<Vec<String>>,
    pub enum_: Option<Option<Vec<Value>>>,
    pub minimum: Option<Option<f64>>,
    pub maximum: Option<Option<f64>>,
    pub min_length: Option<Option<f64>>,
    pub max_length: Option<Option<f64>>,
    pub pattern: Option<Option<String>>,
    pub description: Option<Option<String>>,
}

/// Applies `patch` to the node at `path`. A typed numeric edit supersedes a verbatim wrapper kept
/// in `extra` for the same keyword.
pub fn update_at<S: AsRef<str>>(root: &SchemaNode, path: &[S], patch: &SchemaPatch) -> SchemaNode {
    map_at(root, path, &mut |n| {
        let mut next = n.clone();
        if let Some(v) = &patch.bson_type {
            next.bson_type = v.clone();
        }
        if let Some(v) = &patch.required {
            next.required = v.clone();
        }
        if let Some(v) = &patch.enum_ {
            next.enum_ = v.clone();
        }
        if let Some(v) = &patch.pattern {
            next.pattern = v.clone();
        }
        if let Some(v) = &patch.description {
            next.description = v.clone();
        }
        for (key, p, slot) in [
            ("minimum", patch.minimum, &mut next.minimum),
            ("maximum", patch.maximum, &mut next.maximum),
            ("minLength", patch.min_length, &mut next.min_length),
            ("maxLength", patch.max_length, &mut next.max_length),
        ] {
            if let Some(v) = p {
                *slot = v;
                next.extra.shift_remove(key);
            }
        }
        next
    })
}

pub fn add_property<S: AsRef<str>>(root: &SchemaNode, path: &[S], name: &str) -> SchemaNode {
    map_at(root, path, &mut |n| {
        let mut next = n.clone();
        if !name.is_empty() && !n.has_property(name) {
            next.properties.push((name.to_string(), SchemaNode { bson_type: vec!["string".into()], ..empty_node() }));
        }
        next
    })
}

pub fn remove_property<S: AsRef<str>>(root: &SchemaNode, path: &[S], name: &str) -> SchemaNode {
    map_at(root, path, &mut |n| {
        let mut next = n.clone();
        next.properties.retain(|(p, _)| p != name);
        next.required.retain(|r| r != name);
        next
    })
}

pub fn rename_property<S: AsRef<str>>(root: &SchemaNode, path: &[S], from: &str, to: &str) -> SchemaNode {
    map_at(root, path, &mut |n| {
        let mut next = n.clone();
        if to.is_empty() || from == to || !n.has_property(from) || n.has_property(to) {
            return next;
        }
        for (p, _) in &mut next.properties {
            if p == from {
                *p = to.to_string();
            }
        }
        for r in &mut next.required {
            if r == from {
                *r = to.to_string();
            }
        }
        next
    })
}

pub fn set_required<S: AsRef<str>>(root: &SchemaNode, path: &[S], name: &str, on: bool) -> SchemaNode {
    map_at(root, path, &mut |n| {
        let mut next = n.clone();
        let has = n.required.iter().any(|r| r == name);
        if on && !has {
            next.required.push(name.to_string());
        } else if !on && has {
            next.required.retain(|r| r != name);
        }
        next
    })
}

// ── validator document ───────────────────────────────────────────────────────

/// A validator is `{ $jsonSchema, …other query operators }`: (schema, rest).
pub fn split_validator(validator: &Value) -> (Option<Value>, Map<String, Value>) {
    let Some(o) = validator.as_object() else { return (None, Map::new()) };
    let mut rest = o.clone();
    let schema = rest.shift_remove("$jsonSchema");
    (schema, rest)
}

pub fn join_validator(schema: Option<&Value>, rest: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    if let Some(s) = schema {
        out.insert("$jsonSchema".into(), s.clone());
    }
    out.extend(rest.iter().map(|(k, v)| (k.clone(), v.clone())));
    Value::Object(out)
}

/// Filter matching documents that violate the whole validator (top-level operators included).
pub fn violators_filter(validator: &Value) -> Value {
    serde_json::json!({ "$nor": [validator] })
}

#[derive(Debug, Clone, PartialEq)]
pub struct SchemaTreeRow<'a> {
    pub path: Vec<String>,
    /// Property name, or [`ITEMS`] for an array's items.
    pub name: String,
    pub depth: usize,
    pub node: &'a SchemaNode,
    /// Required in its parent (always false for items).
    pub required: bool,
}

/// Depth-first rows of the field tree (root excluded) for rendering.
pub fn flatten_tree(root: &SchemaNode) -> Vec<SchemaTreeRow<'_>> {
    fn walk<'a>(n: &'a SchemaNode, path: &[String], depth: usize, rows: &mut Vec<SchemaTreeRow<'a>>) {
        for (name, child) in &n.properties {
            let mut p = path.to_vec();
            p.push(name.clone());
            rows.push(SchemaTreeRow { path: p.clone(), name: name.clone(), depth, node: child, required: n.required.contains(name) });
            walk(child, &p, depth + 1, rows);
        }
        if let Some(items) = &n.items {
            let mut p = path.to_vec();
            p.push(ITEMS.into());
            rows.push(SchemaTreeRow { path: p.clone(), name: ITEMS.into(), depth, node: items, required: false });
            walk(items, &p, depth + 1, rows);
        }
    }
    let mut rows = Vec::new();
    walk(root, &[], 0, &mut rows);
    rows
}

/// bsonType names offered in the type picker.
pub const BSON_TYPES: &[&str] =
    &["objectId", "string", "int", "long", "double", "decimal", "bool", "date", "object", "array", "binData", "null", "timestamp", "regex"];

/// Structural equality of JSON values (key order ignored; numbers by value).
pub fn json_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x == y || x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| json_equal(p, q)),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| json_equal(v, w))),
        _ => a == b,
    }
}

/// `$jsonSchema` exists but is not an object: the tree cannot represent it.
pub fn schema_is_opaque(schema: Option<&Value>) -> bool {
    schema.is_some_and(|s| !s.is_object())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Doc;
    use crate::schema::infer_schema;
    use serde_json::json;

    fn rt(x: &Value) -> Value {
        to_json_schema(&parse_json_schema(x))
    }
    fn docs(v: Value) -> Vec<Doc> {
        v.as_array().unwrap().iter().map(|d| d.as_object().unwrap().clone()).collect()
    }
    fn names(n: &SchemaNode) -> Vec<&str> {
        n.properties.iter().map(|(k, _)| k.as_str()).collect()
    }
    const ROOT: &[&str] = &[];

    #[test]
    fn round_trips_unknown_keywords() {
        let x = json!({
            "bsonType": "object", "title": "User", "required": ["name"], "additionalProperties": false,
            "properties": {
                "name": { "bsonType": "string", "minLength": 1, "maxLength": 20, "pattern": "^a", "description": "n", "title": "Name" },
                "kind": { "enum": ["a", "b", 3] },
                "either": { "oneOf": [{ "bsonType": "int" }, { "bsonType": "string" }] },
                "age": { "bsonType": ["int", "null"], "minimum": 0, "maximum": 150, "exclusiveMinimum": true }
            },
            "dependencies": { "name": ["kind"] },
            "anyOf": [{ "required": ["name"] }]
        });
        assert_eq!(rt(&x), x);
        let extra = parse_json_schema(&x).extra;
        assert_eq!((extra["title"].clone(), extra["additionalProperties"].clone()), (json!("User"), json!(false)));
    }

    #[test]
    fn round_trips_minimal_and_empty_schemas() {
        assert_eq!(rt(&json!({})), json!({}));
        assert_eq!(rt(&json!({"bsonType": ["string"]})), json!({"bsonType": "string"}));
    }

    #[test]
    fn keeps_a_malformed_known_keyword_in_extra() {
        let x = json!({"bsonType": "object", "minimum": "oops", "properties": 5});
        assert_eq!(rt(&x), x);
    }

    #[test]
    fn keeps_numeric_wrappers_verbatim_and_a_typed_edit_supersedes_them() {
        let x = json!({"minimum": {"$numberLong": "9007199254740993"}, "maxLength": {"$numberDouble": "5.0"}, "minLength": 2});
        let n = parse_json_schema(&x);
        assert_eq!(n.minimum, None);
        assert_eq!(n.min_length, Some(2.0));
        assert_eq!(to_json_schema(&n), x);
        let up = update_at(&n, ROOT, &SchemaPatch { minimum: Some(Some(3.0)), ..Default::default() });
        assert_eq!(to_json_schema(&up)["minimum"], json!(3));
        let cleared = update_at(&n, ROOT, &SchemaPatch { max_length: Some(None), ..Default::default() });
        assert!(to_json_schema(&cleared).get("maxLength").is_none());
    }

    #[test]
    fn nested_objects_and_arrays() {
        let x = json!({
            "bsonType": "object", "required": ["addr"],
            "properties": {
                "addr": { "bsonType": "object", "required": ["zip"], "properties": { "zip": { "bsonType": "string" } } },
                "tags": { "bsonType": "array", "items": { "bsonType": "string", "maxLength": 5 } },
                "grid": { "bsonType": "array", "items": { "bsonType": "array", "items": { "bsonType": "int" } } }
            }
        });
        let n = parse_json_schema(&x);
        assert_eq!(get_at(&n, &["addr", "zip"]).unwrap().bson_type, ["string"]);
        assert_eq!(get_at(&n, &["tags", ITEMS]).unwrap().max_length, Some(5.0));
        assert_eq!(get_at(&n, &["grid", ITEMS, ITEMS]).unwrap().bson_type, ["int"]);
        assert_eq!(to_json_schema(&n), x);
    }

    #[test]
    fn mixed_types_become_a_bson_type_array() {
        let d = docs(json!([{ "x": { "$numberInt": "1" } }, { "x": "a" }, { "x": { "$numberInt": "2" } }, { "x": null }]));
        let n = from_sampled_schema(&infer_schema(&d), 0.99);
        let mut t = n.property("x").unwrap().bson_type.clone();
        t.sort();
        assert_eq!(t, ["int", "null", "string"]);
        assert!(to_json_schema(&n)["properties"]["x"]["bsonType"].is_array());
    }

    #[test]
    fn from_sample_marks_required_by_threshold() {
        let d: Vec<Doc> = (0..100)
            .map(|i| if i < 50 { json!({"a": 1, "b": 2}) } else { json!({"a": 1}) })
            .map(|v| v.as_object().unwrap().clone())
            .collect();
        let n = from_sampled_schema(&infer_schema(&d), 0.99);
        assert_eq!(n.required, ["a"]);
        assert_eq!(from_sampled_schema(&infer_schema(&d), 0.5).required, ["a", "b"]);
        assert_eq!(n.bson_type, ["object"]);
    }

    #[test]
    fn from_sample_maps_names_and_nests_dotted_paths() {
        let d = docs(json!([{
            "_id": { "$oid": "a".repeat(24) },
            "u": { "n": "x", "d": { "$date": "2020-01-01T00:00:00Z" } },
            "b": { "$binary": { "base64": "AA==", "subType": "00" } },
            "t": [1]
        }]));
        let n = from_sampled_schema(&infer_schema(&d), 0.99);
        assert_eq!(n.property("_id").unwrap().bson_type, ["objectId"]);
        let u = n.property("u").unwrap();
        assert_eq!(u.bson_type, ["object"]);
        assert_eq!(u.required, ["n", "d"]);
        assert_eq!(u.property("d").unwrap().bson_type, ["date"]);
        assert_eq!(n.property("b").unwrap().bson_type, ["binData"]);
        assert_eq!(n.property("t").unwrap().bson_type, ["array"]);
    }

    #[test]
    fn edit_helpers_are_immutable() {
        let root = parse_json_schema(&json!({"bsonType": "object", "properties": {"a": {"bsonType": "string"}}}));
        let r2 = add_property(&root, ROOT, "b");
        assert_eq!(names(&root), ["a"]);
        assert_eq!(names(&r2), ["a", "b"]);
        let r3 = update_at(&r2, &["a"], &SchemaPatch { bson_type: Some(vec!["int".into()]), minimum: Some(Some(3.0)), ..Default::default() });
        let out = to_json_schema(&r3);
        assert_eq!((out["properties"]["a"]["bsonType"].clone(), out["properties"]["a"]["minimum"].clone()), (json!("int"), json!(3)));
        let r4 = set_required(&r3, ROOT, "a", true);
        assert_eq!(r4.required, ["a"]);
        let r5 = rename_property(&r4, ROOT, "a", "z");
        assert_eq!(r5.required, ["z"]);
        assert_eq!(names(&r5), ["z", "b"]);
        let r6 = remove_property(&r5, ROOT, "z");
        assert!(r6.required.is_empty());
        assert_eq!(names(&r6), ["b"]);
        assert!(empty_node().bson_type.is_empty());
    }

    #[test]
    fn splits_and_joins_a_validator() {
        let v = json!({"$jsonSchema": {"bsonType": "object"}, "price": {"$gt": 0}});
        let (schema, rest) = split_validator(&v);
        assert_eq!(schema, Some(json!({"bsonType": "object"})));
        assert_eq!(join_validator(schema.as_ref(), &rest), v);
        assert_eq!(split_validator(&json!({})).0, None);
        assert_eq!(join_validator(None, &Map::new()), json!({}));
    }

    #[test]
    fn builds_the_violators_filter() {
        let v = json!({"$jsonSchema": {"bsonType": "object"}, "p": {"$gt": 1}});
        assert_eq!(violators_filter(&v), json!({"$nor": [v]}));
    }

    #[test]
    fn flattens_the_tree_depth_first_including_items() {
        let n = parse_json_schema(&json!({
            "bsonType": "object", "required": ["a"],
            "properties": { "a": { "bsonType": "object", "properties": { "b": { "bsonType": "int" } } }, "t": { "bsonType": "array", "items": { "bsonType": "string" } } }
        }));
        let got: Vec<_> = flatten_tree(&n).iter().map(|r| (r.path.join("/"), r.depth, r.required)).collect();
        assert_eq!(
            got,
            [("a".to_string(), 0, true), ("a/b".to_string(), 1, false), ("t".to_string(), 0, false), ("t/[]".to_string(), 1, false)]
        );
    }

    // Rust-only
    #[test]
    fn json_equal_ignores_key_order_and_opaque_detects_non_objects() {
        assert!(json_equal(&json!({"a": 1, "b": [1.0]}), &json!({"b": [1], "a": 1})));
        assert!(!json_equal(&json!({"a": 1}), &json!({"a": 2})));
        assert!(schema_is_opaque(Some(&json!([1]))));
        assert!(!schema_is_opaque(Some(&json!({}))));
        assert!(!schema_is_opaque(None));
    }
}

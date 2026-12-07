//! "New document" skeleton and duplicate-for-insert. Port of `skeleton.ts`, plus the pure half of
//! `api/insertSkeleton.ts` ([`skeleton_from_sample`]: infer the schema of a sample, then build).

use serde_json::{Map, Value};

use crate::bsontree::{empty_value, AddableType, LeafInputType};
use crate::doc::Doc;
use crate::extjson::BsonType;
use crate::schema::infer_schema;

/// Closest skeleton placeholder type; null/binary/unknown/missing → `Null`.
fn skeleton_type(t: Option<BsonType>) -> AddableType {
    match t {
        Some(BsonType::Object) => AddableType::Object,
        Some(BsonType::Array) => AddableType::Array,
        Some(t) => LeafInputType::from_bson(t).map_or(AddableType::Null, AddableType::Leaf),
        None => AddableType::Null,
    }
}

/// Assign at a dot-path, creating intermediate objects (replacing non-objects) as needed.
fn set_by_path(root: &mut Doc, path: &str, value: Value) {
    let segs: Vec<&str> = path.split('.').collect();
    let mut cur = root;
    for s in &segs[..segs.len() - 1] {
        if !cur.get(*s).is_some_and(Value::is_object) {
            cur.insert(s.to_string(), Value::Object(Map::new()));
        }
        cur = cur.get_mut(*s).and_then(Value::as_object_mut).expect("object just ensured");
    }
    cur.insert(segs[segs.len() - 1].to_string(), value);
}

/// Empty document from inferred fields `(path, type)`: every known field gets a typed empty
/// value; `_id` is excluded so the server generates a fresh one.
pub fn build_skeleton(fields: &[(String, Option<BsonType>)]) -> Doc {
    let mut doc = Doc::new();
    for (path, ty) in fields.iter().filter(|(p, _)| p != "_id") {
        set_by_path(&mut doc, path, empty_value(skeleton_type(*ty)));
    }
    doc
}

/// The insert form's skeleton from a sampled set of documents (the caller does the sampling;
/// on a sampling failure it falls back to a blank form, as 0.6.0 did).
pub fn skeleton_from_sample(sample: &[Doc]) -> Doc {
    let fields: Vec<(String, Option<BsonType>)> = infer_schema(sample).fields.into_iter().map(|f| (f.path, Some(f.ty))).collect();
    build_skeleton(&fields)
}

/// A copy for re-insert without `_id` (the server assigns a new one).
pub fn duplicate_for_insert(doc: &Doc) -> Doc {
    let mut clone = doc.clone();
    clone.shift_remove("_id");
    clone
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn f(path: &str, ty: Option<BsonType>) -> (String, Option<BsonType>) {
        (path.into(), ty)
    }
    fn obj(v: Value) -> Doc {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn excludes_id_and_fills_typed_empty_values() {
        let d = build_skeleton(&[
            f("_id", Some(BsonType::ObjectId)),
            f("name", Some(BsonType::String)),
            f("age", Some(BsonType::Int)),
            f("active", Some(BsonType::Bool)),
        ]);
        assert_eq!(d, obj(json!({"name": "", "age": {"$numberInt": "0"}, "active": false})));
    }
    #[test]
    fn reconstructs_nested_objects_from_dot_paths() {
        let d = build_skeleton(&[f("address.city", Some(BsonType::String)), f("address.zip", Some(BsonType::Int))]);
        assert_eq!(d, obj(json!({"address": {"city": "", "zip": {"$numberInt": "0"}}})));
    }
    #[test]
    fn uses_empty_array_and_object_for_container_leaves() {
        let d = build_skeleton(&[f("tags", Some(BsonType::Array)), f("meta", Some(BsonType::Object))]);
        assert_eq!(d, obj(json!({"tags": [], "meta": {}})));
    }
    #[test]
    fn falls_back_to_null_for_unsupported_or_missing_types() {
        let d = build_skeleton(&[f("blob", Some(BsonType::Binary)), f("mystery", None)]);
        assert_eq!(d, obj(json!({"blob": null, "mystery": null})));
    }

    #[test]
    fn duplicate_drops_id_and_copies_the_rest() {
        // Rust values are owned: the copy cannot alias the source (the JS test mutated the source).
        let src = obj(json!({"_id": {"$oid": "aa"}, "name": "x", "nested": {"a": 1}}));
        let dup = duplicate_for_insert(&src);
        assert_eq!(dup, obj(json!({"name": "x", "nested": {"a": 1}})));
        assert!(!dup.contains_key("_id"));
    }

    // Rust-only: the insertSkeleton composition.
    #[test]
    fn skeleton_from_sample_infers_then_builds() {
        let sample = [obj(json!({"_id": {"$oid": "a".repeat(24)}, "n": "x", "q": {"$numberInt": "3"}}))];
        assert_eq!(skeleton_from_sample(&sample), obj(json!({"n": "", "q": {"$numberInt": "0"}})));
    }
}

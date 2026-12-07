//! Reference inference between collections: which ObjectId fields look like foreign keys to which
//! collection. Port of `refInference.ts`. Verification against real data is done by the caller,
//! then scored with `score_candidate`.
use serde_json::{json, Value};

use crate::doc::Doc;
use crate::extjson::BsonType;
use crate::ref_target::{is_self_id, normalize_ref_path, ref_id_text, resolve_ref, RefResolution};
use crate::schema::{get_by_path, CollectionSchema, FieldSchema};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefCandidate {
    /// `from.path->to`: stable key of the edge.
    pub id: String,
    pub from: String,
    pub path: String,
    pub to: String,
    /// The field is an array of ObjectIds: one-to-many.
    pub many: bool,
}

/// Minimum share of sampled values that must exist in the target collection.
pub const MIN_REF_SCORE: f64 = 0.8;
/// Values checked per candidate (one `{_id: {$in}}` query).
pub const REF_VALUES_PER_CANDIDATE: usize = 20;

fn holds_object_id(f: &FieldSchema) -> bool {
    let oid_or_array = |t: &BsonType| matches!(t, BsonType::ObjectId | BsonType::Array);
    oid_or_array(&f.ty) || (f.mixed && f.types.as_ref().is_some_and(|ts| ts.iter().any(oid_or_array)))
}

/// Fields that are ObjectIds (not `_id`) or arrays whose name resolves to a collection of the
/// database (`userId` → `users`). `schemas` is (collection name, schema) in collection order.
pub fn candidate_refs(schemas: &[(String, CollectionSchema)]) -> Vec<RefCandidate> {
    let names: Vec<&str> = schemas.iter().map(|(n, _)| n.as_str()).collect();
    let probe = json!({ "$oid": "000000000000000000000000" });
    let mut out = Vec::new();
    for (from, schema) in schemas {
        for field in &schema.fields {
            if is_self_id(&field.path) || !holds_object_id(field) {
                continue;
            }
            let targets: Vec<String> = match resolve_ref(&field.path, Some(&probe), "", &names, None) {
                RefResolution::One { target, .. } => vec![target.coll],
                RefResolution::Many(ts) => ts.into_iter().map(|t| t.coll).collect(),
                RefResolution::None => vec![],
            };
            let many = field.ty == BsonType::Array || field.types.as_ref().is_some_and(|ts| ts.contains(&BsonType::Array));
            for to in targets {
                out.push(RefCandidate {
                    id: format!("{from}.{}->{to}", field.path),
                    from: from.clone(),
                    path: field.path.clone(),
                    to,
                    many,
                });
            }
        }
    }
    out
}

/// Share of sampled values found in the target; 0 when nothing was sampled.
pub fn score_candidate(hits: usize, sampled: usize) -> f64 {
    if sampled == 0 {
        return 0.0;
    }
    (hits as f64 / sampled as f64).clamp(0.0, 1.0)
}

/// Items scoring at least `min` (pass [`MIN_REF_SCORE`] for the default).
pub fn keep_strong<T>(items: Vec<T>, score: impl Fn(&T) -> f64, min: f64) -> Vec<T> {
    items.into_iter().filter(|i| score(i) >= min).collect()
}

/// Up to `limit` distinct ObjectId values (canonical ExtJSON text) found at `path` in the sampled
/// documents; array fields contribute their ObjectId elements. DBRefs count by their `$id`.
pub fn collect_ref_values(docs: &[Doc], path: &str, limit: usize) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    let p = normalize_ref_path(path);
    for d in docs {
        let v = get_by_path(d, &p);
        let items: Vec<Option<&Value>> = match v {
            Some(Value::Array(a)) => a.iter().map(Some).collect(),
            other => vec![other],
        };
        for it in items {
            if let Some(t) = ref_id_text(it).filter(|t| t.starts_with("{\"$oid\"")) {
                if !seen.contains(&t) {
                    seen.push(t);
                }
            }
            if seen.len() >= limit {
                return seen;
            }
        }
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(path: &str, ty: BsonType) -> FieldSchema {
        FieldSchema { path: path.into(), ty, mixed: false, presence: 1.0, types: None }
    }
    fn schema(fields: Vec<FieldSchema>) -> CollectionSchema {
        CollectionSchema { sample_size: 10, fields }
    }
    fn oid_f(path: &str) -> FieldSchema {
        f(path, BsonType::ObjectId)
    }

    #[test]
    fn detects_objectid_field_matching_plural_collection() {
        let out = candidate_refs(&[
            ("orders".into(), schema(vec![oid_f("_id"), oid_f("userId")])),
            ("users".into(), schema(vec![oid_f("_id")])),
        ]);
        assert_eq!(
            out,
            vec![RefCandidate {
                id: "orders.userId->users".into(),
                from: "orders".into(),
                path: "userId".into(),
                to: "users".into(),
                many: false
            }]
        );
    }

    #[test]
    fn ignores_id_field() {
        let out = candidate_refs(&[("users".into(), schema(vec![oid_f("_id")])), ("orders".into(), schema(vec![oid_f("_id")]))]);
        assert!(out.is_empty());
    }

    #[test]
    fn array_of_objectid_is_one_to_many() {
        let out = candidate_refs(&[
            ("posts".into(), schema(vec![oid_f("_id"), f("tagIds", BsonType::Array)])),
            ("tags".into(), schema(vec![oid_f("_id")])),
        ]);
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].from.as_str(), out[0].path.as_str(), out[0].to.as_str(), out[0].many), ("posts", "tagIds", "tags", true));
    }

    #[test]
    fn skips_non_oid_and_unresolvable() {
        let out = candidate_refs(&[
            (
                "a".into(),
                schema(vec![f("userId", BsonType::String), oid_f("zzzId"), oid_f("nested.userId"), f("score", BsonType::Int)]),
            ),
            ("users".into(), schema(vec![oid_f("_id")])),
        ]);
        assert_eq!(out.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["a.nested.userId->users"]);
    }

    #[test]
    fn accepts_mixed_fields_with_object_id() {
        let mut mixed = f("userId", BsonType::String);
        mixed.mixed = true;
        mixed.types = Some(vec![BsonType::String, BsonType::ObjectId]);
        let out = candidate_refs(&[("a".into(), schema(vec![mixed])), ("users".into(), schema(vec![oid_f("_id")]))]);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn score_is_clamped_hit_ratio() {
        assert_eq!(score_candidate(8, 10), 0.8);
        assert_eq!(score_candidate(0, 0), 0.0);
        assert_eq!(score_candidate(30, 20), 1.0);
    }

    #[test]
    fn score_threshold_filters_weak_matches() {
        assert_eq!(MIN_REF_SCORE, 0.8);
        let scored =
            vec![("a", score_candidate(20, 20)), ("b", score_candidate(16, 20)), ("c", score_candidate(15, 20))];
        let kept = keep_strong(scored, |s| s.1, MIN_REF_SCORE);
        assert_eq!(kept.iter().map(|s| s.0).collect::<Vec<_>>(), ["a", "b"]);
    }

    #[test]
    fn collects_distinct_object_ids_up_to_limit() {
        let oid = |n: u32| json!({ "$oid": format!("{n:024x}") });
        let docs: Vec<Doc> = [
            json!({ "_id": oid(1), "userId": oid(10), "tagIds": [oid(20), oid(21)] }),
            json!({ "_id": oid(2), "userId": oid(10), "tagIds": [oid(21), "x"] }),
            json!({ "_id": oid(3), "userId": "plain" }),
        ]
        .into_iter()
        .map(|v| v.as_object().unwrap().clone())
        .collect();
        let s = |v: Value| crate::js_compat::stringify(&v);
        assert_eq!(collect_ref_values(&docs, "userId", REF_VALUES_PER_CANDIDATE), vec![s(oid(10))]);
        assert_eq!(collect_ref_values(&docs, "tagIds", REF_VALUES_PER_CANDIDATE), vec![s(oid(20)), s(oid(21))]);
        assert_eq!(collect_ref_values(&docs, "tagIds", 1).len(), 1);
    }
}

//! Converts between a Query tab's aggregate script and the Pipeline Tree editor's stage list.
//! Parsing is all-or-nothing: anything the mongosh-literal parser can't handle, or that isn't a
//! single bare `aggregate([...])` call, fails — callers fall back to script-only editing.
//! Port of `pipelineStages.ts`.

use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value};

use crate::bsontree::has_input;
use crate::extjson::describe_value;
use crate::js::is_js_whitespace;
use crate::js_compat::{stringify, stringify_pretty};
use crate::mongo_ops::PIPELINE_STAGES;
use crate::mongosh_literal::parse_mongosh_value;
use crate::query_statement::method_head_at_byte;

#[derive(Debug, Clone, PartialEq)]
pub struct StageEntry {
    /// Stable across edits/reorders (list key, preview cache key).
    pub id: String,
    /// Operator name including the `$`, e.g. `$match`.
    pub name: String,
    pub body: Value,
    /// false = kept in the builder but left out of the script.
    pub enabled: bool,
}

static NEXT_STAGE_ID: AtomicU64 = AtomicU64::new(0);

/// A fresh, process-unique stage id.
pub fn new_stage_id() -> String {
    format!("stage-{}", NEXT_STAGE_ID.fetch_add(1, Ordering::Relaxed))
}

/// `{ "$match": {...} }` → (name, body); `None` unless a single-key object naming a known stage.
fn pipeline_element_to_entry(raw: &Value) -> Option<(String, Value)> {
    let o = raw.as_object()?;
    if o.len() != 1 {
        return None;
    }
    let (k, v) = o.iter().next()?;
    PIPELINE_STAGES.iter().any(|s| s.label == k).then(|| (k.clone(), v.clone()))
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedPipeline {
    pub coll: String,
    pub stages: Vec<StageEntry>,
}

/// `{ coll, stages }` from a script that is only a single `db…aggregate([...])` call whose
/// pipeline the mongosh-literal parser accepts; `None` otherwise. `now_ms` serves `ISODate()`.
pub fn parse_pipeline_from_script(script: &str, now_ms: i64) -> Option<ParsedPipeline> {
    if crate::js::trim(script).is_empty() {
        return None;
    }
    let head = method_head_at_byte(script, script.len())?;
    if head.method != "aggregate" || !crate::js::trim(&script[..head.start]).is_empty() {
        return None; // anything before the call — reject rather than silently ignore it
    }
    let r = parse_mongosh_value(script, head.arg_open + 1, now_ms)?;
    let Value::Array(items) = r.value else { return None };
    let rest = script[r.end..].trim_start_matches(is_js_whitespace);
    let rest = rest.strip_prefix(')')?;
    if !rest.trim_start_matches(|c| is_js_whitespace(c) || c == ';').is_empty() {
        return None;
    }
    let stages = items
        .iter()
        .map(|raw| pipeline_element_to_entry(raw).map(|(name, body)| StageEntry { id: new_stage_id(), name, body, enabled: true }))
        .collect::<Option<Vec<_>>>()?;
    Some(ParsedPipeline { coll: head.coll, stages })
}

fn enabled_pipeline(stages: &[StageEntry]) -> Value {
    Value::Array(
        stages
            .iter()
            .filter(|s| s.enabled)
            .map(|s| {
                let mut m = Map::new();
                m.insert(s.name.clone(), s.body.clone());
                Value::Object(m)
            })
            .collect(),
    )
}

/// Runnable script text from a stage list — the inverse of [`parse_pipeline_from_script`].
pub fn stages_to_script(coll: &str, stages: &[StageEntry]) -> String {
    format!("db.getCollection(\"{coll}\").aggregate(\n{}\n)", stringify_pretty(&enabled_pipeline(stages)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageBodyKind {
    /// Renders as a tree editor (plain object).
    Object,
    /// Renders as a single leaf input (scalar or wrapped BSON scalar).
    Leaf,
}

/// Decided by the value's own shape; `None` (e.g. a bare array) → read-only fallback.
pub fn stage_body_kind(value: &Value) -> Option<StageBodyKind> {
    if has_input(describe_value(value).ty) {
        Some(StageBodyKind::Leaf)
    } else if value.is_object() {
        Some(StageBodyKind::Object)
    } else {
        None
    }
}

/// Default body when the user picks a stage operator from "Add stage".
pub fn default_stage_body(name: &str) -> Value {
    match name {
        "$limit" | "$skip" => Value::from(10),
        "$count" => "total".into(),
        "$unwind" | "$sortByCount" => "$field".into(),
        "$sample" => serde_json::json!({ "size": 10 }),
        "$out" => "REPLACE_WITH_COLLECTION_NAME".into(),
        "$replaceRoot" => serde_json::json!({ "newRoot": "$field" }),
        "$unset" => "field".into(),
        _ => Value::Object(Map::new()),
    }
}

/// The enabled stages as a pretty-printed pipeline array ("Copy pipeline").
pub fn pipeline_to_json(stages: &[StageEntry]) -> String {
    stringify_pretty(&enabled_pipeline(stages))
}

/// Whether `body` is still exactly the freshly-added default for stage `name` (so changing the
/// operator needs no confirm). Compared as serialized JSON, key order included, like 0.6.0.
pub fn is_default_stage_body(name: &str, body: &Value) -> bool {
    stringify(body) == stringify(&default_stage_body(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(s: &str) -> Option<ParsedPipeline> {
        parse_pipeline_from_script(s, 0)
    }
    fn pairs(p: &ParsedPipeline) -> Vec<(String, Value)> {
        p.stages.iter().map(|s| (s.name.clone(), s.body.clone())).collect()
    }
    fn entry(id: &str, name: &str, body: Value) -> StageEntry {
        StageEntry { id: id.into(), name: name.into(), body, enabled: true }
    }

    #[test]
    fn parses_a_pure_aggregate_call() {
        let r = parse("db.getCollection(\"orders\").aggregate([\n  { \"$match\": { \"status\": \"shipped\" } },\n  { \"$limit\": 10 }\n])")
            .unwrap();
        assert_eq!(r.coll, "orders");
        assert_eq!(pairs(&r), [("$match".into(), json!({"status": "shipped"})), ("$limit".into(), json!(10))]);
        assert_ne!(r.stages[0].id, r.stages[1].id);
    }
    #[test]
    fn parses_constructor_call_literals() {
        let r = parse(r#"db.c.aggregate([{ "$match": { "_id": ObjectId("507f191e810c19729de860ea") } }])"#).unwrap();
        assert_eq!(r.stages[0].body, json!({"_id": {"$oid": "507f191e810c19729de860ea"}}));
    }
    #[test]
    fn parses_a_get_sibling_db_chain() {
        let r = parse(r#"db.getSiblingDB("other").getCollection("orders").aggregate([{ "$match": { "a": 1 } }])"#).unwrap();
        assert_eq!(r.coll, "orders");
        assert_eq!(pairs(&r), [("$match".into(), json!({"a": 1}))]);
    }
    #[test]
    fn fails_for_a_non_aggregate_script() {
        assert_eq!(parse(r#"db.c.find({ "a": 1 })"#), None);
    }
    #[test]
    fn fails_with_more_than_the_single_call() {
        assert_eq!(parse("const x = 1;\ndb.c.aggregate([{ \"$match\": {} }])"), None);
    }
    #[test]
    fn fails_when_an_element_is_not_a_single_known_stage() {
        assert_eq!(parse(r#"db.c.aggregate([{ "$match": {}, "$limit": 1 }])"#), None);
        assert_eq!(parse(r#"db.c.aggregate([{ "$notAStage": {} }])"#), None);
    }
    #[test]
    fn fails_on_an_empty_script() {
        assert_eq!(parse(""), None);
    }

    #[test]
    fn regenerates_runnable_script_text() {
        let stages = [entry("s1", "$match", json!({"status": "shipped"})), entry("s2", "$limit", json!(10))];
        let expected = format!(
            "db.getCollection(\"orders\").aggregate(\n{}\n)",
            serde_json::to_string_pretty(&json!([{"$match": {"status": "shipped"}}, {"$limit": 10}])).unwrap()
        );
        assert_eq!(stages_to_script("orders", &stages), expected);
    }
    #[test]
    fn round_trips_through_parse() {
        let script = stages_to_script("orders", &[entry("s1", "$sort", json!({"createdAt": -1}))]);
        assert_eq!(pairs(&parse(&script).unwrap()), [("$sort".into(), json!({"createdAt": -1}))]);
    }

    #[test]
    fn plain_object_body_is_object() {
        assert_eq!(stage_body_kind(&json!({"status": "shipped"})), Some(StageBodyKind::Object));
    }
    #[test]
    fn bare_scalar_body_is_leaf() {
        assert_eq!(stage_body_kind(&json!(10)), Some(StageBodyKind::Leaf));
        assert_eq!(stage_body_kind(&json!("$field")), Some(StageBodyKind::Leaf));
    }
    #[test]
    fn wrapped_bson_scalar_body_is_leaf() {
        assert_eq!(stage_body_kind(&json!({"$numberLong": "5"})), Some(StageBodyKind::Leaf));
        assert_eq!(stage_body_kind(&json!({"$oid": "507f191e810c19729de860ea"})), Some(StageBodyKind::Leaf));
    }
    #[test]
    fn array_body_is_unsupported() {
        assert_eq!(stage_body_kind(&json!([1, 2, 3])), None);
    }

    #[test]
    fn seeds_scalar_defaults() {
        assert_eq!(default_stage_body("$limit"), json!(10));
        assert_eq!(default_stage_body("$count"), json!("total"));
    }
    #[test]
    fn seeds_an_empty_object_for_object_stages() {
        assert_eq!(default_stage_body("$match"), json!({}));
    }
    #[test]
    fn seeds_an_unambiguous_placeholder_for_out() {
        assert_eq!(default_stage_body("$out"), json!("REPLACE_WITH_COLLECTION_NAME"));
    }

    #[test]
    fn default_body_is_detected() {
        assert!(is_default_stage_body("$match", &json!({})));
        assert!(is_default_stage_body("$limit", &json!(10)));
        assert!(is_default_stage_body("$sample", &json!({"size": 10})));
    }
    #[test]
    fn edited_body_is_not_default() {
        assert!(!is_default_stage_body("$match", &json!({"status": "shipped"})));
        assert!(!is_default_stage_body("$limit", &json!(25)));
    }

    // Rust-only: disabled stages are left out of the script and the copied pipeline.
    #[test]
    fn disabled_stages_are_skipped() {
        let mut s = entry("s2", "$limit", json!(1));
        s.enabled = false;
        let stages = [entry("s1", "$match", json!({})), s];
        assert_eq!(serde_json::from_str::<Value>(&pipeline_to_json(&stages)).unwrap(), json!([{"$match": {}}]));
    }
}

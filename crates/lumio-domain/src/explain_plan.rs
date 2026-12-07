//! Summarizes a raw MongoDB `explain` reply (verbosity "executionStats", parsed from Canonical
//! ExtJSON) into stages, a verdict, a document flow, efficiency and advice. Port of `explainPlan.ts`.

use serde_json::{Map, Value};

use crate::extjson::num_from_ext;

#[derive(Debug, Clone, PartialEq)]
pub struct ExplainStage {
    pub name: String,
    pub n_returned: Option<f64>,
    pub docs_examined: Option<f64>,
    pub keys_examined: Option<f64>,
    pub execution_time_ms: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExplainVerdict {
    Collscan,
    Ixscan,
    IxscanInefficient,
    Other,
    Unrecognized,
}

/// An IXSCAN is inefficient once docsExamined is this many times nReturned and past the floor.
const INEFFICIENT_RATIO: f64 = 10.0;
const INEFFICIENT_MIN_DOCS_EXAMINED: f64 = 100.0;

#[derive(Debug, Clone, PartialEq)]
pub struct ExplainSummary {
    pub verdict: ExplainVerdict,
    pub index_name: Option<String>,
    pub stages: Vec<ExplainStage>,
    pub total_time_ms: Option<f64>,
    pub total_docs_examined: Option<f64>,
    pub total_docs_returned: Option<f64>,
}

fn num(o: &Map<String, Value>, k: &str) -> Option<f64> {
    o.get(k).and_then(num_from_ext)
}

fn stage_name(stage: &Map<String, Value>) -> String {
    stage.get("stage").and_then(Value::as_str).unwrap_or("UNKNOWN").to_string()
}

fn to_explain_stage(stage: &Map<String, Value>) -> ExplainStage {
    ExplainStage {
        name: stage_name(stage),
        n_returned: num(stage, "nReturned"),
        docs_examined: num(stage, "docsExamined"),
        keys_examined: num(stage, "keysExamined"),
        execution_time_ms: num(stage, "executionTimeMillisEstimate"),
    }
}

fn walk(stage: &Map<String, Value>, stages: &mut Vec<ExplainStage>, index_name: &mut Option<String>) {
    stages.push(to_explain_stage(stage));
    if index_name.is_none() && stage_name(stage) == "IXSCAN" {
        if let Some(n) = stage.get("indexName").and_then(Value::as_str) {
            *index_name = Some(n.to_string());
        }
    }
    if let Some(input) = stage.get("inputStage").and_then(Value::as_object) {
        walk(input, stages, index_name);
    }
    if let Some(inputs) = stage.get("inputStages").and_then(Value::as_array) {
        for s in inputs.iter().filter_map(Value::as_object) {
            walk(s, stages, index_name);
        }
    }
}

/// Depth-first from the execution root, then reversed so it reads in execution order.
fn flatten_execution_stages(root: Option<&Map<String, Value>>) -> (Vec<ExplainStage>, Option<String>) {
    let mut stages = Vec::new();
    let mut index_name = None;
    if let Some(r) = root {
        walk(r, &mut stages, &mut index_name);
    }
    stages.reverse();
    (stages, index_name)
}

fn empty_summary() -> ExplainSummary {
    ExplainSummary {
        verdict: ExplainVerdict::Unrecognized,
        index_name: None,
        stages: Vec::new(),
        total_time_ms: None,
        total_docs_examined: None,
        total_docs_returned: None,
    }
}

fn build_summary(
    exec_root: Option<&Map<String, Value>>,
    execution_stats: &Map<String, Value>,
    trailing: Vec<ExplainStage>,
) -> ExplainSummary {
    let (mut stages, index_name) = flatten_execution_stages(exec_root);
    if stages.is_empty() {
        return empty_summary();
    }
    let examined = num(execution_stats, "totalDocsExamined");
    let returned = num(execution_stats, "nReturned");
    let has = |n: &str| stages.iter().any(|s| s.name == n);
    let collscan = has("COLLSCAN");
    let is_ixscan = !collscan && has("IXSCAN");
    let inefficient = is_ixscan
        && matches!((examined, returned), (Some(e), Some(r)) if e > INEFFICIENT_MIN_DOCS_EXAMINED && e > r * INEFFICIENT_RATIO);
    let verdict = if collscan {
        ExplainVerdict::Collscan
    } else if is_ixscan {
        if inefficient {
            ExplainVerdict::IxscanInefficient
        } else {
            ExplainVerdict::Ixscan
        }
    } else {
        ExplainVerdict::Other
    };
    stages.extend(trailing);
    ExplainSummary {
        verdict,
        index_name: if matches!(verdict, ExplainVerdict::Ixscan | ExplainVerdict::IxscanInefficient) { index_name } else { None },
        stages,
        total_time_ms: num(execution_stats, "executionTimeMillis"),
        total_docs_examined: examined,
        total_docs_returned: returned,
    }
}

pub fn summarize_explain(raw: &Value) -> ExplainSummary {
    let Some(doc) = raw.as_object() else { return empty_summary() };
    // find-shape: queryPlanner + executionStats at the top level.
    if doc.contains_key("queryPlanner") {
        let Some(stats) = doc.get("executionStats").and_then(Value::as_object) else { return empty_summary() };
        return build_summary(stats.get("executionStages").and_then(Value::as_object), stats, Vec::new());
    }
    // aggregate-shape: the first `$cursor` element carries the stats; later ones are pipeline stages.
    if let Some(arr) = doc.get("stages").and_then(Value::as_array) {
        let mut cursor_stats: Option<&Map<String, Value>> = None;
        let mut trailing = Vec::new();
        for stage in arr.iter().filter_map(Value::as_object) {
            let cursor = stage.get("$cursor").and_then(Value::as_object);
            if let (Some(c), None) = (cursor, cursor_stats) {
                // JS: `cursorExecutionStats = asObj(...)` may stay null and a later $cursor retries.
                cursor_stats = c.get("executionStats").and_then(Value::as_object);
                continue;
            }
            if cursor_stats.is_some() {
                if let Some(op) = stage.keys().find(|k| k.starts_with('$')) {
                    trailing.push(ExplainStage {
                        name: op.clone(),
                        n_returned: num(stage, "nReturned"),
                        docs_examined: None,
                        keys_examined: None,
                        execution_time_ms: num(stage, "executionTimeMillisEstimate"),
                    });
                }
            }
        }
        if let Some(stats) = cursor_stats {
            return build_summary(stats.get("executionStages").and_then(Value::as_object), stats, trailing);
        }
    }
    empty_summary()
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExplainFlowRow {
    pub name: String,
    pub keys: Option<f64>,
    /// Documents this step handled (examined, or returned when nothing was examined).
    pub docs: Option<f64>,
    pub returned: Option<f64>,
    pub ms: Option<f64>,
    /// Bar width relative to the busiest step, 0–100.
    pub width_pct: f64,
    pub slowest: bool,
}

/// JS `Math.round` (halves toward +∞).
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// The plan as a top-to-bottom flow of documents.
pub fn explain_flow(s: &ExplainSummary) -> Vec<ExplainFlowRow> {
    let docs_of = |st: &ExplainStage| st.docs_examined.or(st.n_returned).or(st.keys_examined);
    let max = s.stages.iter().fold(0f64, |mx, st| mx.max(docs_of(st).unwrap_or(0.0)));
    let mut slow_idx = None;
    let mut slow_ms = -1.0;
    for (i, st) in s.stages.iter().enumerate() {
        if let Some(ms) = st.execution_time_ms.filter(|&ms| ms > slow_ms) {
            slow_ms = ms;
            slow_idx = Some(i);
        }
    }
    s.stages
        .iter()
        .enumerate()
        .map(|(i, st)| {
            let docs = docs_of(st);
            ExplainFlowRow {
                name: st.name.clone(),
                keys: st.keys_examined,
                docs,
                returned: st.n_returned,
                ms: st.execution_time_ms,
                width_pct: match docs {
                    Some(d) if max > 0.0 => js_round(d / max * 1000.0) / 10.0,
                    _ => 0.0,
                },
                slowest: slow_idx == Some(i),
            }
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Efficiency {
    pub returned: f64,
    pub examined: f64,
    /// Percent, one decimal.
    pub pct: f64,
}

/// How much of what was read came back; `None` when unknown.
pub fn efficiency(s: &ExplainSummary) -> Option<Efficiency> {
    let (examined, returned) = (s.total_docs_examined?, s.total_docs_returned?);
    (examined > 0.0).then(|| Efficiency { returned, examined, pct: js_round(returned / examined * 1000.0) / 10.0 })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExplainAdvice {
    CreateIndex,
    MoveMatchFirst,
    InMemorySort,
}

impl ExplainAdvice {
    /// The i18n key used by 0.6.0.
    pub fn key(self) -> &'static str {
        match self {
            ExplainAdvice::CreateIndex => "create_index",
            ExplainAdvice::MoveMatchFirst => "move_match_first",
            ExplainAdvice::InMemorySort => "in_memory_sort",
        }
    }
}

const RESHAPING: &[&str] = &["$group", "$project", "$unwind", "$addFields", "$set", "$lookup", "$replaceRoot"];

/// Concrete things to try, most useful first. `pipeline_stage_names` = the pipeline's operator
/// names in order (only names were used by 0.6.0), `None` for a find.
pub fn explain_advice<S: AsRef<str>>(s: &ExplainSummary, pipeline_stage_names: Option<&[S]>) -> Vec<ExplainAdvice> {
    let mut out = Vec::new();
    if matches!(s.verdict, ExplainVerdict::Collscan | ExplainVerdict::IxscanInefficient) {
        out.push(ExplainAdvice::CreateIndex);
    }
    if let Some(p) = pipeline_stage_names {
        if let Some(first) = p.iter().position(|n| RESHAPING.contains(&n.as_ref())) {
            if p[first + 1..].iter().any(|n| n.as_ref() == "$match") {
                out.push(ExplainAdvice::MoveMatchFirst);
            }
        }
    }
    if s.stages.iter().any(|st| st.name == "SORT") {
        out.push(ExplainAdvice::InMemorySort);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn names(s: &ExplainSummary) -> Vec<&str> {
        s.stages.iter().map(|x| x.name.as_str()).collect()
    }

    #[test]
    fn find_shape_collscan() {
        let raw = json!({
            "queryPlanner": { "winningPlan": { "stage": "COLLSCAN" } },
            "executionStats": {
                "nReturned": { "$numberInt": "42" },
                "executionTimeMillis": { "$numberInt": "12" },
                "totalKeysExamined": { "$numberInt": "0" },
                "totalDocsExamined": { "$numberInt": "10000" },
                "executionStages": {
                    "stage": "COLLSCAN",
                    "nReturned": { "$numberInt": "42" },
                    "executionTimeMillisEstimate": { "$numberInt": "10" },
                    "docsExamined": { "$numberInt": "10000" }
                }
            }
        });
        let s = summarize_explain(&raw);
        assert_eq!(s.verdict, ExplainVerdict::Collscan);
        assert_eq!(s.index_name, None);
        assert_eq!(
            s.stages,
            vec![ExplainStage {
                name: "COLLSCAN".into(),
                n_returned: Some(42.0),
                docs_examined: Some(10000.0),
                keys_examined: None,
                execution_time_ms: Some(10.0)
            }]
        );
        assert_eq!((s.total_time_ms, s.total_docs_examined, s.total_docs_returned), (Some(12.0), Some(10000.0), Some(42.0)));
    }

    #[test]
    fn find_shape_ixscan_reverses_input_stage_order() {
        let raw = json!({
            "queryPlanner": { "winningPlan": { "stage": "FETCH" } },
            "executionStats": {
                "nReturned": { "$numberInt": "3" }, "executionTimeMillis": { "$numberInt": "2" },
                "totalDocsExamined": { "$numberInt": "3" },
                "executionStages": {
                    "stage": "FETCH", "nReturned": { "$numberInt": "3" },
                    "executionTimeMillisEstimate": { "$numberInt": "2" }, "docsExamined": { "$numberInt": "3" },
                    "inputStage": {
                        "stage": "IXSCAN", "nReturned": { "$numberInt": "3" },
                        "executionTimeMillisEstimate": { "$numberInt": "1" }, "keysExamined": { "$numberInt": "3" },
                        "indexName": "status_1"
                    }
                }
            }
        });
        let s = summarize_explain(&raw);
        assert_eq!(s.verdict, ExplainVerdict::Ixscan);
        assert_eq!(s.index_name.as_deref(), Some("status_1"));
        assert_eq!(names(&s), ["IXSCAN", "FETCH"]);
    }

    #[test]
    fn aggregate_cursor_shape_appends_trailing_stage_names() {
        let raw = json!({ "stages": [
            { "$cursor": {
                "queryPlanner": { "winningPlan": { "stage": "COLLSCAN" } },
                "executionStats": {
                    "nReturned": { "$numberInt": "5" }, "executionTimeMillis": { "$numberInt": "8" },
                    "totalDocsExamined": { "$numberInt": "500" },
                    "executionStages": {
                        "stage": "COLLSCAN", "nReturned": { "$numberInt": "5" },
                        "executionTimeMillisEstimate": { "$numberInt": "7" }, "docsExamined": { "$numberInt": "500" }
                    }
                }
            } },
            { "$group": { "_id": "$status" } }
        ] });
        let s = summarize_explain(&raw);
        assert_eq!(s.verdict, ExplainVerdict::Collscan);
        assert_eq!(names(&s), ["COLLSCAN", "$group"]);
        assert_eq!(
            s.stages[1],
            ExplainStage { name: "$group".into(), n_returned: None, docs_examined: None, keys_examined: None, execution_time_ms: None }
        );
    }

    #[test]
    fn sharded_explain_is_unrecognized() {
        let s = summarize_explain(&json!({ "shards": [{ "host": "a" }] }));
        assert_eq!(s.verdict, ExplainVerdict::Unrecognized);
        assert!(s.stages.is_empty());
    }

    #[test]
    fn malformed_or_empty_input_is_unrecognized() {
        for v in [Value::Null, json!("not an object"), json!({})] {
            assert_eq!(summarize_explain(&v).verdict, ExplainVerdict::Unrecognized);
        }
    }

    fn fetch_ixscan(returned: &str, examined: &str, ix_returned: &str) -> Value {
        json!({
            "queryPlanner": { "winningPlan": { "stage": "FETCH" } },
            "executionStats": {
                "nReturned": { "$numberInt": returned }, "executionTimeMillis": { "$numberInt": "40" },
                "totalDocsExamined": { "$numberInt": examined },
                "executionStages": {
                    "stage": "FETCH", "nReturned": { "$numberInt": returned },
                    "executionTimeMillisEstimate": { "$numberInt": "40" }, "docsExamined": { "$numberInt": examined },
                    "inputStage": { "stage": "IXSCAN", "nReturned": { "$numberInt": ix_returned }, "indexName": "status_1" }
                }
            }
        })
    }

    #[test]
    fn ixscan_examining_far_more_than_returned_is_inefficient() {
        let s = summarize_explain(&fetch_ixscan("10", "5000", "5000"));
        assert_eq!(s.verdict, ExplainVerdict::IxscanInefficient);
        assert_eq!(s.index_name.as_deref(), Some("status_1"));
    }

    #[test]
    fn ixscan_above_ratio_but_below_the_floor_stays_ixscan() {
        assert_eq!(summarize_explain(&fetch_ixscan("1", "50", "50")).verdict, ExplainVerdict::Ixscan);
    }

    #[test]
    fn ixscan_close_to_returned_stays_ixscan() {
        assert_eq!(summarize_explain(&fetch_ixscan("150", "160", "160")).verdict, ExplainVerdict::Ixscan);
    }

    #[test]
    fn idhack_is_other() {
        let raw = json!({
            "queryPlanner": { "winningPlan": { "stage": "IDHACK" } },
            "executionStats": {
                "nReturned": { "$numberInt": "1" }, "executionTimeMillis": { "$numberInt": "0" },
                "totalDocsExamined": { "$numberInt": "1" },
                "executionStages": { "stage": "IDHACK", "nReturned": { "$numberInt": "1" },
                    "executionTimeMillisEstimate": { "$numberInt": "0" }, "docsExamined": { "$numberInt": "1" } }
            }
        });
        assert_eq!(summarize_explain(&raw).verdict, ExplainVerdict::Other);
    }

    fn agg_explain() -> Value {
        json!({ "stages": [
            { "$cursor": { "executionStats": { "executionTimeMillis": 40, "totalDocsExamined": 48213, "nReturned": 120,
                "executionStages": { "stage": "PROJECTION_SIMPLE", "nReturned": 120, "executionTimeMillisEstimate": 39,
                    "inputStage": { "stage": "COLLSCAN", "nReturned": 120, "docsExamined": 48213, "executionTimeMillisEstimate": 38 } } } } },
            { "$group": { "_id": "$tier" }, "nReturned": 3, "executionTimeMillisEstimate": 41 },
            { "$sort": { "sortKey": { "count": -1 } }, "nReturned": 3, "executionTimeMillisEstimate": 41 }
        ] })
    }

    #[test]
    fn aggregate_trailing_stages_carry_their_numbers() {
        let s = summarize_explain(&agg_explain());
        assert_eq!(names(&s), ["COLLSCAN", "PROJECTION_SIMPLE", "$group", "$sort"]);
        assert_eq!((s.stages[2].n_returned, s.stages[2].execution_time_ms), (Some(3.0), Some(41.0)));
    }

    #[test]
    fn flow_rows_scale_by_documents_and_mark_the_slowest() {
        let rows = explain_flow(&summarize_explain(&agg_explain()));
        assert_eq!(
            (rows[0].name.as_str(), rows[0].docs, rows[0].returned, rows[0].width_pct),
            ("COLLSCAN", Some(48213.0), Some(120.0), 100.0)
        );
        assert!(rows[2].width_pct < 1.0);
        let slow: Vec<_> = rows.iter().filter(|r| r.slowest).map(|r| r.name.as_str()).collect();
        assert_eq!(slow, ["$group"]);
    }

    #[test]
    fn efficiency_is_returned_over_examined() {
        let s = summarize_explain(&agg_explain());
        assert_eq!(efficiency(&s), Some(Efficiency { returned: 120.0, examined: 48213.0, pct: 0.2 }));
        assert_eq!(efficiency(&ExplainSummary { total_docs_examined: Some(0.0), ..s }), None);
    }

    #[test]
    fn advice_index_match_after_group_in_memory_sort() {
        let s = summarize_explain(&agg_explain());
        let keys = |a: Vec<ExplainAdvice>| a.into_iter().map(ExplainAdvice::key).collect::<Vec<_>>();
        assert_eq!(keys(explain_advice(&s, Some(&["$group", "$match"]))), ["create_index", "move_match_first"]);
        let mut sorted = ExplainSummary { verdict: ExplainVerdict::Ixscan, ..s };
        sorted.stages.push(ExplainStage {
            name: "SORT".into(),
            n_returned: Some(1.0),
            docs_examined: None,
            keys_examined: None,
            execution_time_ms: Some(1.0),
        });
        assert_eq!(keys(explain_advice::<&str>(&sorted, None)), ["in_memory_sort"]);
    }
}

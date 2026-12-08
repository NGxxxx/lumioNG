//! Explain plan → what `ExplainPane` shows (port of the view half of `ExplainPane.svelte`).

use lumio_domain::explain_plan::{efficiency, explain_advice, explain_flow, ExplainAdvice, ExplainSummary, ExplainVerdict};

use crate::msg::msg;
use crate::{FlowRow, Msg};

/// `toLocaleString("en-US")` of a count (`—` when unknown): thousands separated by commas.
pub fn fmt(n: Option<f64>) -> String {
    let Some(n) = n else { return "—".to_string() };
    if n.fract() != 0.0 || !n.is_finite() {
        return format!("{n}");
    }
    let digits = format!("{}", n.abs() as u64);
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0.0 {
        out.insert(0, '-');
    }
    out
}

pub fn verdict_key(s: &ExplainSummary) -> &'static str {
    match s.verdict {
        ExplainVerdict::Collscan => "collscan",
        ExplainVerdict::Ixscan => "ixscan",
        ExplainVerdict::IxscanInefficient => "ixscan-inefficient",
        ExplainVerdict::Other => "other",
        ExplainVerdict::Unrecognized => "unrecognized",
    }
}

pub fn verdict_text(s: &ExplainSummary) -> Msg {
    let name = s.index_name.clone().unwrap_or_default();
    match s.verdict {
        ExplainVerdict::Collscan => msg("explain_pane_verdict_collscan", &[]),
        ExplainVerdict::IxscanInefficient => msg("explain_pane_verdict_ixscan_inefficient", &[&name]),
        ExplainVerdict::Ixscan => msg("explain_pane_verdict_ixscan", &[&name]),
        ExplainVerdict::Other => msg("explain_pane_verdict_other", &[s.stages.first().map_or("", |st| st.name.as_str())]),
        ExplainVerdict::Unrecognized => msg("explain_pane_verdict_unrecognized", &[]),
    }
}

pub fn total_time(s: &ExplainSummary) -> String {
    s.total_time_ms.map(|ms| format!("{ms} ms")).unwrap_or_default()
}

/// Examined, returned and percent of the efficiency line (`None` when unknown).
pub fn efficiency_parts(s: &ExplainSummary) -> Option<(String, String, String)> {
    efficiency(s).map(|e| (fmt(Some(e.examined)), fmt(Some(e.returned)), format!("{}", e.pct)))
}

pub fn flow(s: &ExplainSummary) -> Vec<FlowRow> {
    explain_flow(s)
        .into_iter()
        .map(|r| FlowRow {
            name: r.name.into(),
            slowest: r.slowest,
            keys: r.keys.map(|k| fmt(Some(k))).unwrap_or_default().into(),
            docs: r.docs.map(|k| fmt(Some(k))).unwrap_or_default().into(),
            returned: r.returned.map(|k| fmt(Some(k))).unwrap_or_default().into(),
            ms: r.ms.map(|m| format!("{m}")).unwrap_or_default().into(),
            width: (r.width_pct / 100.0) as f32,
        })
        .collect()
}

/// Advice lines and whether "Move $match first" is offered. "Create an index" is only said when
/// there is no suggested index to show (as 0.6.0).
pub fn advice(s: &ExplainSummary, pipeline: Option<&[String]>, has_suggestion: bool) -> (Vec<Msg>, bool) {
    let mut out = Vec::new();
    let mut can_move = false;
    for a in explain_advice(s, pipeline) {
        match a {
            ExplainAdvice::MoveMatchFirst => {
                can_move = true;
                out.push(msg("explain_advice_move_match_first", &[]));
            }
            ExplainAdvice::InMemorySort => out.push(msg("explain_advice_in_memory_sort", &[])),
            ExplainAdvice::CreateIndex if !has_suggestion => out.push(msg("explain_advice_create_index", &[])),
            ExplainAdvice::CreateIndex => {}
        }
    }
    (out, can_move)
}

/// "N% fewer documents examined" after creating the suggested index.
pub fn improvement(before: &ExplainSummary, after: &ExplainSummary) -> Option<i64> {
    let (b, a) = (before.total_docs_examined?, after.total_docs_examined?);
    (b > 0.0).then(|| ((b - a) / b * 100.0).round() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumio_domain::explain_plan::summarize_explain;
    use serde_json::json;

    fn collscan(examined: i64) -> ExplainSummary {
        summarize_explain(&json!({
            "queryPlanner": { "winningPlan": { "stage": "COLLSCAN" } },
            "executionStats": { "executionTimeMillis": 12, "totalDocsExamined": examined, "nReturned": 5,
                "executionStages": { "stage": "COLLSCAN", "nReturned": 5, "docsExamined": examined, "executionTimeMillisEstimate": 12 } }
        }))
    }

    // ExplainPane.test.ts
    #[test]
    fn a_collection_scan_shows_its_verdict_flow_and_advice() {
        let s = collscan(1000);
        assert_eq!(verdict_key(&s), "collscan");
        assert_eq!(verdict_text(&s).key, "explain_pane_verdict_collscan");
        assert_eq!(total_time(&s), "12 ms");
        let f = flow(&s);
        assert_eq!(f.len(), 1);
        assert_eq!((f[0].name.as_str(), f[0].docs.as_str()), ("COLLSCAN", "1,000"));
        let (lines, can_move) = advice(&s, None, false);
        assert!(lines.iter().any(|m| m.key == "explain_advice_create_index"));
        assert!(!can_move);
        let (lines, _) = advice(&s, None, true);
        assert!(!lines.iter().any(|m| m.key == "explain_advice_create_index"), "the suggestion replaces the generic advice");
        assert_eq!(improvement(&collscan(1000), &collscan(10)), Some(99));
        assert_eq!((fmt(Some(1234567.0)), fmt(Some(12.0)), fmt(None)), ("1,234,567".into(), "12".into(), "—".into()));
        assert_eq!(efficiency_parts(&s), Some(("1,000".into(), "5".into(), "0.5".into())));
    }
}

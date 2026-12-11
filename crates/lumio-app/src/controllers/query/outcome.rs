//! Pure mapping of a script outcome to what a query tab shows (port of the result half of
//! `scriptRun.svelte.ts` + `scriptOutcome.ts` usage): display mode, value text, the paged recipe,
//! the history outcome. No Slint, no I/O — the Mongosh-compat gate test renders every example
//! through these functions.

use lumio_core::script::outcome::{ResultDisplay, ScriptOutcome};
use lumio_core::services::import_export::ExportSource;
use lumio_domain::query_history::{HistoryOutcome, OutcomeKind};
use lumio_domain::script_outcome::{display_mode, DisplayMode, ResultKind};
use serde_json::Value;

/// A pure find() / aggregate() cursor result, paged straight from the server (`cursorQuery`).
#[derive(Debug, Clone, PartialEq)]
pub struct Recipe {
    /// "find" | "agg".
    pub kind: String,
    pub db: String,
    pub coll: String,
    pub query: String,
    pub sort: Option<String>,
    pub projection: Option<String>,
    pub base_skip: i64,
    pub fixed_limit: Option<i64>,
}

impl Recipe {
    /// What "All results to file…" streams: the run's find (projection and skip kept) or pipeline
    /// (with the cursor's skip), so the file holds the rows the grid pages through.
    pub fn export_source(&self) -> ExportSource {
        let skip = self.base_skip.max(0) as u64;
        if self.kind == "agg" {
            ExportSource { pipeline: Some(self.query.clone()), skip, ..Default::default() }
        } else {
            ExportSource { skip, ..ExportSource::find(Some(self.query.clone()), self.sort.clone(), self.projection.clone()) }
        }
    }
}

/// What the result area shows for an outcome.
#[derive(Debug, Clone, PartialEq)]
pub enum Shown {
    /// Rows already in the outcome (grid).
    Rows(Vec<String>),
    /// Rows to fetch page by page.
    Paged(Recipe),
    /// A single value or a write acknowledgement, as pretty JSON text.
    Text(String),
    Nothing,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rendered {
    pub mode: DisplayMode,
    pub shown: Shown,
    pub capped: bool,
    pub error: Option<String>,
}

pub fn result_kind(r: &ResultDisplay) -> ResultKind {
    match r {
        ResultDisplay::Docs { .. } => ResultKind::Docs,
        ResultDisplay::CursorQuery { .. } => ResultKind::CursorQuery,
        ResultDisplay::Value { .. } => ResultKind::Value,
        ResultDisplay::Ack { .. } => ResultKind::Ack,
        ResultDisplay::None => ResultKind::None,
    }
}

/// Canonical ExtJSON text pretty-printed for the value / ack view (unparseable text as is).
pub fn pretty(json: &str) -> String {
    serde_json::from_str::<Value>(json).ok().and_then(|v| serde_json::to_string_pretty(&v).ok()).unwrap_or_else(|| json.to_string())
}

pub fn render(o: &ScriptOutcome) -> Rendered {
    let mode = display_mode(result_kind(&o.result), o.provenance.is_some());
    let shown = match &o.result {
        ResultDisplay::Docs { rows } => Shown::Rows(rows.clone()),
        ResultDisplay::CursorQuery { cursor_kind, db, coll, query, sort, projection, base_skip, fixed_limit } => Shown::Paged(Recipe {
            kind: cursor_kind.clone(),
            db: db.clone(),
            coll: coll.clone(),
            query: query.clone(),
            sort: sort.clone(),
            projection: projection.clone(),
            base_skip: *base_skip,
            fixed_limit: *fixed_limit,
        }),
        ResultDisplay::Value { json } | ResultDisplay::Ack { json } => Shown::Text(pretty(json)),
        ResultDisplay::None => Shown::Nothing,
    };
    Rendered { mode, shown, capped: o.capped, error: o.error.clone() }
}

/// `scriptRun.ackCount`: the first count-like field of a write acknowledgement.
pub fn ack_count(json: &str) -> Option<f64> {
    let v: Value = serde_json::from_str(json).ok()?;
    for k in ["modifiedCount", "deletedCount", "insertedCount", "upsertedCount", "nModified", "n"] {
        match v.get(k) {
            Some(Value::Number(n)) => return n.as_f64(),
            Some(Value::Object(o)) => {
                if let Some(s) = o.get("$numberInt").or_else(|| o.get("$numberLong")).and_then(Value::as_str) {
                    return s.parse().ok();
                }
            }
            _ => {}
        }
    }
    None
}

/// The history entry's outcome of a finished run (`recordHistory`).
pub fn history_outcome(error: Option<&str>, ack: Option<&str>, total: usize) -> HistoryOutcome {
    if let Some(e) = error {
        return HistoryOutcome { kind: OutcomeKind::Error, n: None, message: Some(e.lines().next().unwrap_or("").to_string()) };
    }
    if let Some(a) = ack {
        return HistoryOutcome { kind: OutcomeKind::Modified, n: ack_count(a), message: None };
    }
    HistoryOutcome { kind: OutcomeKind::Docs, n: Some(total as f64), message: None }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumio_core::script::outcome::Provenance;

    fn outcome(result: ResultDisplay, prov: bool) -> ScriptOutcome {
        ScriptOutcome {
            console: vec![],
            result,
            provenance: prov.then(|| Provenance { db: "d".into(), coll: "c".into() }),
            reshaped: false,
            capped: false,
            error: None,
            explain_hint: None,
        }
    }

    #[test]
    fn every_result_kind_renders() {
        let r = render(&outcome(ResultDisplay::Docs { rows: vec![r#"{"a":1}"#.into()] }, true));
        assert_eq!((r.mode, r.shown), (DisplayMode::GridEditable, Shown::Rows(vec![r#"{"a":1}"#.into()])));
        let r = render(&outcome(ResultDisplay::Docs { rows: vec![] }, false));
        assert_eq!(r.mode, DisplayMode::GridReadonly);
        let q = ResultDisplay::CursorQuery {
            cursor_kind: "find".into(),
            db: "d".into(),
            coll: "c".into(),
            query: "{}".into(),
            sort: None,
            projection: None,
            base_skip: 0,
            fixed_limit: Some(5),
        };
        let r = render(&outcome(q, true));
        assert!(matches!(r.shown, Shown::Paged(Recipe { ref kind, fixed_limit: Some(5), .. }) if kind == "find"));
        let r = render(&outcome(ResultDisplay::Value { json: r#"{"n":{"$numberInt":"3"}}"#.into() }, false));
        assert_eq!(r.mode, DisplayMode::Value);
        assert_eq!(r.shown, Shown::Text("{\n  \"n\": {\n    \"$numberInt\": \"3\"\n  }\n}".into()));
        let r = render(&outcome(ResultDisplay::Ack { json: r#"{"acknowledged":true}"#.into() }, false));
        assert_eq!(r.mode, DisplayMode::Ack);
        assert_eq!(render(&outcome(ResultDisplay::None, false)).shown, Shown::Nothing);
    }

    #[test]
    fn export_sources_keep_the_runs_projection_skip_and_pipeline() {
        let find = Recipe {
            kind: "find".into(),
            db: "d".into(),
            coll: "c".into(),
            query: r#"{"a":1}"#.into(),
            sort: Some(r#"{"b":-1}"#.into()),
            projection: Some(r#"{"name":1}"#.into()),
            base_skip: 7,
            fixed_limit: None,
        };
        let s = find.export_source();
        assert_eq!((s.filter.as_deref(), s.sort.as_deref(), s.projection.as_deref(), s.skip, s.pipeline), (Some(r#"{"a":1}"#), Some(r#"{"b":-1}"#), Some(r#"{"name":1}"#), 7, None));
        let agg = Recipe { kind: "agg".into(), query: r#"[{"$group":{"_id":"$k"}}]"#.into(), sort: None, projection: None, base_skip: 2, ..find };
        let s = agg.export_source();
        assert_eq!((s.pipeline.as_deref(), s.skip, s.filter), (Some(r#"[{"$group":{"_id":"$k"}}]"#), 2, None));
    }

    #[test]
    fn ack_counts_read_plain_and_extjson_numbers() {
        assert_eq!(ack_count(r#"{"acknowledged":true,"modifiedCount":3}"#), Some(3.0));
        assert_eq!(ack_count(r#"{"deletedCount":{"$numberInt":"7"}}"#), Some(7.0));
        assert_eq!(ack_count(r#"{"insertedId":1}"#), None);
        assert_eq!(ack_count("nope"), None);
    }

    #[test]
    fn history_outcomes_follow_the_0_6_0_rules() {
        let e = history_outcome(Some("SyntaxError: x\n at y"), None, 0);
        assert_eq!((e.kind, e.message.as_deref()), (OutcomeKind::Error, Some("SyntaxError: x")));
        let m = history_outcome(None, Some(r#"{"modifiedCount":2}"#), 0);
        assert_eq!((m.kind, m.n), (OutcomeKind::Modified, Some(2.0)));
        let d = history_outcome(None, None, 12);
        assert_eq!((d.kind, d.n), (OutcomeKind::Docs, Some(12.0)));
    }
}

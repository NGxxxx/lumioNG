//! Export Wizard helpers: target selection, filenames, progress, column projection.
//! Port of `exportPlan.ts` (its `ExportWizardInput` type is UI state, left to the app).

use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::doc::Doc;
use crate::extjson::BsonType;
use crate::js_compat::stringify;
use crate::schema::get_by_path;

/// Stable key for a (db, coll) pair: the JSON-encoded tuple, unambiguous for any names.
pub fn target_key(db: &str, coll: &str) -> String {
    stringify(&Value::from(vec![db, coll]))
}

/// Case-insensitive substring match; a blank query matches everything.
pub fn matches_filter(text: &str, query: &str) -> bool {
    let q = crate::js::trim(query).to_lowercase();
    q.is_empty() || text.to_lowercase().contains(&q)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickDb {
    pub name: String,
    pub collections: Vec<String>,
}

/// The picker tree narrowed by `query`: a database whose name matches keeps all its collections;
/// otherwise only matching collections stay, and databases left empty are dropped.
pub fn filter_pick_tree(databases: &[PickDb], query: &str) -> Vec<PickDb> {
    if crate::js::trim(query).is_empty() {
        return databases.to_vec();
    }
    databases
        .iter()
        .map(|d| {
            if matches_filter(&d.name, query) {
                d.clone()
            } else {
                PickDb {
                    name: d.name.clone(),
                    collections: d.collections.iter().filter(|c| matches_filter(c, query)).cloned().collect(),
                }
            }
        })
        .filter(|d| !d.collections.is_empty())
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportTarget {
    pub db: String,
    pub coll: String,
}

/// Checked (db, coll) pairs in tree order; `checked` holds [`target_key`] values.
pub fn build_targets(databases: &[PickDb], checked: &HashSet<String>) -> Vec<ExportTarget> {
    databases
        .iter()
        .flat_map(|d| d.collections.iter().map(move |c| (d, c)))
        .filter(|(d, c)| checked.contains(&target_key(&d.name, c)))
        .map(|(d, c)| ExportTarget { db: d.name.clone(), coll: c.clone() })
        .collect()
}

/// Output file basename for one collection.
pub fn export_file_name(db: &str, coll: &str, ext: &str) -> String {
    format!("{db}.{coll}.{ext}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProgressRow {
    pub done: u64,
    /// `None` = unknown total.
    pub total: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
    /// Rounded percent; `None` (indeterminate) when any row's total is unknown; 0 when total is 0.
    pub percent: Option<u64>,
}

pub fn aggregate_progress(rows: &[ProgressRow]) -> Progress {
    let done = rows.iter().map(|r| r.done).sum();
    let total = rows.iter().map(|r| r.total.unwrap_or(0)).sum();
    let percent = if rows.iter().any(|r| r.total.is_none()) {
        None
    } else if total == 0 {
        Some(0)
    } else {
        // JS Math.round: halves round up.
        Some((done as f64 / total as f64 * 100.0 + 0.5).floor() as u64)
    };
    Progress { done, total, percent }
}

/// Exclusion projection (ExtJSON text) for unchecked columns; drops `_id` when unchecked.
/// `None` = nothing to exclude.
pub fn build_export_projection<S: AsRef<str>>(all_columns: &[S], selected: &[S]) -> Option<String> {
    let sel: HashSet<&str> = selected.iter().map(AsRef::as_ref).collect();
    let mut obj = Map::new();
    for p in all_columns.iter().map(AsRef::as_ref) {
        if p != "_id" && !sel.contains(p) {
            obj.insert(p.to_string(), Value::from(0));
        }
    }
    if !sel.contains("_id") {
        obj.insert("_id".into(), Value::from(0));
    }
    (!obj.is_empty()).then(|| stringify(&Value::Object(obj)))
}

/// Rebuild each doc with only the selected dot-paths (missing paths skipped).
pub fn pick_columns<S: AsRef<str>>(docs: &[Doc], paths: &[S]) -> Vec<Doc> {
    docs.iter()
        .map(|d| {
            let mut out = Doc::new();
            for p in paths.iter().map(AsRef::as_ref) {
                let Some(v) = get_by_path(d, p) else { continue };
                let segs: Vec<&str> = p.split('.').collect();
                let mut cur = &mut out;
                for s in &segs[..segs.len() - 1] {
                    if !cur.get(*s).is_some_and(Value::is_object) {
                        cur.insert(s.to_string(), Value::Object(Map::new()));
                    }
                    cur = cur.get_mut(*s).and_then(Value::as_object_mut).expect("object just ensured");
                }
                cur.insert(segs[segs.len() - 1].to_string(), v.clone());
            }
            out
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LossyFormat {
    Csv,
    Sql,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportColumn {
    pub path: String,
    pub ty: Option<BsonType>,
}

/// Distinct fields written as JSON text: CSV = array/object leaf columns (CSV flattens);
/// SQL = distinct top-level fields that are nested or array/object (SQL does not flatten).
pub fn count_lossy_export_fields(selected: &[ExportColumn], format: LossyFormat) -> usize {
    let lossy = |c: &ExportColumn| matches!(c.ty, Some(BsonType::Array | BsonType::Object));
    match format {
        LossyFormat::Csv => selected.iter().filter(|c| lossy(c)).count(),
        LossyFormat::Sql => selected
            .iter()
            .filter(|c| c.path.contains('.') || lossy(c))
            .map(|c| c.path.split('.').next().unwrap_or(""))
            .collect::<HashSet<_>>()
            .len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dbs() -> Vec<PickDb> {
        vec![
            PickDb { name: "shop".into(), collections: vec!["users".into(), "orders".into()] },
            PickDb { name: "logs".into(), collections: vec!["events".into()] },
        ]
    }
    fn t(db: &str, coll: &str) -> ExportTarget {
        ExportTarget { db: db.into(), coll: coll.into() }
    }
    fn doc(v: Value) -> Doc {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn build_targets_in_tree_order() {
        let checked = HashSet::from([target_key("shop", "orders"), target_key("logs", "events")]);
        assert_eq!(build_targets(&dbs(), &checked), [t("shop", "orders"), t("logs", "events")]);
    }
    #[test]
    fn build_targets_empty_when_nothing_checked() {
        assert!(build_targets(&dbs(), &HashSet::new()).is_empty());
    }
    #[test]
    fn export_file_name_joins() {
        assert_eq!(export_file_name("shop", "users", "json"), "shop.users.json");
    }

    fn row(done: u64, total: Option<u64>) -> ProgressRow {
        ProgressRow { done, total }
    }
    #[test]
    fn aggregate_progress_sums_and_computes_percent() {
        assert_eq!(aggregate_progress(&[row(5, Some(10)), row(5, Some(10))]), Progress { done: 10, total: 20, percent: Some(50) });
    }
    #[test]
    fn aggregate_progress_is_indeterminate_with_an_unknown_total() {
        assert_eq!(aggregate_progress(&[row(5, Some(10)), row(7, None)]), Progress { done: 12, total: 10, percent: None });
    }
    #[test]
    fn aggregate_progress_is_0_when_total_is_0() {
        assert_eq!(aggregate_progress(&[row(0, Some(0))]), Progress { done: 0, total: 0, percent: Some(0) });
    }

    #[test]
    fn projection_excludes_unchecked_columns() {
        assert_eq!(build_export_projection(&["_id", "a", "b"], &["_id", "a"]).as_deref(), Some(r#"{"b":0}"#));
    }
    #[test]
    fn projection_drops_id_when_unchecked() {
        assert_eq!(build_export_projection(&["_id", "a"], &["a"]).as_deref(), Some(r#"{"_id":0}"#));
    }
    #[test]
    fn projection_none_when_everything_selected() {
        assert_eq!(build_export_projection(&["_id", "a"], &["_id", "a"]), None);
    }

    #[test]
    fn pick_columns_keeps_selected_paths_re_nesting() {
        let docs = [doc(json!({"_id": 1, "a": {"b": 2, "c": 3}, "d": 4}))];
        assert_eq!(pick_columns(&docs, &["_id", "a.b"]), [doc(json!({"_id": 1, "a": {"b": 2}}))]);
    }
    #[test]
    fn pick_columns_skips_missing_fields() {
        assert_eq!(pick_columns(&[doc(json!({"_id": 1}))], &["_id", "x"]), [doc(json!({"_id": 1}))]);
    }
    #[test]
    fn pick_columns_keeps_two_siblings_under_one_parent() {
        assert_eq!(pick_columns(&[doc(json!({"a": {"b": 1, "c": 2, "d": 3}}))], &["a.b", "a.c"]), [doc(json!({"a": {"b": 1, "c": 2}}))]);
    }

    fn col(path: &str, ty: BsonType) -> ExportColumn {
        ExportColumn { path: path.into(), ty: Some(ty) }
    }
    #[test]
    fn csv_counts_only_an_array_leaf() {
        let cols = [col("_id", BsonType::ObjectId), col("tags", BsonType::Array), col("address.city", BsonType::String)];
        assert_eq!(count_lossy_export_fields(&cols, LossyFormat::Csv), 1);
    }
    #[test]
    fn sql_counts_a_dotted_parent_once() {
        let cols = [col("address.city", BsonType::String), col("address.zip", BsonType::Int)];
        assert_eq!(count_lossy_export_fields(&cols, LossyFormat::Sql), 1);
    }
    #[test]
    fn sql_counts_an_undotted_array_leaf() {
        assert_eq!(count_lossy_export_fields(&[col("tags", BsonType::Array)], LossyFormat::Sql), 1);
    }
    #[test]
    fn csv_shows_nothing_lossy_for_dotted_columns() {
        let cols = [col("address.city", BsonType::String), col("address.zip", BsonType::Int)];
        assert_eq!(count_lossy_export_fields(&cols, LossyFormat::Csv), 0);
    }
    #[test]
    fn zero_when_nothing_selected_is_lossy() {
        let cols = [col("name", BsonType::String)];
        assert_eq!(count_lossy_export_fields(&cols, LossyFormat::Csv), 0);
        assert_eq!(count_lossy_export_fields(&cols, LossyFormat::Sql), 0);
    }

    fn pick_dbs() -> Vec<PickDb> {
        let p = |n: &str, cs: &[&str]| PickDb { name: n.into(), collections: cs.iter().map(|c| c.to_string()).collect() };
        vec![p("shop", &["orders", "users", "order_items"]), p("logs", &["events", "audit"]), p("Orders_archive", &["y2024"])]
    }
    #[test]
    fn filter_pick_tree_returns_the_tree_untouched_for_a_blank_query() {
        assert_eq!(filter_pick_tree(&pick_dbs(), "  "), pick_dbs());
    }
    #[test]
    fn filter_pick_tree_keeps_matching_collections_and_databases() {
        let p = |n: &str, cs: &[&str]| PickDb { name: n.into(), collections: cs.iter().map(|c| c.to_string()).collect() };
        assert_eq!(filter_pick_tree(&pick_dbs(), "ORDER"), [p("shop", &["orders", "order_items"]), p("Orders_archive", &["y2024"])]);
        assert_eq!(filter_pick_tree(&pick_dbs(), "logs"), [p("logs", &["events", "audit"])]);
        assert!(filter_pick_tree(&pick_dbs(), "nothing").is_empty());
    }
    #[test]
    fn matches_filter_is_trimmed_case_insensitive_substring() {
        assert!(matches_filter("customer.Email", " email "));
        assert!(!matches_filter("name", "x"));
    }
}

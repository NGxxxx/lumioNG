//! Undo entries: conflict detection, inverse update, labels. Port of `undo.ts`.
use serde_json::{json, Map, Value};

use crate::doc::Doc;
use crate::js::{js_string, js_to_number, stringify};
use crate::schema::get_by_path;

/// An undoable write, tagged with where it happened.
#[derive(Debug, Clone, PartialEq)]
pub struct UndoEntry {
    pub id: u64,
    pub session_id: String,
    pub db: String,
    pub coll: String,
    /// Epoch ms.
    pub at: i64,
    pub kind: UndoKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum UndoKind {
    Replace { before: Doc, after: Doc },
    Cell(CellUndo),
    Insert { doc: Doc },
    Delete { docs: Vec<Doc> },
}

/// A single-cell edit; `None` = the field was (or became) missing.
#[derive(Debug, Clone, PartialEq)]
pub struct CellUndo {
    pub id_json: String,
    pub path: String,
    pub before: Option<Value>,
    pub after: Option<Value>,
}

const NUM_KEYS: [&str; 4] = ["$numberDouble", "$numberInt", "$numberLong", "$numberDecimal"];

/// Numeric value of a plain number or a single-key ExtJSON number wrapper.
fn num_of(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Object(o) if o.len() == 1 => {
            let (k, x) = o.iter().next()?;
            if !NUM_KEYS.contains(&k.as_str()) {
                return None;
            }
            let n = js_to_number(&js_string(x));
            (!n.is_nan()).then_some(n)
        }
        _ => None,
    }
}

fn same_map(a: &Map<String, Value>, b: &Map<String, Value>) -> bool {
    a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| same(v, w)))
}

/// Structural equality for ExtJSON: key order is irrelevant and numbers compare by value across
/// representations (the server re-reads `{"$numberDouble":"2"}` as `"2.0"`, a bare `5` as `{"$numberInt":"5"}`).
fn same(a: &Value, b: &Value) -> bool {
    if let Some(na) = num_of(a) {
        return num_of(b) == Some(na);
    }
    match (a, b) {
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        (Value::Object(x), Value::Object(y)) => same_map(x, y),
        _ => a == b,
    }
}

fn same_opt(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => same(x, y),
        _ => false,
    }
}

/// True when the document no longer looks the way the edit left it, so undoing would overwrite
/// someone else's change. `current: None` = the document is gone.
pub fn has_conflict(entry: &UndoEntry, current: Option<&Doc>) -> bool {
    match (&entry.kind, current) {
        (UndoKind::Delete { .. }, _) => false,
        (_, None) => true,
        (UndoKind::Replace { after, .. }, Some(c)) => !same_map(c, after),
        (UndoKind::Cell(cell), Some(c)) => !same_opt(get_by_path(c, &cell.path), cell.after.as_ref()),
        (UndoKind::Insert { doc }, Some(c)) => !same_map(c, doc),
    }
}

/// Update document (ExtJSON text) that restores a cell edit: `$set` the old value, or `$unset`
/// when the field did not exist (`null` is a real value).
pub fn inverse_update(cell: &CellUndo) -> String {
    let doc = match &cell.before {
        None => json!({ "$unset": { cell.path.as_str(): "" } }),
        Some(b) => json!({ "$set": { cell.path.as_str(): b } }),
    };
    stringify(&doc)
}

/// Message key + document count for the undo toast / list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoDescription {
    pub key: &'static str,
    pub count: usize,
    pub path: Option<String>,
}

pub fn describe_undo(entry: &UndoEntry) -> UndoDescription {
    let d = |key, count| UndoDescription { key, count, path: None };
    match &entry.kind {
        UndoKind::Cell(c) => UndoDescription { key: "undo_cell", count: 1, path: Some(c.path.clone()) },
        UndoKind::Replace { .. } => d("undo_replace", 1),
        UndoKind::Insert { .. } => d("undo_insert", 1),
        UndoKind::Delete { docs } => d("undo_delete", docs.len()),
    }
}

/// Approximate text bytes an entry keeps (see [`crate::change_events::doc_weight`]).
pub fn undo_weight(e: &UndoEntry) -> usize {
    use crate::change_events::{doc_weight, value_weight};
    match &e.kind {
        UndoKind::Replace { before, after } => doc_weight(before) + doc_weight(after),
        UndoKind::Cell(c) => c.id_json.len() + c.path.len() + [&c.before, &c.after].iter().map(|v| v.as_ref().map_or(0, value_weight)).sum::<usize>(),
        UndoKind::Insert { doc } => doc_weight(doc),
        UndoKind::Delete { docs } => docs.iter().map(doc_weight).sum(),
    }
}

/// Keeps the newest entries (`entries` is newest first) within `max_count` and `max_bytes` of
/// [`undo_weight`]; the newest one is always kept.
pub fn cap_entries(entries: &mut Vec<UndoEntry>, max_count: usize, max_bytes: usize) {
    let mut total = 0;
    let keep = entries
        .iter()
        .take(max_count.max(1))
        .position(|e| {
            total += undo_weight(e);
            total > max_bytes
        })
        .map_or(entries.len().min(max_count.max(1)), |i| i.max(1));
    entries.truncate(keep);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_entries_by_count_and_weight_keeping_the_newest() {
        let del = |n: usize| entry(UndoKind::Delete { docs: vec![doc(json!({ "s": "x".repeat(n) }))] });
        let w = undo_weight(&del(100));
        let mut v: Vec<UndoEntry> = (0..5).map(|_| del(100)).collect();
        cap_entries(&mut v, 3, usize::MAX);
        assert_eq!(v.len(), 3);
        cap_entries(&mut v, 10, w * 2);
        assert_eq!(v.len(), 2);
        let mut v = vec![del(10_000), del(100)];
        cap_entries(&mut v, 10, w);
        assert_eq!(v.len(), 1, "the newest stays even over the budget");
        let mut v: Vec<UndoEntry> = Vec::new();
        cap_entries(&mut v, 10, 0);
        assert!(v.is_empty());
    }

    fn doc(v: Value) -> Doc {
        v.as_object().unwrap().clone()
    }
    fn entry(kind: UndoKind) -> UndoEntry {
        UndoEntry { id: 1, session_id: "s".into(), db: "d".into(), coll: "c".into(), at: 0, kind }
    }
    fn cell_at(before: Option<Value>, after: Option<Value>, path: &str) -> UndoEntry {
        entry(UndoKind::Cell(CellUndo {
            id_json: r#"{"$oid":"652f0a1b2c3d4e5f60718293"}"#.into(),
            path: path.into(),
            before,
            after,
        }))
    }
    fn cell(before: Option<Value>, after: Option<Value>) -> UndoEntry {
        cell_at(before, after, "a.b")
    }
    fn cell_of(e: &UndoEntry) -> &CellUndo {
        match &e.kind {
            UndoKind::Cell(c) => c,
            _ => unreachable!(),
        }
    }
    fn parsed(s: String) -> Value {
        serde_json::from_str(&s).unwrap()
    }

    #[test]
    fn replace_conflict_when_current_differs() {
        let e = entry(UndoKind::Replace { before: doc(json!({"_id": 1, "n": 1})), after: doc(json!({"_id": 1, "n": 2})) });
        assert!(!has_conflict(&e, Some(&doc(json!({"_id": 1, "n": 2})))));
        assert!(has_conflict(&e, Some(&doc(json!({"_id": 1, "n": 3})))));
        assert!(has_conflict(&e, None));
    }
    #[test]
    fn replace_key_order_irrelevant() {
        let e = entry(UndoKind::Replace { before: doc(json!({"_id": 1})), after: doc(json!({"a": 1, "b": {"x": 1, "y": 2}})) });
        assert!(!has_conflict(&e, Some(&doc(json!({"b": {"y": 2, "x": 1}, "a": 1})))));
    }
    #[test]
    fn cell_compares_value_at_path() {
        let e = cell(Some(json!(1)), Some(json!(2)));
        assert!(!has_conflict(&e, Some(&doc(json!({"a": {"b": 2}, "other": 9})))));
        assert!(has_conflict(&e, Some(&doc(json!({"a": {"b": 5}})))));
        assert!(has_conflict(&e, None));
    }
    #[test]
    fn cell_missing_after_matches_missing_path() {
        assert!(!has_conflict(&cell(Some(json!(1)), None), Some(&doc(json!({"a": {}})))));
        assert!(has_conflict(&cell(Some(json!(1)), None), Some(&doc(json!({"a": {"b": 1}})))));
    }
    #[test]
    fn insert_conflict_when_changed_or_gone() {
        let e = entry(UndoKind::Insert { doc: doc(json!({"_id": 1, "n": 1})) });
        assert!(!has_conflict(&e, Some(&doc(json!({"_id": 1, "n": 1})))));
        assert!(has_conflict(&e, Some(&doc(json!({"_id": 1, "n": 2})))));
        assert!(has_conflict(&e, None));
    }
    #[test]
    fn delete_never_conflicts() {
        let e = entry(UndoKind::Delete { docs: vec![doc(json!({"_id": 1}))] });
        assert!(!has_conflict(&e, None));
        assert!(!has_conflict(&e, Some(&doc(json!({"_id": 1})))));
    }

    #[test]
    fn inverse_sets_previous_value() {
        let e = cell(Some(json!({"$numberLong": "9007199254740993"})), Some(json!(2)));
        assert_eq!(parsed(inverse_update(cell_of(&e))), json!({"$set": {"a.b": {"$numberLong": "9007199254740993"}}}));
    }
    #[test]
    fn inverse_unsets_when_no_previous() {
        assert_eq!(parsed(inverse_update(cell_of(&cell(None, Some(json!(2)))))), json!({"$unset": {"a.b": ""}}));
    }
    #[test]
    fn inverse_null_is_a_value() {
        assert_eq!(parsed(inverse_update(cell_of(&cell(Some(Value::Null), Some(json!(2)))))), json!({"$set": {"a.b": null}}));
    }

    #[test]
    fn describe_key_and_count() {
        let d = |key, count| UndoDescription { key, count, path: None };
        assert_eq!(describe_undo(&entry(UndoKind::Replace { before: Doc::new(), after: Doc::new() })), d("undo_replace", 1));
        let c = describe_undo(&cell(Some(json!(1)), Some(json!(2))));
        assert_eq!((c.key, c.count), ("undo_cell", 1));
        assert!(c.path.is_some());
        assert_eq!(describe_undo(&entry(UndoKind::Insert { doc: Doc::new() })), d("undo_insert", 1));
        assert_eq!(describe_undo(&entry(UndoKind::Delete { docs: vec![Doc::new(), Doc::new(), Doc::new()] })), d("undo_delete", 3));
    }
    #[test]
    fn numbers_compare_by_value_across_representations() {
        let e = cell_at(Some(json!(1)), Some(json!({"$numberDouble": "2"})), "n");
        assert!(!has_conflict(&e, Some(&doc(json!({"_id": 1, "n": {"$numberDouble": "2.0"}})))));
        assert!(has_conflict(&e, Some(&doc(json!({"_id": 1, "n": {"$numberDouble": "3"}})))));
        let r = entry(UndoKind::Insert { doc: doc(json!({"_id": 1, "n": 5})) });
        assert!(!has_conflict(&r, Some(&doc(json!({"_id": {"$numberInt": "1"}, "n": {"$numberInt": "5"}})))));
    }
}

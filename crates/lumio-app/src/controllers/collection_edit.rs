//! Editing helpers of a collection tab (0.6.0 `cellEdit*`, `pendingEdits`, `collectionEdits`,
//! `deleteFlow`, `undo` stores): what the edit dialog starts with, how its text becomes a value,
//! the write requests for staged edits / deletes, the undo entry of a committed edit (the stack
//! itself is app-wide: `controllers/undo.rs`).

use lumio_domain::celledit::{build_set_update, commit_modal_value, is_inline_editable, is_modal_editable, rebuild_value, seed_modal_edit_text};
use lumio_domain::extjson::clipboard_text_of;
use lumio_domain::pending_edits::PendingEdit;
use lumio_domain::undo::{CellUndo, UndoKind};
use serde_json::{json, Value};

/// How a cell is edited.
#[derive(Debug, Clone, PartialEq)]
pub enum EditKind {
    /// Single-line text rebuilt with the original's BSON type (`rebuild_value`).
    Inline,
    /// Multi-line text: a long string, or an object / array as JSON (`commit_modal_value`).
    Modal,
    /// A missing field: the text becomes a string.
    NewString,
}

/// The dialog's start text and kind; `None` when the cell cannot be edited (`_id`, dates, binary…).
pub fn edit_seed(path: &str, value: Option<&Value>) -> Option<(String, EditKind)> {
    let key = path.rsplit('.').next().unwrap_or(path);
    if path == "_id" {
        return None;
    }
    match value {
        None => Some((String::new(), EditKind::NewString)),
        Some(v) if is_modal_editable(key, v) => Some((seed_modal_edit_text(v), EditKind::Modal)),
        Some(v) if is_inline_editable(key, v) => Some((clipboard_text_of(v), EditKind::Inline)),
        Some(_) => None,
    }
}

/// The value typed in the dialog; `Err` = message key.
pub fn edit_value(original: Option<&Value>, kind: &EditKind, text: &str) -> Result<Value, &'static str> {
    match (kind, original) {
        (EditKind::Modal, Some(o)) => commit_modal_value(o, text),
        (EditKind::Inline, Some(o)) => rebuild_value(o, text),
        _ => Ok(Value::String(text.to_string())),
    }
}

/// `{"_id": <id>}` for a Canonical ExtJSON `_id` text.
pub fn id_filter(id_json: &str) -> Option<String> {
    let id: Value = serde_json::from_str(id_json).ok()?;
    Some(json!({ "_id": id }).to_string())
}

/// `{"_id": {"$in": [ids…]}}`.
pub fn ids_filter(ids: &[String]) -> Option<String> {
    let ids: Option<Vec<Value>> = ids.iter().map(|i| serde_json::from_str(i).ok()).collect();
    Some(json!({ "_id": { "$in": ids? } }).to_string())
}

/// The `update_one` of a staged edit: `(filter, update)`.
pub fn commit_request(e: &PendingEdit) -> Option<(String, String)> {
    Some((id_filter(&e.id_json)?, build_set_update(&e.path, &e.after)))
}

/// The cell undo entry of a committed edit.
pub fn cell_undo(e: &PendingEdit) -> UndoKind {
    UndoKind::Cell(CellUndo { id_json: e.id_json.clone(), path: e.path.clone(), before: e.before.clone(), after: Some(e.after.clone()) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_seed_and_value_keep_the_bson_type() {
        let n = json!({ "$numberInt": "5" });
        let (text, kind) = edit_seed("qty", Some(&n)).unwrap();
        assert_eq!((text.as_str(), &kind), ("5", &EditKind::Inline));
        assert_eq!(edit_value(Some(&n), &kind, "7").unwrap(), json!({ "$numberInt": "7" }));
        assert!(edit_value(Some(&n), &kind, "x").is_err());
        let obj = json!({ "a": 1 });
        let (text, kind) = edit_seed("meta", Some(&obj)).unwrap();
        assert_eq!(kind, EditKind::Modal);
        assert!(text.contains("\"a\""));
        assert_eq!(edit_value(Some(&obj), &kind, r#"[1]"#).unwrap(), json!([1]));
        assert_eq!(edit_seed("_id", Some(&json!(1))), None);
        assert_eq!(edit_seed("at", Some(&json!({ "$date": { "$numberLong": "0" } }))), None);
        assert_eq!(edit_seed("new", None), Some((String::new(), EditKind::NewString)));
        assert_eq!(edit_value(None, &EditKind::NewString, "x").unwrap(), json!("x"));
    }

    #[test]
    fn write_requests() {
        let e = PendingEdit { id_json: r#"{"$oid":"64b000000000000000000001"}"#.into(), path: "a.b".into(), before: Some(json!(1)), after: json!(2) };
        let (f, u) = commit_request(&e).unwrap();
        assert_eq!(f, r#"{"_id":{"$oid":"64b000000000000000000001"}}"#);
        assert_eq!(u, r#"{"$set":{"a.b":2}}"#);
        let UndoKind::Cell(c) = cell_undo(&e) else { panic!() };
        assert_eq!((c.before, c.after), (Some(json!(1)), Some(json!(2))));
        assert_eq!(ids_filter(&["1".into(), "\"x\"".into()]).unwrap(), r#"{"_id":{"$in":[1,"x"]}}"#);
    }
}

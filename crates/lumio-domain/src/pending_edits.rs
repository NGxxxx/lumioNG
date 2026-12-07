//! Staged (uncommitted) cell edits. Port of `pendingEdits.ts`.
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::celledit::set_by_path;
use crate::doc::Doc;
use crate::docid::id_json;
use crate::js_compat::stringify;

/// A cell edit waiting for Commit: `before` is the value when first staged (`None` = the field
/// was missing), `after` the latest one.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingEdit {
    /// Canonical ExtJSON of the document's `_id`.
    pub id_json: String,
    pub path: String,
    pub before: Option<Value>,
    pub after: Value,
}

/// Key of one cell (`id` + NUL + `path`), for highlight sets.
pub fn pending_key(id: &str, path: &str) -> String {
    format!("{id}\u{0}{path}")
}

/// `JSON.stringify(a) === JSON.stringify(b)` (key order matters, `undefined` only equals itself).
fn same(a: Option<&Value>, b: Option<&Value>) -> bool {
    a.map(stringify) == b.map(stringify)
}

/// Add or update the edit for one cell. Re-editing keeps the first `before` and moves the cell to
/// the end (commit order = order of last edits); returning to `before` un-stages it.
pub fn stage_edit(list: &[PendingEdit], edit: PendingEdit) -> Vec<PendingEdit> {
    let prev = list.iter().position(|p| p.id_json == edit.id_json && p.path == edit.path);
    let mut rest: Vec<PendingEdit> = list.to_vec();
    let before = match prev {
        Some(i) => rest.remove(i).before,
        None => edit.before,
    };
    let merged = PendingEdit { before, ..edit };
    if !same(merged.before.as_ref(), Some(&merged.after)) {
        rest.push(merged);
    }
    rest
}

/// Documents with staged values applied. Borrowed (no copy at all) when nothing applies;
/// otherwise only matching documents are rebuilt.
pub fn overlay_pending<'a>(docs: &'a [Doc], list: &[PendingEdit]) -> Cow<'a, [Doc]> {
    if list.is_empty() {
        return Cow::Borrowed(docs);
    }
    let mut by_id: HashMap<&str, Vec<&PendingEdit>> = HashMap::new();
    for p in list {
        by_id.entry(p.id_json.as_str()).or_default().push(p);
    }
    let edits_of = |d: &Doc| id_json(d).and_then(|id| by_id.get(id.as_str()).cloned());
    if !docs.iter().any(|d| edits_of(d).is_some()) {
        return Cow::Borrowed(docs);
    }
    Cow::Owned(
        docs.iter()
            .map(|d| match edits_of(d) {
                None => d.clone(),
                Some(edits) => edits.iter().fold(d.clone(), |acc, p| set_by_path(&acc, &p.path, p.after.clone())),
            })
            .collect(),
    )
}

/// Set of `pending_key`s of the staged cells.
pub fn pending_keys(list: &[PendingEdit]) -> HashSet<String> {
    list.iter().map(|p| pending_key(&p.id_json, &p.path)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn e(id: &str, path: &str, before: Value, after: Value) -> PendingEdit {
        PendingEdit { id_json: id.into(), path: path.into(), before: Some(before), after }
    }
    fn docs(vs: Vec<Value>) -> Vec<Doc> {
        vs.into_iter().map(|v| v.as_object().unwrap().clone()).collect()
    }

    #[test]
    fn appends_new_edit() {
        assert_eq!(stage_edit(&[], e("1", "a", json!(1), json!(2))), [e("1", "a", json!(1), json!(2))]);
    }
    #[test]
    fn re_edit_keeps_original_and_moves_to_end() {
        let list = [e("1", "a", json!(1), json!(2)), e("2", "b", json!("x"), json!("y"))];
        assert_eq!(
            stage_edit(&list, e("1", "a", json!(2), json!(3))),
            [e("2", "b", json!("x"), json!("y")), e("1", "a", json!(1), json!(3))]
        );
    }
    #[test]
    fn back_to_original_unstages() {
        let list = [e("1", "a", json!({"$numberInt": "1"}), json!({"$numberInt": "2"}))];
        assert!(stage_edit(&list, e("1", "a", json!({"$numberInt": "2"}), json!({"$numberInt": "1"}))).is_empty());
    }
    #[test]
    fn noop_edit_not_staged() {
        assert!(stage_edit(&[], e("1", "a", json!("same"), json!("same"))).is_empty());
    }
    /// Rust borrows forbid mutating `list`; checked anyway for parity.
    #[test]
    fn never_mutates_input() {
        let list = [e("1", "a", json!(1), json!(2))];
        let _ = stage_edit(&list, e("1", "a", json!(2), json!(3)));
        assert_eq!(list, [e("1", "a", json!(1), json!(2))]);
    }

    /// TS also checks `out[1]` is the same object; Rust returns owned copies for unchanged docs
    /// inside a changed page, so equality is checked instead.
    #[test]
    fn overlay_applies_to_matching_docs_only() {
        let d = docs(vec![json!({"_id": 1, "a": 1, "n": {"x": 1}}), json!({"_id": 2, "a": 5})]);
        let out = overlay_pending(&d, &[e("1", "a", json!(1), json!(9)), e("1", "n.x", json!(1), json!(7))]);
        assert_eq!(out.as_ref(), docs(vec![json!({"_id": 1, "a": 9, "n": {"x": 7}}), json!({"_id": 2, "a": 5})]).as_slice());
        assert_eq!(out[1], d[1]);
        assert_eq!(d[0], docs(vec![json!({"_id": 1, "a": 1, "n": {"x": 1}})])[0]);
    }
    #[test]
    fn overlay_borrows_when_nothing_applies() {
        let d = docs(vec![json!({"_id": 1, "a": 1})]);
        assert!(matches!(overlay_pending(&d, &[]), Cow::Borrowed(_)));
        assert!(matches!(overlay_pending(&d, &[e("99", "a", json!(0), json!(1))]), Cow::Borrowed(_)));
    }
    #[test]
    fn overlay_matches_canonical_object_id() {
        let d = docs(vec![json!({"_id": {"$oid": "abc"}, "a": 1})]);
        let out = overlay_pending(&d, &[e(r#"{"$oid":"abc"}"#, "a", json!(1), json!(2))]);
        assert_eq!(out.as_ref(), docs(vec![json!({"_id": {"$oid": "abc"}, "a": 2})]).as_slice());
    }

    #[test]
    fn keys_are_id_plus_path() {
        let keys = pending_keys(&[e("1", "a", json!(0), json!(1)), e("2", "b.c", json!(0), json!(1))]);
        assert_eq!(keys, HashSet::from([pending_key("1", "a"), pending_key("2", "b.c")]));
    }
}

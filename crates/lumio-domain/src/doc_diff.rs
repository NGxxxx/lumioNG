//! Structural diff of two Canonical Extended JSON documents. Port of `docDiff.ts`.
//! Arrays compare by index, nested paths are dotted, key order is irrelevant, ExtJSON wrappers are
//! leaves (so Int 5 ≠ Long 5).
use serde_json::Value;

use crate::doc::Doc;
use crate::extjson::container_kind;
use crate::js_compat::stringify;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Removed,
    Changed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DocChange {
    pub path: String,
    pub kind: ChangeKind,
    pub before: Option<Value>,
    pub after: Option<Value>,
}

/// JS-equality of two leaves after key sorting: numbers compare by value (`1` = `1.0`, as in JS),
/// objects ignore key order.
fn equal_leaf(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x == y || x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| equal_leaf(p, q)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| equal_leaf(v, w)))
        }
        _ => a == b,
    }
}

fn join(path: &str, k: &str) -> String {
    if path.is_empty() {
        k.to_string()
    } else {
        format!("{path}.{k}")
    }
}

fn change(path: &str, kind: ChangeKind, before: Option<&Value>, after: Option<&Value>) -> DocChange {
    DocChange { path: path.to_string(), kind, before: before.cloned(), after: after.cloned() }
}

fn walk(before: &Value, after: &Value, path: &str, out: &mut Vec<DocChange>) {
    let bk = container_kind(before);
    if bk.is_some() && bk == container_kind(after) {
        match (before, after) {
            (Value::Object(b), Value::Object(a)) => walk_objects(b, a, path, out),
            (Value::Array(b), Value::Array(a)) => walk_entries(
                b.iter().enumerate().map(|(i, v)| (i.to_string(), v)),
                |k| k.parse::<usize>().ok().and_then(|i| a.get(i)),
                a.iter().enumerate().map(|(i, v)| (i.to_string(), v)),
                |k| k.parse::<usize>().is_ok_and(|i| i < b.len()),
                path,
                out,
            ),
            _ => {}
        }
        return;
    }
    if container_kind(before).is_none() && container_kind(after).is_none() && equal_leaf(before, after) {
        return;
    }
    out.push(change(path, ChangeKind::Changed, Some(before), Some(after)));
}

fn walk_objects(b: &Doc, a: &Doc, path: &str, out: &mut Vec<DocChange>) {
    walk_entries(
        b.iter().map(|(k, v)| (k.clone(), v)),
        |k| a.get(k),
        a.iter().map(|(k, v)| (k.clone(), v)),
        |k| b.contains_key(k),
        path,
        out,
    );
}

/// Removed/changed keys in `before` order, then keys new in `after`.
fn walk_entries<'a>(
    before: impl Iterator<Item = (String, &'a Value)>,
    after_get: impl Fn(&str) -> Option<&'a Value>,
    after: impl Iterator<Item = (String, &'a Value)>,
    in_before: impl Fn(&str) -> bool,
    path: &str,
    out: &mut Vec<DocChange>,
) {
    for (k, bv) in before {
        match after_get(&k) {
            None => out.push(change(&join(path, &k), ChangeKind::Removed, Some(bv), None)),
            Some(av) => walk(bv, av, &join(path, &k), out),
        }
    }
    for (k, av) in after {
        if !in_before(&k) {
            out.push(change(&join(path, &k), ChangeKind::Added, None, Some(av)));
        }
    }
}

/// Structural diff of two documents.
pub fn diff_docs(before: &Doc, after: &Doc) -> Vec<DocChange> {
    let mut out = Vec::new();
    walk_objects(before, after, "", &mut out);
    out
}

fn js_json(v: Option<&Value>) -> String {
    v.map_or_else(|| "undefined".to_string(), stringify)
}

/// One-line rendering of a change for the save-confirmation list.
pub fn format_change(c: &DocChange) -> String {
    match c.kind {
        ChangeKind::Added => format!("+ {}: {}", c.path, js_json(c.after.as_ref())),
        ChangeKind::Removed => format!("− {}", c.path),
        ChangeKind::Changed => format!("{}: {} → {}", c.path, js_json(c.before.as_ref()), js_json(c.after.as_ref())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn d(v: Value) -> Doc {
        v.as_object().unwrap().clone()
    }
    fn diff(a: Value, b: Value) -> Vec<DocChange> {
        diff_docs(&d(a), &d(b))
    }
    fn ch(path: &str, kind: ChangeKind, before: Option<Value>, after: Option<Value>) -> DocChange {
        DocChange { path: path.into(), kind, before, after }
    }
    fn paths(v: &[DocChange]) -> Vec<&str> {
        v.iter().map(|c| c.path.as_str()).collect()
    }

    #[test]
    fn identical_is_empty() {
        assert!(diff(json!({ "a": 1, "b": { "c": [1, 2] } }), json!({ "a": 1, "b": { "c": [1, 2] } })).is_empty());
    }

    #[test]
    fn scalar_change() {
        assert_eq!(
            diff(json!({ "status": "pending" }), json!({ "status": "shipped" })),
            vec![ch("status", ChangeKind::Changed, Some(json!("pending")), Some(json!("shipped")))]
        );
    }

    #[test]
    fn nested_path() {
        assert_eq!(paths(&diff(json!({ "customer": { "email": "a" } }), json!({ "customer": { "email": "b" } }))), ["customer.email"]);
    }

    #[test]
    fn array_element_by_index() {
        assert_eq!(
            diff(json!({ "items": [{ "qty": 1 }, { "qty": 1 }, { "qty": 1 }] }), json!({ "items": [{ "qty": 1 }, { "qty": 1 }, { "qty": 2 }] })),
            vec![ch("items.2.qty", ChangeKind::Changed, Some(json!(1)), Some(json!(2)))]
        );
    }

    #[test]
    fn array_grown_and_shrunk() {
        assert_eq!(
            diff(json!({ "items": [1, 2, 3] }), json!({ "items": [1, 2, 3, 4] })),
            vec![ch("items.3", ChangeKind::Added, None, Some(json!(4)))]
        );
        assert_eq!(
            diff(json!({ "items": [1, 2] }), json!({ "items": [1] })),
            vec![ch("items.1", ChangeKind::Removed, Some(json!(2)), None)]
        );
    }

    #[test]
    fn added_and_removed_keys() {
        assert_eq!(
            diff(json!({ "notes": "x" }), json!({ "giftWrap": true })),
            vec![ch("notes", ChangeKind::Removed, Some(json!("x")), None), ch("giftWrap", ChangeKind::Added, None, Some(json!(true)))]
        );
    }

    #[test]
    fn int_vs_long_is_a_change() {
        let r = diff(json!({ "n": { "$numberInt": "5" } }), json!({ "n": { "$numberLong": "5" } }));
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].path.as_str(), r[0].kind), ("n", ChangeKind::Changed));
    }

    #[test]
    fn key_order_only_is_empty() {
        assert!(diff(json!({ "a": 1, "b": 2 }), json!({ "b": 2, "a": 1 })).is_empty());
    }

    #[test]
    fn wrapper_is_a_leaf() {
        let r = diff(json!({ "total": { "$numberDecimal": "1.0" } }), json!({ "total": { "$numberDecimal": "2.0" } }));
        assert_eq!(paths(&r), ["total"]);
    }

    #[test]
    fn container_to_scalar_is_one_change() {
        assert_eq!(
            diff(json!({ "a": { "b": 1 } }), json!({ "a": 5 })),
            vec![ch("a", ChangeKind::Changed, Some(json!({ "b": 1 })), Some(json!(5)))]
        );
    }

    #[test]
    fn js_number_equality() {
        assert!(diff(json!({ "a": 1 }), json!({ "a": 1.0 })).is_empty());
    }

    #[test]
    fn format_each_kind() {
        assert_eq!(
            format_change(&ch("status", ChangeKind::Changed, Some(json!("pending")), Some(json!("shipped")))),
            "status: \"pending\" → \"shipped\""
        );
        assert_eq!(format_change(&ch("giftWrap", ChangeKind::Added, None, Some(json!(true)))), "+ giftWrap: true");
        assert_eq!(format_change(&ch("notes", ChangeKind::Removed, Some(json!("x")), None)), "− notes");
    }
}

//! Remembered grid layout per `session/db/collection`, stored in prefs.json under the 0.6.0 key
//! `lumio.gridLayout.v1` (one JSON object: namespace → layout). Port of `stores/gridLayout.ts`, same
//! format plus a new optional `order` field (column reorder is new, ruling 16) and the `"json"` mode
//! (the JSON view is new). Tolerant of bad data: malformed parts are dropped, a wrongly shaped entry
//! reads as "nothing saved".

use std::collections::BTreeMap;

use lumio_domain::grid::{SortDir, SortKey};
use serde_json::{json, Map, Value};

pub const LAYOUT_KEY: &str = "lumio.gridLayout.v1";

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SavedLayout {
    pub hidden: Vec<String>,
    pub pinned: Vec<String>,
    /// Only widths the user changed (0.6.0 kept only non-default widths too).
    pub widths: BTreeMap<String, f64>,
    pub sort: Vec<SortKey>,
    /// `"grid"` (Table), `"tree"` or `"json"`.
    pub mode: String,
    /// Display order of the columns (new; absent in 0.6.0 entries).
    pub order: Vec<String>,
}

/// The layout key of a collection tab (0.6.0 `layoutKey`).
pub fn layout_ns(session: &str, db: &str, coll: &str) -> String {
    format!("{session}/{db}/{coll}")
}

fn read_all(stored: Option<&str>) -> Map<String, Value> {
    match stored.and_then(|s| serde_json::from_str::<Value>(s).ok()) {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

fn strings(v: Option<&Value>) -> Option<Vec<String>> {
    v?.as_array()?.iter().map(|x| x.as_str().map(str::to_string)).collect()
}

/// The saved layout of `ns` in the stored prefs value, `None` when nothing usable is stored.
pub fn load_layout(stored: Option<&str>, ns: &str) -> Option<SavedLayout> {
    let all = read_all(stored);
    let e = all.get(ns)?.as_object()?;
    let hidden = strings(e.get("hidden"))?;
    let pinned = strings(e.get("pinned"))?;
    let mode = e.get("mode")?.as_str().filter(|m| matches!(*m, "grid" | "tree" | "json"))?.to_string();
    let widths = e
        .get("widths")
        .and_then(Value::as_object)
        .map(|w| w.iter().filter_map(|(k, v)| v.as_f64().filter(|n| *n > 0.0).map(|n| (k.clone(), n))).collect())
        .unwrap_or_default();
    let sort = e
        .get("sort")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|s| {
                    let path = s.get("path")?.as_str()?;
                    let dir = match s.get("dir")?.as_i64()? {
                        1 => SortDir::Asc,
                        -1 => SortDir::Desc,
                        _ => return None,
                    };
                    Some(SortKey { path: path.to_string(), dir })
                })
                .collect()
        })
        .unwrap_or_default();
    let order = strings(e.get("order")).unwrap_or_default();
    Some(SavedLayout { hidden, pinned, widths, sort, mode, order })
}

fn to_json(l: &SavedLayout) -> Value {
    json!({
        "hidden": l.hidden,
        "pinned": l.pinned,
        "widths": l.widths,
        "sort": l.sort.iter().map(|k| json!({ "path": k.path, "dir": k.dir.as_i32() })).collect::<Vec<_>>(),
        "mode": l.mode,
        "order": l.order,
    })
}

/// The new prefs value with `ns` set to `l` (other namespaces kept).
pub fn save_layout(stored: Option<&str>, ns: &str, l: &SavedLayout) -> String {
    let mut all = read_all(stored);
    all.insert(ns.to_string(), to_json(l));
    Value::Object(all).to_string()
}

/// The new prefs value without `ns`.
pub fn clear_layout(stored: Option<&str>, ns: &str) -> String {
    let mut all = read_all(stored);
    all.remove(ns);
    Value::Object(all).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l() -> SavedLayout {
        SavedLayout {
            hidden: vec!["a".into()],
            pinned: vec!["b".into()],
            widths: BTreeMap::from([("b".into(), 200.0)]),
            sort: vec![SortKey::desc("c")],
            mode: "tree".into(),
            order: vec![],
        }
    }

    #[test]
    fn saves_and_loads_per_namespace() {
        let stored = save_layout(None, "s/db/c1", &l());
        assert_eq!(load_layout(Some(&stored), "s/db/c1"), Some(l()));
        assert_eq!(load_layout(Some(&stored), "s/db/c2"), None);
    }

    #[test]
    fn clear_forgets_one_namespace() {
        let stored = save_layout(None, "x", &l());
        let stored = save_layout(Some(&stored), "y", &l());
        let stored = clear_layout(Some(&stored), "x");
        assert_eq!(load_layout(Some(&stored), "x"), None);
        assert_eq!(load_layout(Some(&stored), "y"), Some(l()));
    }

    #[test]
    fn corrupt_or_wrongly_shaped_storage_is_ignored() {
        assert_eq!(load_layout(Some("{oops"), "x"), None);
        let bad = r#"{"x":{"hidden":"a","pinned":[],"widths":{},"sort":[],"mode":"grid"}}"#;
        assert_eq!(load_layout(Some(bad), "x"), None);
        let partly = r#"{"x":{"hidden":[],"pinned":[],"widths":{"a":"wide"},"sort":[{"path":"a","dir":2}],"mode":"grid"}}"#;
        let want = SavedLayout { mode: "grid".into(), ..SavedLayout::default() };
        assert_eq!(load_layout(Some(partly), "x"), Some(want));
    }

    #[test]
    fn reads_0_6_0_entries_and_keeps_the_new_order_field() {
        // A 0.6.0 entry: no `order`.
        let old = r#"{"s/db/c":{"hidden":[],"pinned":["_id"],"widths":{"name":140},"sort":[{"path":"_id","dir":1}],"mode":"grid"}}"#;
        let got = load_layout(Some(old), "s/db/c").unwrap();
        assert!(got.order.is_empty());
        assert_eq!(got.sort, vec![SortKey::asc("_id")]);
        let with_order = SavedLayout { order: vec!["name".into(), "_id".into()], mode: "json".into(), ..got };
        let stored = save_layout(Some(old), "s/db/c", &with_order);
        assert_eq!(load_layout(Some(&stored), "s/db/c"), Some(with_order));
    }
}

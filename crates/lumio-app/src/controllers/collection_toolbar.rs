//! Collection toolbar helpers (0.6.0 `CollectionToolbar` + `collectionFilter` / `filterHistory` /
//! `viewPresets` stores): sort and projection text fields, and the prefs-backed filter history
//! (`lumio.filterHistory.v1`) and view presets (`lumio.viewPresets.v1`), same formats as 0.6.0.

use lumio_domain::filter::parse_filter;
use lumio_domain::filter_history::FilterHistoryEntry;
use lumio_domain::grid::{build_projection, SortDir, SortKey};
use lumio_domain::view_presets::{parse_presets, preset_to_json, ViewPreset};
use serde_json::{Map, Value};

pub const HISTORY_KEY: &str = "lumio.filterHistory.v1";
pub const PRESETS_KEY: &str = "lumio.viewPresets.v1";

/// Message keys of invalid sort / fields text (`po/extra.json`).
pub const ERR_SORT: &str = "app_sort_invalid";
pub const ERR_PROJECTION: &str = "app_projection_invalid";

/// The sort field's text for `keys` ("" = no sort). Unlike `build_sort` (the query), no `_id`
/// tie-breaker is added: the field shows what the user sorted by.
pub fn sort_text(keys: &[SortKey]) -> String {
    if keys.is_empty() {
        return String::new();
    }
    let m: Map<String, Value> = keys.iter().map(|k| (k.path.clone(), Value::from(k.dir.as_i32()))).collect();
    Value::Object(m).to_string()
}

/// The fields (projection) text for the hidden columns ("" = all fields).
pub fn projection_text(hidden: &[String]) -> String {
    build_projection(hidden.iter()).unwrap_or_default()
}

fn object(text: &str) -> Option<Map<String, Value>> {
    let json = parse_filter(text).ok()?;
    match serde_json::from_str::<Value>(&json).ok()? {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::Object(o) => ["$numberInt", "$numberLong", "$numberDouble"].iter().find_map(|k| o.get(*k)?.as_str()?.parse().ok()),
        _ => None,
    }
}

/// Sort text (JSON or mongosh literal, `{field: 1 | -1, …}`, key order kept) → sort keys.
pub fn parse_sort_text(text: &str) -> Result<Vec<SortKey>, &'static str> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let m = object(text).ok_or(ERR_SORT)?;
    m.iter()
        .map(|(k, v)| match number(v) {
            Some(1.0) => Ok(SortKey { path: k.clone(), dir: SortDir::Asc }),
            Some(-1.0) => Ok(SortKey { path: k.clone(), dir: SortDir::Desc }),
            _ => Err(ERR_SORT),
        })
        .collect()
}

/// Fields text → hidden columns. Only exclusions (`{field: 0}`) map onto the grid's hidden columns;
/// `_id` cannot be hidden (0.6.0 kept it locked).
pub fn parse_projection_text(text: &str) -> Result<Vec<String>, &'static str> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let m = object(text).ok_or(ERR_PROJECTION)?;
    m.iter()
        .map(|(k, v)| match number(v) {
            Some(n) if n == 0.0 && k != "_id" => Ok(k.clone()),
            _ => Err(ERR_PROJECTION),
        })
        .collect()
}

fn read_all(stored: Option<&str>) -> Map<String, Value> {
    match stored.and_then(|s| serde_json::from_str::<Value>(s).ok()) {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

pub fn load_history(stored: Option<&str>, ns: &str) -> Vec<FilterHistoryEntry> {
    read_all(stored).get(ns).and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default()
}

pub fn save_history(stored: Option<&str>, ns: &str, list: &[FilterHistoryEntry]) -> String {
    let mut all = read_all(stored);
    if list.is_empty() {
        all.remove(ns);
    } else {
        all.insert(ns.to_string(), serde_json::to_value(list).unwrap_or(Value::Null));
    }
    Value::Object(all).to_string()
}

pub fn load_presets(stored: Option<&str>, ns: &str) -> Vec<ViewPreset> {
    read_all(stored).get(ns).map(parse_presets).unwrap_or_default()
}

pub fn save_presets(stored: Option<&str>, ns: &str, list: &[ViewPreset]) -> String {
    let mut all = read_all(stored);
    if list.is_empty() {
        all.remove(ns);
    } else {
        all.insert(ns.to_string(), Value::Array(list.iter().map(preset_to_json).collect()));
    }
    Value::Object(all).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumio_domain::filter_history::push_filter;
    use lumio_domain::view_presets::{upsert_preset, ViewMode};

    #[test]
    fn sort_text_round_trips_and_accepts_mongosh() {
        let keys = vec![SortKey::desc("age"), SortKey::asc("_id")];
        assert_eq!(parse_sort_text(&sort_text(&keys)).unwrap(), keys);
        assert_eq!(parse_sort_text("{age: -1, name: 1}").unwrap(), vec![SortKey::desc("age"), SortKey::asc("name")]);
        assert_eq!(parse_sort_text("  ").unwrap(), vec![]);
        assert_eq!(parse_sort_text("{a: 2}"), Err(ERR_SORT));
        assert_eq!(parse_sort_text("[1]"), Err(ERR_SORT));
    }

    #[test]
    fn projection_text_is_exclusions_only() {
        let hidden = vec!["big".to_string(), "blob".to_string()];
        assert_eq!(parse_projection_text(&projection_text(&hidden)).unwrap(), hidden);
        assert_eq!(parse_projection_text("").unwrap(), Vec::<String>::new());
        assert_eq!(parse_projection_text("{name: 1}"), Err(ERR_PROJECTION));
        assert_eq!(parse_projection_text("{_id: 0}"), Err(ERR_PROJECTION));
    }

    #[test]
    fn history_is_kept_per_namespace_in_the_0_6_0_shape() {
        let list = push_filter(&[], r#"{"a": 1}"#, 5).unwrap();
        let stored = save_history(None, "s/db/c", &list);
        let v: Value = serde_json::from_str(&stored).unwrap();
        assert_eq!(v["s/db/c"][0]["text"], r#"{"a": 1}"#);
        assert_eq!(v["s/db/c"][0]["pinned"], false);
        assert_eq!(load_history(Some(&stored), "s/db/c"), list);
        assert!(load_history(Some(&stored), "other").is_empty());
        assert!(load_history(Some("{oops"), "s/db/c").is_empty());
        let cleared = save_history(Some(&stored), "s/db/c", &[]);
        assert_eq!(cleared, "{}");
    }

    #[test]
    fn presets_are_kept_per_namespace_and_removed_when_empty() {
        let p = ViewPreset { name: "Open".into(), filter: r#"{"open":true}"#.into(), sort: vec![], hidden: vec![], pinned: vec![], mode: ViewMode::Tree };
        let list = upsert_preset(&[], p.clone());
        let stored = save_presets(None, "x", &list);
        assert_eq!(load_presets(Some(&stored), "x"), vec![p]);
        assert_eq!(save_presets(Some(&stored), "x", &[]), "{}");
    }
}

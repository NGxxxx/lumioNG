//! Named views of one collection: filter plus grid layout (column widths excluded).
//! Port of `viewPresets.ts`. Stored presets arrive as JSON (`parse_presets`) and are written back
//! with `preset_to_json` in the same shape, so 0.6.0 data stays readable.
use serde_json::{json, Value};

use crate::grid::{SortDir, SortKey};
use crate::js::trim;
use crate::namespaces::locale_compare;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Grid,
    Tree,
}

impl ViewMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ViewMode::Grid => "grid",
            ViewMode::Tree => "tree",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewPreset {
    pub name: String,
    /// Canonical filter JSON, as applied.
    pub filter: String,
    pub sort: Vec<SortKey>,
    pub hidden: Vec<String>,
    pub pinned: Vec<String>,
    pub mode: ViewMode,
}

fn strings(v: Option<&Value>) -> Option<Vec<String>> {
    v?.as_array()?.iter().map(|x| x.as_str().map(String::from)).collect()
}

fn sort_key(v: &Value) -> Option<SortKey> {
    let path = v.get("path")?.as_str()?.to_string();
    let d = v.get("dir")?.as_f64()?;
    let dir = if d == 1.0 {
        SortDir::Asc
    } else if d == -1.0 {
        SortDir::Desc
    } else {
        return None;
    };
    Some(SortKey { path, dir })
}

fn preset(e: &Value) -> Option<ViewPreset> {
    let name = e.get("name")?.as_str()?;
    if trim(name).is_empty() {
        return None;
    }
    let filter = e.get("filter")?.as_str()?.to_string();
    let sort = e.get("sort")?.as_array()?.iter().map(sort_key).collect::<Option<Vec<_>>>()?;
    let hidden = strings(e.get("hidden"))?;
    let pinned = strings(e.get("pinned"))?;
    let mode = match e.get("mode")?.as_str()? {
        "grid" => ViewMode::Grid,
        "tree" => ViewMode::Tree,
        _ => return None,
    };
    Some(ViewPreset { name: name.to_string(), filter, sort, hidden, pinned, mode })
}

/// The valid presets in `raw` (stored data may be stale or hand-edited); malformed entries are dropped.
pub fn parse_presets(raw: &Value) -> Vec<ViewPreset> {
    raw.as_array().map_or_else(Vec::new, |a| a.iter().filter_map(preset).collect())
}

/// JSON shape of a preset (inverse of `parse_presets` for one entry).
pub fn preset_to_json(p: &ViewPreset) -> Value {
    let sort: Vec<Value> = p.sort.iter().map(|k| json!({ "path": k.path, "dir": k.dir.as_i32() })).collect();
    json!({ "name": p.name, "filter": p.filter, "sort": sort, "hidden": p.hidden, "pinned": p.pinned, "mode": p.mode.as_str() })
}

/// Adds the preset, replacing one with the same name (case-insensitive) in place; list stays name-sorted.
pub fn upsert_preset(list: &[ViewPreset], p: ViewPreset) -> Vec<ViewPreset> {
    let key = trim(&p.name).to_lowercase();
    let mut out: Vec<ViewPreset> = list.iter().filter(|x| trim(&x.name).to_lowercase() != key).cloned().collect();
    out.push(ViewPreset { name: trim(&p.name).to_string(), ..p });
    out.sort_by(|a, b| locale_compare(&a.name, &b.name));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(name: &str) -> ViewPreset {
        ViewPreset { name: name.into(), filter: "{}".into(), sort: vec![], hidden: vec![], pinned: vec![], mode: ViewMode::Grid }
    }

    #[test]
    fn keeps_valid_drops_malformed() {
        let raw = json!([
            { "name": "Active", "filter": "{\"status\":\"active\"}", "sort": [{ "path": "at", "dir": -1 }], "hidden": ["big"], "pinned": ["name"], "mode": "tree" },
            { "name": "", "filter": "{}", "sort": [], "hidden": [], "pinned": [], "mode": "grid" },
            { "name": "bad sort", "filter": "{}", "sort": [{ "path": "a", "dir": 2 }], "hidden": [], "pinned": [], "mode": "grid" },
            { "name": "bad mode", "filter": "{}", "sort": [], "hidden": [], "pinned": [], "mode": "card" },
            null,
            "junk"
        ]);
        let out = parse_presets(&raw);
        assert_eq!(
            out,
            vec![ViewPreset {
                name: "Active".into(),
                filter: "{\"status\":\"active\"}".into(),
                sort: vec![SortKey::desc("at")],
                hidden: vec!["big".into()],
                pinned: vec!["name".into()],
                mode: ViewMode::Tree,
            }]
        );
        assert_eq!(preset_to_json(&out[0]), raw[0]);
    }

    #[test]
    fn non_array_is_empty() {
        assert!(parse_presets(&Value::Null).is_empty());
        assert!(parse_presets(&json!({ "a": 1 })).is_empty());
    }

    #[test]
    fn adds_sorted_and_trims() {
        let names: Vec<String> = upsert_preset(&[p("b")], p("  a ")).into_iter().map(|x| x.name).collect();
        assert_eq!(names, ["a", "b"]);
    }

    #[test]
    fn replaces_same_name_ignoring_case() {
        let mut np = p("active");
        np.filter = "{\"x\":1}".into();
        let out = upsert_preset(&[p("Active"), p("Other")], np);
        let pairs: Vec<(&str, &str)> = out.iter().map(|x| (x.name.as_str(), x.filter.as_str())).collect();
        assert_eq!(pairs, [("active", "{\"x\":1}"), ("Other", "{}")]);
    }
}

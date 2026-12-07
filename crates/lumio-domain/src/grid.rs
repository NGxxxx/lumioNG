//! Grid helpers: sort keys (cycle, build), projection (port of `grid.ts`), plus the preview
//! app's `columns` / `cell_text`.
use serde_json::{Map, Value};

use crate::cell_preview::{preview_cell, DEFAULT_PREVIEW_MAX};

/// Sort direction (`1` asc / `-1` desc in the sort document).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortDir {
    Asc,
    Desc,
}

impl SortDir {
    pub fn as_i32(self) -> i32 {
        match self {
            SortDir::Asc => 1,
            SortDir::Desc => -1,
        }
    }
    pub fn flipped(self) -> Self {
        match self {
            SortDir::Asc => SortDir::Desc,
            SortDir::Desc => SortDir::Asc,
        }
    }
}

/// A sort key: dot-path + direction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortKey {
    pub path: String,
    pub dir: SortDir,
}

impl SortKey {
    pub fn asc(path: impl Into<String>) -> Self {
        SortKey { path: path.into(), dir: SortDir::Asc }
    }
    pub fn desc(path: impl Into<String>) -> Self {
        SortKey { path: path.into(), dir: SortDir::Desc }
    }
}

/// Header click: without shift, single-key none→asc→desc→none; with shift, append/cycle this key, others untouched.
pub fn cycle_sort(keys: &[SortKey], path: &str, shift: bool) -> Vec<SortKey> {
    if !shift {
        let only = match keys {
            [k] if k.path == path => Some(k.dir),
            _ => None,
        };
        return match only {
            Some(SortDir::Asc) => vec![SortKey::desc(path)],
            Some(SortDir::Desc) => vec![],
            None => vec![SortKey::asc(path)],
        };
    }
    match keys.iter().position(|k| k.path == path) {
        None => {
            let mut next = keys.to_vec();
            next.push(SortKey::asc(path));
            next
        }
        Some(i) if keys[i].dir == SortDir::Asc => {
            let mut next = keys.to_vec();
            next[i] = SortKey::desc(path);
            next
        }
        Some(_) => remove_sort_key(keys, path),
    }
}

/// Append an asc key for `path` unless already present.
pub fn add_sort_key(keys: &[SortKey], path: &str) -> Vec<SortKey> {
    let mut next = keys.to_vec();
    if !keys.iter().any(|k| k.path == path) {
        next.push(SortKey::asc(path));
    }
    next
}

/// Flip the direction of `path`'s key; no-op when absent.
pub fn toggle_sort_dir(keys: &[SortKey], path: &str) -> Vec<SortKey> {
    keys.iter()
        .map(|k| if k.path == path { SortKey { path: k.path.clone(), dir: k.dir.flipped() } } else { k.clone() })
        .collect()
}

/// Remove `path`'s key; no-op when absent.
pub fn remove_sort_key(keys: &[SortKey], path: &str) -> Vec<SortKey> {
    keys.iter().filter(|k| k.path != path).cloned().collect()
}

/// Move `path`'s key by `delta`; no-op when missing or the target is out of bounds.
pub fn move_sort_key(keys: &[SortKey], path: &str, delta: isize) -> Vec<SortKey> {
    let mut next = keys.to_vec();
    let Some(i) = keys.iter().position(|k| k.path == path) else { return next };
    let j = i as isize + delta;
    if j < 0 || j >= keys.len() as isize {
        return next;
    }
    let item = next.remove(i);
    next.insert(j as usize, item);
    next
}

/// Sort ExtJSON in priority order, `{_id:1}` appended as tie-breaker when absent; `None` when empty.
pub fn build_sort(keys: &[SortKey]) -> Option<String> {
    if keys.is_empty() {
        return None;
    }
    let mut obj = Map::new();
    for k in keys {
        obj.insert(k.path.clone(), Value::from(k.dir.as_i32()));
    }
    if !obj.contains_key("_id") {
        obj.insert("_id".into(), Value::from(1));
    }
    Some(crate::js_compat::stringify(&Value::Object(obj)))
}

/// Exclusion projection from hidden paths, in the given order (`_id` skipped); `None` when empty.
pub fn build_projection<I, S>(hidden: I) -> Option<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut obj = Map::new();
    for p in hidden {
        let p = p.as_ref();
        if p != "_id" {
            obj.insert(p.to_string(), Value::from(0));
        }
    }
    (!obj.is_empty()).then(|| crate::js_compat::stringify(&Value::Object(obj)))
}

/// Top-level field names in first-seen order across `docs`, `_id` first when present.
/// Same result as `limit_columns_to_depth(merge_columns(None, docs), Some(1))` paths, cheaper.
pub fn columns(docs: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut has_id = false;
    for d in docs {
        let Some(obj) = d.as_object() else { continue };
        for k in obj.keys() {
            if k == "_id" {
                has_id = true;
            } else if !out.iter().any(|c| c == k) {
                out.push(k.clone());
            }
        }
    }
    if has_id {
        out.insert(0, "_id".to_string());
    }
    out
}

/// One-line cell text: `preview_cell` (120 units, dates in UTC) with newlines shown as `⏎`,
/// since a Slint `Text` would otherwise wrap to several lines.
pub fn cell_text(v: &Value) -> String {
    preview_cell(Some(v), DEFAULT_PREVIEW_MAX).text.replace('\n', "⏎")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn k(path: &str, dir: i32) -> SortKey {
        if dir == 1 {
            SortKey::asc(path)
        } else {
            SortKey::desc(path)
        }
    }

    // cycleSort (no shift)
    #[test]
    fn cycle_empty_to_asc() {
        assert_eq!(cycle_sort(&[], "name", false), [k("name", 1)]);
    }
    #[test]
    fn cycle_asc_to_desc() {
        assert_eq!(cycle_sort(&[k("name", 1)], "name", false), [k("name", -1)]);
    }
    #[test]
    fn cycle_desc_to_none() {
        assert!(cycle_sort(&[k("name", -1)], "name", false).is_empty());
    }
    #[test]
    fn cycle_other_field_single_asc() {
        assert_eq!(cycle_sort(&[k("age", -1)], "name", false), [k("name", 1)]);
    }
    #[test]
    fn cycle_multi_plain_click_collapses() {
        assert_eq!(cycle_sort(&[k("a", 1), k("b", -1)], "a", false), [k("a", 1)]);
    }

    // cycleSort (shift)
    #[test]
    fn shift_new_field_appends() {
        assert_eq!(cycle_sort(&[k("a", 1)], "b", true), [k("a", 1), k("b", 1)]);
    }
    #[test]
    fn shift_asc_to_desc() {
        assert_eq!(cycle_sort(&[k("a", 1), k("b", 1)], "a", true), [k("a", -1), k("b", 1)]);
    }
    #[test]
    fn shift_desc_removed() {
        assert_eq!(cycle_sort(&[k("a", -1), k("b", 1)], "a", true), [k("b", 1)]);
    }

    // buildSort
    #[test]
    fn build_sort_empty() {
        assert_eq!(build_sort(&[]), None);
    }
    #[test]
    fn build_sort_appends_id() {
        assert_eq!(build_sort(&[k("age", -1)]).as_deref(), Some(r#"{"age":-1,"_id":1}"#));
    }
    #[test]
    fn build_sort_priority_order() {
        assert_eq!(build_sort(&[k("a", 1), k("b", -1)]).as_deref(), Some(r#"{"a":1,"b":-1,"_id":1}"#));
    }
    #[test]
    fn build_sort_id_present() {
        assert_eq!(build_sort(&[k("_id", -1)]).as_deref(), Some(r#"{"_id":-1}"#));
    }

    // buildProjection
    #[test]
    fn projection_empty() {
        assert_eq!(build_projection(Vec::<String>::new()), None);
    }
    #[test]
    fn projection_only_id() {
        assert_eq!(build_projection(["_id"]), None);
    }
    #[test]
    fn projection_several() {
        assert_eq!(build_projection(["a", "_id", "b"]).as_deref(), Some(r#"{"a":0,"b":0}"#));
    }

    // addSortKey
    #[test]
    fn add_new_appends() {
        assert_eq!(add_sort_key(&[k("a", 1)], "b"), [k("a", 1), k("b", 1)]);
    }
    #[test]
    fn add_existing_noop() {
        assert_eq!(add_sort_key(&[k("a", -1)], "a"), [k("a", -1)]);
    }

    // toggleSortDir
    #[test]
    fn toggle_asc_to_desc() {
        assert_eq!(toggle_sort_dir(&[k("a", 1)], "a"), [k("a", -1)]);
    }
    #[test]
    fn toggle_desc_to_asc() {
        assert_eq!(toggle_sort_dir(&[k("a", -1)], "a"), [k("a", 1)]);
    }
    #[test]
    fn toggle_missing_noop() {
        assert_eq!(toggle_sort_dir(&[k("a", 1)], "b"), [k("a", 1)]);
    }

    // removeSortKey
    #[test]
    fn remove_matching() {
        assert_eq!(remove_sort_key(&[k("a", 1), k("b", 1)], "a"), [k("b", 1)]);
    }
    #[test]
    fn remove_missing_noop() {
        assert_eq!(remove_sort_key(&[k("a", 1)], "z"), [k("a", 1)]);
    }

    // moveSortKey
    fn abc() -> Vec<SortKey> {
        vec![k("a", 1), k("b", 1), k("c", 1)]
    }
    #[test]
    fn move_up() {
        assert_eq!(move_sort_key(&abc(), "b", -1), [k("b", 1), k("a", 1), k("c", 1)]);
    }
    #[test]
    fn move_down() {
        assert_eq!(move_sort_key(&abc(), "b", 1), [k("a", 1), k("c", 1), k("b", 1)]);
    }
    #[test]
    fn move_at_start_noop() {
        assert_eq!(move_sort_key(&abc(), "a", -1), abc());
    }
    #[test]
    fn move_at_end_noop() {
        assert_eq!(move_sort_key(&abc(), "c", 1), abc());
    }
    #[test]
    fn move_missing_noop() {
        assert_eq!(move_sort_key(&abc(), "z", 1), abc());
    }

    // Preview-app helpers (not in grid.test.ts).
    #[test]
    fn columns_union_in_first_seen_order_with_id_first() {
        let docs = vec![json!({"a": 1, "_id": {"$oid": "x"}}), json!({"b": 2, "a": 3})];
        assert_eq!(columns(&docs), vec!["_id", "a", "b"]);
    }
    #[test]
    fn columns_of_empty_page_is_empty() {
        assert!(columns(&[]).is_empty());
    }
    #[test]
    fn columns_match_depth_one_merge_columns() {
        use crate::schema::{limit_columns_to_depth, merge_columns};
        let docs = vec![json!({"b": {"x": 1}, "_id": 1, "e": {}}), json!({"c": [1], "b": 2, "a": {"$oid": "x"}})];
        let typed: Vec<_> = docs.iter().map(|d| d.as_object().unwrap().clone()).collect();
        let merged: Vec<String> =
            limit_columns_to_depth(&merge_columns(None, &typed), Some(1)).into_iter().map(|c| c.path).collect();
        assert_eq!(columns(&docs), merged);
    }
    #[test]
    fn cell_text_uses_legacy_preview() {
        assert_eq!(cell_text(&json!({"$oid": "65a1"})), "65a1");
        assert_eq!(cell_text(&json!({"$numberLong": "9007199254740993"})), "9007199254740993");
        assert_eq!(cell_text(&json!({"$date": {"$numberLong": "1700000000123"}})), "2023-11-14 22:13");
        assert_eq!(cell_text(&json!({"x": 1, "y": "a"})), "{ x: 1, y: a }");
        assert_eq!(cell_text(&json!([1, 2])), "[2] 1, 2");
    }
    #[test]
    fn cell_text_flattens_newlines() {
        assert_eq!(cell_text(&json!("a\nb")), "a⏎b");
    }
}

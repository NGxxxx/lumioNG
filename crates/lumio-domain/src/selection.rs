//! Row selection: index ranges, `_id`-based filters, id resolution, click semantics.
//! Port of `selection.ts`. Row indices index the page's `docs`.
use std::collections::{BTreeSet, HashSet};

use crate::doc::Doc;
use crate::docid::id_json;

/// Inclusive ascending range between `a` and `b`, order-independent.
pub fn range_between(a: usize, b: usize) -> Vec<usize> {
    (a.min(b)..=a.max(b)).collect()
}

/// `{"_id":{"$in":[…]}}` from id ExtJSON strings; caller guarantees a non-empty, valid list.
pub fn id_in_filter<S: AsRef<str>>(id_jsons: &[S]) -> String {
    let ids: Vec<&str> = id_jsons.iter().map(AsRef::as_ref).collect();
    format!(r#"{{"_id":{{"$in":[{}]}}}}"#, ids.join(","))
}

/// `_id` ExtJSON of each row, in iteration order; `None` as soon as a row has no `_id`
/// (or is out of range).
pub fn resolve_ids(docs: &[Doc], rows: impl IntoIterator<Item = usize>) -> Option<Vec<String>> {
    rows.into_iter().map(|r| docs.get(r).and_then(id_json)).collect()
}

/// Rows a right-click action applies to: the whole selection when the menu row is in it (or no
/// menu is open), otherwise just the menu row.
pub fn effective_rows(menu_row: Option<usize>, selected: &BTreeSet<usize>) -> Vec<usize> {
    match menu_row {
        Some(r) if !selected.contains(&r) => vec![r],
        _ => selected.iter().copied().collect(),
    }
}

/// Selected rows plus the shift-click anchor.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RowSelection {
    pub selected: BTreeSet<usize>,
    pub anchor: Option<usize>,
}

/// Modifier keys held during a click.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ClickMods {
    pub ctrl: bool,
    pub shift: bool,
}

/// Next selection for a row click: shift range-selects from the anchor (limited to `visible`
/// when a quick search is active), ctrl toggles, a plain click selects just that row.
pub fn click_row_selection(
    current: &RowSelection,
    row: usize,
    mods: ClickMods,
    visible: Option<&[usize]>,
) -> RowSelection {
    if let (true, Some(anchor)) = (mods.shift, current.anchor) {
        let range = range_between(anchor, row);
        let selected = match visible {
            None => range.into_iter().collect(),
            Some(v) => {
                let vis: HashSet<usize> = v.iter().copied().collect();
                range.into_iter().filter(|i| vis.contains(i)).collect()
            }
        };
        return RowSelection { selected, anchor: Some(anchor) };
    }
    if mods.ctrl {
        let mut selected = current.selected.clone();
        if !selected.remove(&row) {
            selected.insert(row);
        }
        return RowSelection { selected, anchor: Some(row) };
    }
    RowSelection { selected: BTreeSet::from([row]), anchor: Some(row) }
}

/// Right-click outside the selection replaces it with that row; inside it, keeps it.
pub fn select_for_menu(current: &RowSelection, row: usize) -> RowSelection {
    if current.selected.contains(&row) {
        return current.clone();
    }
    RowSelection { selected: BTreeSet::from([row]), anchor: Some(row) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn set(v: &[usize]) -> BTreeSet<usize> {
        v.iter().copied().collect()
    }
    fn sel(v: &[usize], anchor: Option<usize>) -> RowSelection {
        RowSelection { selected: set(v), anchor }
    }
    const PLAIN: ClickMods = ClickMods { ctrl: false, shift: false };
    const CTRL: ClickMods = ClickMods { ctrl: true, shift: false };
    const SHIFT: ClickMods = ClickMods { ctrl: false, shift: true };

    #[test]
    fn range_forward() {
        assert_eq!(range_between(2, 5), [2, 3, 4, 5]);
    }
    #[test]
    fn range_backward() {
        assert_eq!(range_between(5, 2), [2, 3, 4, 5]);
    }
    #[test]
    fn range_single() {
        assert_eq!(range_between(3, 3), [3]);
    }

    #[test]
    fn in_filter_one() {
        assert_eq!(id_in_filter(&[r#"{"$oid":"a"}"#]), r#"{"_id":{"$in":[{"$oid":"a"}]}}"#);
    }
    #[test]
    fn in_filter_order() {
        assert_eq!(id_in_filter(&["1", "2", "3"]), r#"{"_id":{"$in":[1,2,3]}}"#);
    }
    #[test]
    fn in_filter_valid_json() {
        let f = id_in_filter(&[r#"{"$oid":"a"}"#, r#"{"$oid":"b"}"#]);
        assert!(serde_json::from_str::<serde_json::Value>(&f).is_ok());
    }

    fn docs() -> Vec<Doc> {
        [json!({"_id": {"$oid": "a"}}), json!({"_id": {"$oid": "b"}}), json!({"x": 1})]
            .into_iter()
            .map(|v| v.as_object().unwrap().clone())
            .collect()
    }
    #[test]
    fn resolve_in_order() {
        assert_eq!(resolve_ids(&docs(), [0, 1]), Some(vec![r#"{"$oid":"a"}"#.into(), r#"{"$oid":"b"}"#.into()]));
    }
    #[test]
    fn resolve_missing() {
        assert_eq!(resolve_ids(&docs(), [0, 2]), None);
    }
    #[test]
    fn resolve_accepts_set() {
        assert_eq!(resolve_ids(&docs(), set(&[1])), Some(vec![r#"{"$oid":"b"}"#.into()]));
    }
    #[test]
    fn resolve_empty() {
        assert_eq!(resolve_ids(&docs(), []), Some(vec![]));
    }

    #[test]
    fn effective_no_menu() {
        assert_eq!(effective_rows(None, &set(&[1, 2])), [1, 2]);
    }
    #[test]
    fn effective_menu_in_selection() {
        assert_eq!(effective_rows(Some(0), &set(&[0, 2])), [0, 2]);
    }
    #[test]
    fn effective_menu_outside() {
        assert_eq!(effective_rows(Some(3), &set(&[0, 2])), [3]);
    }

    #[test]
    fn plain_click() {
        assert_eq!(click_row_selection(&sel(&[], None), 2, PLAIN, None), sel(&[2], Some(2)));
    }
    #[test]
    fn ctrl_click_adds() {
        let r = click_row_selection(&sel(&[1], Some(1)), 3, CTRL, None);
        assert_eq!(r.selected, set(&[1, 3]));
        assert_eq!(r.anchor, Some(3));
    }
    #[test]
    fn ctrl_click_removes() {
        assert_eq!(click_row_selection(&sel(&[1, 3], Some(3)), 3, CTRL, None).selected, set(&[1]));
    }
    #[test]
    fn shift_click_range() {
        let r = click_row_selection(&sel(&[2], Some(2)), 5, SHIFT, None);
        assert_eq!(r.selected, set(&[2, 3, 4, 5]));
        assert_eq!(r.anchor, Some(2));
    }
    #[test]
    fn shift_without_anchor() {
        assert_eq!(click_row_selection(&sel(&[], None), 4, SHIFT, None), sel(&[4], Some(4)));
    }
    #[test]
    fn shift_range_limited_to_visible() {
        assert_eq!(click_row_selection(&sel(&[1], Some(1)), 4, SHIFT, Some(&[1, 4])).selected, set(&[1, 4]));
    }

    #[test]
    fn menu_outside_replaces() {
        assert_eq!(select_for_menu(&sel(&[1, 2], Some(1)), 5), sel(&[5], Some(5)));
    }
    #[test]
    fn menu_inside_keeps() {
        let current = sel(&[1, 2, 3], Some(1));
        assert_eq!(select_for_menu(&current, 2), current);
    }
}

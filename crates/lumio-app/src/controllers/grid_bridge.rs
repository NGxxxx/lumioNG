//! The only module that talks to `lumio-grid`: one set of views (Table, Tree, JSON) per collection
//! tab, sharing one `DocStore` per page.
//!
//! The grid glue is `Rc`-based (UI thread only) while controllers are `Arc` + `Mutex` shared with the
//! tokio runtime, so the views live in a thread-local registry keyed by tab id. Every function here
//! must be called on the UI thread. Functions clone the `Rc` out of the registry before calling into
//! a grid, so grid actions may call back into this module.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use lumio_core::bson_json::RawDoc;
use lumio_domain::doc::Doc;
use lumio_domain::grid::SortKey;
use lumio_domain::search::doc_matches_search;
use regex::Regex;
use lumio_grid::types::EventData;
use lumio_grid::{DataJsonGrid, DataTableGrid, DataTreeGrid, DocStore, GridAction, TableLayout};

use slint::ComponentHandle;

use crate::{AppWindow, CollUi};

/// The three result views (`CollUi.view`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum View {
    #[default]
    Table,
    Tree,
    Json,
}

impl View {
    pub fn from_i32(v: i32) -> View {
        match v {
            1 => View::Tree,
            2 => View::Json,
            _ => View::Table,
        }
    }
    pub fn as_i32(self) -> i32 {
        match self {
            View::Table => 0,
            View::Tree => 1,
            View::Json => 2,
        }
    }
    /// The layout `mode` persisted in prefs (0.6.0: "grid" / "tree"; "json" is new).
    pub fn mode(self) -> &'static str {
        match self {
            View::Table => "grid",
            View::Tree => "tree",
            View::Json => "json",
        }
    }
    pub fn from_mode(m: &str) -> View {
        match m {
            "tree" => View::Tree,
            "json" => View::Json,
            _ => View::Table,
        }
    }
}

struct TabViews {
    table: Rc<DataTableGrid>,
    tree: Rc<DataTreeGrid>,
    json: Rc<DataJsonGrid>,
    /// The loaded page, and what the views show (the page narrowed by the quick search).
    full: RefCell<Rc<DocStore>>,
    store: RefCell<Rc<DocStore>>,
    search: RefCell<Option<Regex>>,
    depth: Cell<Option<usize>>,
    /// Tree / JSON hold the current store (they get it lazily, when shown).
    tree_fresh: Cell<bool>,
    json_fresh: Cell<bool>,
    /// Column widths last seen (to tell user resizes from computed defaults).
    widths: RefCell<HashMap<String, f32>>,
    /// Types / presence of the loaded page's first documents (header badges, ruling 221).
    schema: RefCell<Option<lumio_domain::schema::CollectionSchema>>,
    /// `export_columns` of the loaded page; every `push` asks for it (the chips' field types), and
    /// building it parses 200 documents (≈ 150 ms on `big_docs`).
    columns: RefCell<Option<Rc<Vec<lumio_domain::schema::ColumnField>>>>,
    /// `known_values` of the loaded page by `(path, max)`: the chip editor asks on every keystroke.
    known: RefCell<HashMap<(String, usize), Vec<String>>>,
}

/// Documents of the page sampled for the header badges (0.6.0 sampled 100 documents of the
/// collection; here the loaded page is the sample).
const BADGE_SAMPLE: usize = 200;

thread_local! {
    static VIEWS: RefCell<HashMap<u64, Rc<TabViews>>> = RefCell::new(HashMap::new());
    /// `(tab id, view)` whose models are in the window.
    static SHOWN: Cell<Option<(u64, View)>> = const { Cell::new(None) };
    static ROW_H: Cell<f32> = const { Cell::new(24.0) };
}

fn get(id: u64) -> Option<Rc<TabViews>> {
    VIEWS.with(|v| v.borrow().get(&id).cloned())
}

/// Creates the views of tab `id`. `on_action` receives every grid action with the view it came from.
pub fn create(id: u64, layout: &TableLayout, sort: Vec<SortKey>, on_action: impl Fn(View, GridAction) + 'static) {
    let table = DataTableGrid::new();
    let tree = DataTreeGrid::new();
    let json = DataJsonGrid::new();
    // Dates in the OS time zone (ruling 12).
    table.set_tz_offset(crate::local_time::utc_offset_minutes);
    tree.set_tz_offset(crate::local_time::utc_offset_minutes);
    let h = ROW_H.with(Cell::get);
    table.set_row_height(h);
    tree.set_row_height(super::collection_tabs::tree_row_height(h));
    table.set_layout(layout);
    table.set_sort(sort);
    let f = Rc::new(on_action);
    let g = f.clone();
    table.on_action(move |a| g(View::Table, a.clone()));
    let g = f.clone();
    tree.on_action(move |a| g(View::Tree, a.clone()));
    json.on_action(move |a| f(View::Json, a.clone()));
    let widths = RefCell::new(table.layout().widths);
    let views = TabViews {
        table,
        tree,
        json,
        full: RefCell::new(Rc::new(DocStore::default())),
        store: RefCell::new(Rc::new(DocStore::default())),
        search: RefCell::new(None),
        depth: Cell::new(Some(1)),
        tree_fresh: Cell::new(true),
        json_fresh: Cell::new(true),
        widths,
        schema: RefCell::new(None),
        columns: RefCell::new(None),
        known: RefCell::new(HashMap::new()),
    };
    VIEWS.with(|v| v.borrow_mut().insert(id, Rc::new(views)));
}

pub fn remove(id: u64) {
    VIEWS.with(|v| v.borrow_mut().remove(&id));
    if SHOWN.with(Cell::get).is_some_and(|(s, _)| s == id) {
        SHOWN.with(|s| s.set(None));
    }
}

/// A new page: one compact store shared by the views (the raw page can be dropped afterwards).
/// `row_offset` = index of the first row in the whole result (row numbers).
pub fn set_page(id: u64, page: &[RawDoc], depth: Option<usize>, row_offset: usize) {
    let Some(t) = get(id) else { return };
    let full = Rc::new(DocStore::from_raw(page.iter().map(|d| d.get())));
    *t.schema.borrow_mut() = Some(full.with_head(BADGE_SAMPLE, lumio_domain::schema::infer_schema));
    *t.full.borrow_mut() = full;
    *t.columns.borrow_mut() = None;
    t.known.borrow_mut().clear();
    t.depth.set(depth);
    t.table.set_row_offset(row_offset);
    t.tree.set_row_offset(row_offset);
    install(id, &t);
}

/// Hands the page (narrowed by the quick search, if any) to the table; Tree / JSON follow lazily.
fn install(id: u64, t: &TabViews) {
    let full = t.full.borrow().clone();
    let store = match t.search.borrow().as_ref() {
        Some(re) if full.is_raw() => {
            let columns: Vec<String> = t.table.core().layout().paths.clone();
            let keep: Vec<usize> = (0..full.len()).filter(|&i| full.get(i).is_some_and(|d| doc_matches_search(&d, &columns, re))).collect();
            Rc::new(DocStore::from_raw(keep.iter().filter_map(|&i| full.raw(i))))
        }
        _ => full,
    };
    *t.store.borrow_mut() = store.clone();
    t.table.set_store(store, t.schema.borrow().as_ref(), t.depth.get());
    t.tree_fresh.set(false);
    t.json_fresh.set(false);
    *t.widths.borrow_mut() = t.table.layout().widths;
    if let Some((shown, view)) = SHOWN.with(Cell::get) {
        if shown == id {
            refresh_view(t, view);
        }
    }
}

/// Quick search (0.6.0 `quickSearch`): keeps only the loaded rows whose shown columns match `re`
/// (`None` = all rows).
pub fn set_search(id: u64, re: Option<Regex>) {
    let Some(t) = get(id) else { return };
    let same = match (t.search.borrow().as_ref(), re.as_ref()) {
        (None, None) => true,
        (Some(a), Some(b)) => a.as_str() == b.as_str(),
        _ => false,
    };
    if same {
        return;
    }
    *t.search.borrow_mut() = re;
    install(id, &t);
}

/// A cell edit was written: the document with that `_id` gets the value in place (0.6.0 patched
/// `docs[row]`), in the loaded page and in the rows shown. No reload and no re-filtering: a row that
/// stops matching the quick search stays until the next search or page, so row indices (cursor,
/// selection, editor) keep pointing at the same documents.
pub fn patch_doc(id: u64, edit: &lumio_domain::pending_edits::PendingEdit) {
    let Some(t) = get(id) else { return };
    // Without a quick search the rows shown are the loaded page itself.
    let filtered = !Rc::ptr_eq(&t.full.borrow(), &t.store.borrow());
    let full = patched(&t.full.borrow(), edit).map(Rc::new);
    if let Some(full) = &full {
        *t.full.borrow_mut() = full.clone();
        *t.columns.borrow_mut() = None;
        t.known.borrow_mut().clear();
    }
    let shown = if filtered { patched(&t.store.borrow(), edit).map(Rc::new) } else { full };
    let Some(shown) = shown else { return };
    *t.store.borrow_mut() = shown.clone();
    t.table.replace_store(shown, t.schema.borrow().as_ref(), t.depth.get());
    t.tree_fresh.set(false);
    t.json_fresh.set(false);
    *t.widths.borrow_mut() = t.table.layout().widths;
    if let Some((shown_id, view)) = SHOWN.with(Cell::get) {
        if shown_id == id {
            refresh_view(&t, view);
        }
    }
}

/// `store` with the document of `edit.id_json` rewritten (`None`: not in it).
fn patched(store: &DocStore, edit: &lumio_domain::pending_edits::PendingEdit) -> Option<DocStore> {
    let mut rows = Vec::with_capacity(store.len());
    let mut hit = false;
    for i in 0..store.len() {
        let d = store.load(i)?;
        if !hit && lumio_domain::docid::id_json(&d).as_deref() == Some(edit.id_json.as_str()) {
            hit = true;
            rows.push(serde_json::to_string(&lumio_domain::celledit::set_by_path(&d, &edit.path, edit.after.clone())).ok()?);
        } else {
            rows.push(store.raw(i).map_or_else(|| serde_json::to_string(&*d).unwrap_or_default(), str::to_string));
        }
    }
    hit.then(|| DocStore::from_raw(&rows))
}

/// Opens the table's inline cell editor of tab `id`.
pub fn begin_inline_edit(id: u64, row: usize, path: &str, text: &str) {
    if let Some(t) = get(id) {
        t.table.begin_inline_edit(row, path, text);
    }
}

pub fn end_inline_edit(id: u64) {
    if let Some(t) = get(id) {
        t.table.end_inline_edit();
    }
}

pub fn set_inline_edit_saving(id: u64, saving: bool) {
    if let Some(t) = get(id) {
        t.table.set_inline_edit_saving(saving);
    }
}

/// The cell open in tab `id`'s inline editor.
pub fn inline_edit(id: u64) -> Option<lumio_grid::InlineEdit> {
    get(id)?.table.inline_edit()
}

fn refresh_view(t: &TabViews, view: View) {
    match view {
        View::Tree if !t.tree_fresh.get() => {
            t.tree.set_store(t.store.borrow().clone());
            t.tree_fresh.set(true);
        }
        View::Json if !t.json_fresh.get() => {
            t.json.set_store(t.store.borrow().clone());
            t.json_fresh.set(true);
        }
        _ => {}
    }
}

/// Puts view `id`'s models in `CollUi` (`None`: no Data view shown; empty models so no evicted view's
/// rows stay referenced).
pub fn show(ui: &AppWindow, id: Option<u64>, view: View) {
    let t = id.and_then(get);
    SHOWN.with(|s| s.set(t.as_ref().and(id).map(|i| (i, view))));
    let g = ui.global::<CollUi>();
    let Some(t) = t else {
        let (table, tree, json) = (DataTableGrid::new(), DataTreeGrid::new(), DataJsonGrid::new());
        g.set_table_header(table.header_model());
        g.set_table_rows(table.rows_model());
        g.set_table_selected(table.selected_model());
        g.set_table_state(table.state_model());
        g.set_table_edit(table.edit_model());
        g.set_tree_rows(tree.rows_model());
        g.set_tree_selected(tree.selected_model());
        g.set_tree_state(tree.state_model());
        g.set_json_rows(json.rows_model());
        g.set_json_selected(json.selected_model());
        g.set_json_state(json.state_model());
        return;
    };
    refresh_view(&t, view);
    g.set_table_header(t.table.header_model());
    g.set_table_rows(t.table.rows_model());
    g.set_table_selected(t.table.selected_model());
    g.set_table_state(t.table.state_model());
    g.set_table_edit(t.table.edit_model());
    g.set_tree_rows(t.tree.rows_model());
    g.set_tree_selected(t.tree.selected_model());
    g.set_tree_state(t.tree.state_model());
    g.set_json_rows(t.json.rows_model());
    g.set_json_selected(t.json.selected_model());
    g.set_json_state(t.json.state_model());
}

/// Routes a component event of the shown tab's `view`.
pub fn route(view: View, e: EventData) -> bool {
    let Some((id, _)) = SHOWN.with(Cell::get) else { return false };
    let Some(t) = get(id) else { return false };
    match view {
        View::Table => t.table.handle_event(e),
        View::Tree => t.tree.handle_event(e),
        View::Json => t.json.handle_event(e),
    }
}

/// Row height of every view (follows the UI size).
pub fn set_row_height(h: f32) {
    if (ROW_H.with(Cell::get) - h).abs() < 0.01 {
        return;
    }
    ROW_H.with(|r| r.set(h));
    let all: Vec<Rc<TabViews>> = VIEWS.with(|v| v.borrow().values().cloned().collect());
    for t in all {
        t.table.set_row_height(h);
        t.tree.set_row_height(super::collection_tabs::tree_row_height(h));
    }
}

/// Re-derives the table columns for a new depth limit (`GridDepthSelect`).
pub fn set_depth(id: u64, depth: Option<usize>) {
    let Some(t) = get(id) else { return };
    t.depth.set(depth);
    let store = t.store.borrow().clone();
    t.table.set_store(store, t.schema.borrow().as_ref(), depth);
}

/// Tree view "Expand full depth" of document `row` (0.6.0 ResultTree `expandFullDepth`).
pub fn expand_full_depth(id: u64, row: usize) {
    if let Some(t) = get(id) {
        t.tree.expand_full_depth(row);
    }
}

pub fn table_layout(id: u64) -> Option<TableLayout> {
    get(id).map(|t| t.table.layout())
}

/// Widths changed since the last call (user resizes), as `path → width`.
pub fn take_width_changes(id: u64) -> HashMap<String, f32> {
    let Some(t) = get(id) else { return HashMap::new() };
    let now = t.table.layout().widths;
    let mut seen = t.widths.borrow_mut();
    let changed = now.iter().filter(|(k, v)| seen.get(*k) != Some(*v)).map(|(k, v)| (k.clone(), *v)).collect();
    *seen = now;
    changed
}

pub fn set_sort_indicators(id: u64, keys: Vec<SortKey>) {
    if let Some(t) = get(id) {
        t.table.set_sort(keys);
    }
}

pub fn set_pinned(id: u64, path: &str, pinned: bool) {
    if let Some(t) = get(id) {
        t.table.set_pinned(path, pinned);
    }
}

pub fn set_hidden(id: u64, path: &str, hidden: bool) {
    if let Some(t) = get(id) {
        t.table.set_hidden(path, hidden);
    }
}

/// Staged edits drawn by the table (pending highlight + new values).
pub fn set_pending(id: u64, list: &[lumio_domain::pending_edits::PendingEdit]) {
    if let Some(t) = get(id) {
        t.table.set_pending(list);
    }
}

/// Hidden and pinned columns as a whole (view presets).
pub fn set_columns(id: u64, hidden: &[String], pinned: &[String]) {
    let Some(t) = get(id) else { return };
    let now = t.table.layout();
    for p in now.hidden.iter().filter(|p| !hidden.contains(p)) {
        t.table.set_hidden(p, false);
    }
    for p in hidden.iter().filter(|p| !now.hidden.contains(p)) {
        t.table.set_hidden(p, true);
    }
    for p in now.pinned.iter().filter(|p| !pinned.contains(p)) {
        t.table.set_pinned(p, false);
    }
    for p in pinned.iter().filter(|p| !now.pinned.contains(p)) {
        t.table.set_pinned(p, true);
    }
}

/// Document rows a command applies to in `view`: the selection, else the cursor row (Tree: the
/// document of the cursor node).
pub fn target_docs(id: u64, view: View) -> Vec<usize> {
    let Some(t) = get(id) else { return Vec::new() };
    match view {
        View::Table => {
            let sel = t.table.selected_rows();
            if sel.is_empty() {
                t.table.cursor().0.into_iter().collect()
            } else {
                sel
            }
        }
        View::Json => {
            let sel = t.json.selected_rows();
            if sel.is_empty() {
                t.json.core().rows.cursor().into_iter().collect()
            } else {
                sel
            }
        }
        View::Tree => {
            let c = t.tree.core();
            let mut docs: Vec<usize> = c.rows.target_rows().iter().filter_map(|&r| c.nodes().get(r).map(|n| n.doc_index)).collect();
            docs.dedup();
            docs
        }
    }
}

/// Selects table rows (tests drive commands that act on the selection).
#[cfg(test)]
pub fn select_rows(id: u64, rows: &[usize]) {
    if let Some(t) = get(id) {
        t.table.select_rows(rows.iter().copied());
    }
}

/// Rows of the tab's table.
pub fn doc_count(id: u64) -> usize {
    get(id).map_or(0, |t| t.table.core().doc_count())
}

/// Document `row` with staged edits applied (owned copy).
pub fn doc(id: u64, row: usize) -> Option<Doc> {
    let t = get(id)?;
    let c = t.table.core();
    c.doc(row).map(|d| (*d).clone())
}

/// Columns of the loaded page for a scoped export (0.6.0 `mergeColumns(schema, docs)`): every leaf
/// path, typed from a sample of the page (the first 200 documents).
pub fn export_columns(id: u64) -> Vec<lumio_domain::schema::ColumnField> {
    let Some(t) = get(id) else { return Vec::new() };
    if let Some(cols) = t.columns.borrow().as_ref() {
        return cols.to_vec();
    }
    let store = t.full.borrow().clone();
    // The page's schema from `set_page` (same 200-document sample).
    let mut cols = match t.schema.borrow().as_ref() {
        Some(schema) => lumio_domain::schema::merge_columns(Some(schema), &[]),
        None => lumio_domain::schema::merge_columns(Some(&store.with_head(BADGE_SAMPLE, lumio_domain::schema::infer_schema)), &[]),
    };
    let paths = store.leaf_paths();
    let known: std::collections::HashSet<String> = cols.iter().map(|c| c.path.clone()).collect();
    cols.extend(paths.into_iter().filter(|p| !known.contains(p)).map(lumio_domain::schema::ColumnField::new));
    *t.columns.borrow_mut() = Some(Rc::new(cols.clone()));
    cols
}

/// Distinct values (JSON text) of `path` on the loaded page, at most `max` (none when more) — the
/// chip editor's suggestions (0.6.0 `valuesFor`).
pub fn known_values(id: u64, path: &str, max: usize) -> Vec<String> {
    let Some(t) = get(id) else { return Vec::new() };
    let key = (path.to_string(), max);
    if let Some(v) = t.known.borrow().get(&key) {
        return v.clone();
    }
    let store = t.full.borrow().clone();
    // One document at a time; stops past `max` values. Cached until the page changes.
    let values = lumio_domain::field_info::distinct_value_texts((0..store.len()).filter_map(|i| store.load(i)), path, max);
    t.known.borrow_mut().insert(key, values.clone());
    values
}

/// The loaded document whose `_id` (canonical ExtJSON) is `id_text`, parsed one at a time.
pub fn find_doc(id: u64, id_text: &str) -> Option<Doc> {
    let t = get(id)?;
    let store = t.full.borrow().clone();
    store.find_by_id(id_text)
}

/// Rows explicitly selected in `view` (0.6.0 `selectedCount`; the cursor alone does not count).
pub fn selected_count(id: u64, view: View) -> usize {
    let Some(t) = get(id) else { return 0 };
    match view {
        View::Table => t.table.selected_rows().len(),
        View::Json => t.json.selected_rows().len(),
        View::Tree => t.tree.core().rows.target_rows().len().min(1),
    }
}

/// CSV of the given rows (0.6.0 `toCsv`, "Copy selected as CSV").
pub fn copy_csv(id: u64, rows: &[usize]) -> String {
    let docs: Vec<Doc> = rows.iter().filter_map(|&r| doc(id, r)).collect();
    lumio_domain::exporter::to_csv(&docs)
}

pub fn copy_value(id: u64, row: usize, path: &str) -> Option<String> {
    get(id)?.table.copy_value(row, path)
}

pub fn copy_json(id: u64, rows: &[usize]) -> String {
    get(id).map(|t| t.table.copy_json(rows)).unwrap_or_default()
}

pub fn copy_id(id: u64, row: usize) -> Option<String> {
    get(id)?.table.copy_id(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_modes_round_trip_and_unknown_modes_fall_back_to_the_table() {
        for v in [View::Table, View::Tree, View::Json] {
            assert_eq!(View::from_mode(v.mode()), v);
            assert_eq!(View::from_i32(v.as_i32()), v);
        }
        assert_eq!(View::from_mode("grid"), View::Table);
        assert_eq!(View::from_mode("??"), View::Table);
    }

    fn raw(texts: &[&str]) -> Vec<RawDoc> {
        texts.iter().map(|t| serde_json::value::RawValue::from_string(t.to_string()).unwrap()).collect()
    }

    #[test]
    fn a_page_is_shared_by_the_views_and_copy_reads_it() {
        create(901, &TableLayout::default(), vec![], |_, _| {});
        set_page(901, &raw(&[r#"{"_id":{"$oid":"64b000000000000000000001"},"n":{"$numberInt":"5"}}"#, r#"{"_id":2}"#]), None, 0);
        assert_eq!(doc_count(901), 2);
        assert_eq!(copy_value(901, 0, "n").as_deref(), Some("5"));
        assert_eq!(copy_id(901, 1).as_deref(), Some("2"));
        assert!(doc(901, 0).unwrap().contains_key("n"));
        assert!(take_width_changes(901).is_empty(), "computed widths are not user changes");
        remove(901);
        assert_eq!(doc_count(901), 0);
    }

    #[test]
    fn export_columns_follow_the_page_and_a_patched_document() {
        let paths = |id| export_columns(id).into_iter().map(|c| c.path).collect::<Vec<_>>();
        create(902, &TableLayout::default(), vec![], |_, _| {});
        set_page(902, &raw(&[r#"{"_id":1,"a":1}"#]), None, 0);
        assert_eq!(paths(902), ["_id", "a"]);
        assert_eq!(paths(902), ["_id", "a"], "served again from the page's cache");
        set_page(902, &raw(&[r#"{"_id":1,"b":1}"#]), None, 0);
        assert_eq!(paths(902), ["_id", "b"], "a new page drops the cache");
        let edit = lumio_domain::pending_edits::PendingEdit { id_json: "1".into(), path: "c".into(), before: None, after: serde_json::json!(2) };
        patch_doc(902, &edit);
        assert!(paths(902).contains(&"c".to_string()), "a patched document drops the cache");
        remove(902);
    }
}

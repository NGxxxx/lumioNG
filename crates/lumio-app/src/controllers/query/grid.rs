//! Result views (Table, Tree, JSON) of each query tab, on `lumio-grid`. Like `grid_bridge` for the
//! collection tabs, but the models go into the `QueryUi` global so a query tab and a collection tab
//! never share models. `Rc`-based: UI thread only (thread-local registry keyed by tab id).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use lumio_domain::search::doc_matches_search;
use lumio_grid::types::EventData;
use lumio_grid::{DataJsonGrid, DataTableGrid, DataTreeGrid, DocStore, GridAction};
use regex::Regex;
use slint::ComponentHandle;

use crate::{AppWindow, QueryUi, Theme};

struct Views {
    table: Rc<DataTableGrid>,
    tree: Rc<DataTreeGrid>,
    json: Rc<DataJsonGrid>,
    /// The loaded rows, and what the views show (narrowed by the quick search).
    full: RefCell<Rc<DocStore>>,
    search: RefCell<Option<Regex>>,
    depth: Cell<Option<usize>>,
    /// Number of the first loaded row (row numbers).
    offset: Cell<usize>,
    /// The run's rows and offset while a builder preview replaces them ([`set_preview_rows`]).
    stash: RefCell<Option<(Rc<DocStore>, usize)>>,
}

thread_local! {
    static VIEWS: RefCell<HashMap<u64, Rc<Views>>> = RefCell::new(HashMap::new());
    static SHOWN: Cell<Option<u64>> = const { Cell::new(None) };
    /// `QueryUi` holds the empty models already ([`show`] with no tab).
    static EMPTY_BOUND: Cell<bool> = const { Cell::new(false) };
}

fn get(id: u64) -> Option<Rc<Views>> {
    VIEWS.with(|v| v.borrow().get(&id).cloned())
}

/// Creates the views of tab `id`; `on_action` gets every grid action with its view (0 table,
/// 1 tree, 2 JSON).
pub fn create(ui: &AppWindow, id: u64, depth: Option<usize>, on_action: impl Fn(u8, GridAction) + 'static) {
    let table = DataTableGrid::new();
    let tree = DataTreeGrid::new();
    let json = DataJsonGrid::new();
    table.set_tz_offset(crate::local_time::utc_offset_minutes);
    tree.set_tz_offset(crate::local_time::utc_offset_minutes);
    let h = crate::controllers::collection_tabs::row_height(ui.global::<Theme>().get_font_size());
    table.set_row_height(h);
    tree.set_row_height(crate::controllers::collection_tabs::tree_row_height(h));
    let f = Rc::new(on_action);
    let g = f.clone();
    table.on_action(move |a| g(0, a.clone()));
    let g = f.clone();
    tree.on_action(move |a| g(1, a.clone()));
    json.on_action(move |a| f(2, a.clone()));
    let v = Views {
        table,
        tree,
        json,
        full: RefCell::new(Rc::new(DocStore::default())),
        search: RefCell::new(None),
        depth: Cell::new(depth),
        offset: Cell::new(0),
        stash: RefCell::new(None),
    };
    VIEWS.with(|m| m.borrow_mut().insert(id, Rc::new(v)));
}

/// Row height of every open tab's views (density / UI size changed).
pub fn set_row_height(h: f32) {
    let all: Vec<Rc<Views>> = VIEWS.with(|v| v.borrow().values().cloned().collect());
    for v in all {
        v.table.set_row_height(h);
        v.tree.set_row_height(crate::controllers::collection_tabs::tree_row_height(h));
    }
}

pub fn remove(id: u64) {
    VIEWS.with(|v| v.borrow_mut().remove(&id));
    if SHOWN.with(Cell::get) == Some(id) {
        SHOWN.with(|s| s.set(None));
    }
}

/// New result rows (Canonical ExtJSON texts); `row_offset` numbers the first row. Drops a
/// stashed run result (a new result replaces it).
pub fn set_rows<S: AsRef<str>>(id: u64, rows: &[S], row_offset: usize) {
    let Some(v) = get(id) else { return };
    v.stash.borrow_mut().take();
    load(&v, Rc::new(DocStore::from_raw(rows.iter().map(|r| r.as_ref()))), row_offset);
}

fn load(v: &Views, store: Rc<DocStore>, row_offset: usize) {
    *v.full.borrow_mut() = store;
    v.offset.set(row_offset);
    v.table.set_row_offset(row_offset);
    v.tree.set_row_offset(row_offset);
    install(v);
}

/// Builder preview rows: the run's rows are stashed (once) for [`restore_rows`].
pub fn set_preview_rows<S: AsRef<str>>(id: u64, rows: &[S]) {
    let Some(v) = get(id) else { return };
    if v.stash.borrow().is_none() {
        *v.stash.borrow_mut() = Some((v.full.borrow().clone(), v.offset.get()));
    }
    load(&v, Rc::new(DocStore::from_raw(rows.iter().map(|r| r.as_ref()))), 0);
}

/// Puts the rows stashed by [`set_preview_rows`] back; false when there are none.
pub fn restore_rows(id: u64) -> bool {
    let Some(v) = get(id) else { return false };
    let Some((store, offset)) = v.stash.borrow_mut().take() else { return false };
    load(&v, store, offset);
    true
}

/// Rewrites the first loaded row `patch` returns a new text for (a written cell edit), keeping the
/// numbering. Returns whether a row changed.
/// During a builder preview the stashed run rows are patched (the preview shows other rows).
pub fn patch_row(id: u64, patch: impl Fn(&str) -> Option<String>) -> bool {
    let Some(v) = get(id) else { return false };
    if let Some((store, _)) = v.stash.borrow_mut().as_mut() {
        return patched(store, patch).map(|p| *store = p).is_some();
    }
    let full = v.full.borrow().clone();
    let Some(p) = patched(&full, patch) else { return false };
    *v.full.borrow_mut() = p;
    install(&v);
    true
}

fn patched(full: &DocStore, patch: impl Fn(&str) -> Option<String>) -> Option<Rc<DocStore>> {
    let (i, text) = (0..full.len()).find_map(|i| full.raw(i).and_then(|r| patch(r).map(|t| (i, t))))?;
    let rows = (0..full.len()).map(|j| if j == i { text.as_str() } else { full.raw(j).unwrap_or("{}") });
    Some(Rc::new(DocStore::from_raw(rows)))
}

fn install(v: &Views) {
    let full = v.full.borrow().clone();
    let store = match v.search.borrow().as_ref() {
        Some(re) if full.is_raw() => {
            let columns: Vec<String> = v.table.core().layout().paths.clone();
            let keep: Vec<usize> = (0..full.len()).filter(|&i| full.get(i).is_some_and(|d| doc_matches_search(&d, &columns, re))).collect();
            Rc::new(DocStore::from_raw(keep.iter().filter_map(|&i| full.raw(i))))
        }
        _ => full,
    };
    v.table.set_store(store.clone(), None, v.depth.get());
    v.tree.set_store(store.clone());
    v.json.set_store(store);
}

/// Opens the results table's inline cell editor (a new set of rows closes it).
pub fn begin_inline_edit(id: u64, row: usize, path: &str, text: &str) {
    if let Some(v) = get(id) {
        v.table.begin_inline_edit(row, path, text);
    }
}

pub fn end_inline_edit(id: u64) {
    if let Some(v) = get(id) {
        v.table.end_inline_edit();
    }
}

pub fn set_inline_edit_saving(id: u64, saving: bool) {
    if let Some(v) = get(id) {
        v.table.set_inline_edit_saving(saving);
    }
}

pub fn inline_edit(id: u64) -> Option<lumio_grid::InlineEdit> {
    get(id)?.table.inline_edit()
}

/// Tree view "Expand full depth" of document `row` (0.6.0 ResultTree `expandFullDepth`).
pub fn expand_full_depth(id: u64, row: usize) {
    if let Some(v) = get(id) {
        v.tree.expand_full_depth(row);
    }
}

/// Quick search over the loaded rows (`None` = all rows).
pub fn set_search(id: u64, re: Option<Regex>) {
    let Some(v) = get(id) else { return };
    *v.search.borrow_mut() = re;
    install(&v);
}

/// Number of rows the views show.
pub fn row_count(id: u64) -> usize {
    get(id).map_or(0, |v| v.table.core().doc_count())
}

/// Puts tab `id`'s models into `QueryUi` (`None`: empty models).
pub fn show(ui: &AppWindow, id: Option<u64>) {
    let v = id.and_then(get);
    SHOWN.with(|s| s.set(v.as_ref().and(id)));
    let g = ui.global::<QueryUi>();
    let Some(v) = v else {
        if EMPTY_BOUND.with(|e| e.replace(true)) {
            return;
        }
        // Replace every model: a stale one would keep the closed tab's store alive.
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
    EMPTY_BOUND.with(|e| e.set(false));
    g.set_table_header(v.table.header_model());
    g.set_table_rows(v.table.rows_model());
    g.set_table_selected(v.table.selected_model());
    g.set_table_state(v.table.state_model());
    g.set_table_edit(v.table.edit_model());
    g.set_tree_rows(v.tree.rows_model());
    g.set_tree_selected(v.tree.selected_model());
    g.set_tree_state(v.tree.state_model());
    g.set_json_rows(v.json.rows_model());
    g.set_json_selected(v.json.selected_model());
    g.set_json_state(v.json.state_model());
}

/// Document `row` of the shown rows (owned copy).
pub fn doc(id: u64, row: usize) -> Option<lumio_domain::doc::Doc> {
    get(id)?.table.core().doc(row).map(|d| (*d).clone())
}

/// The loaded row whose `_id` (canonical ExtJSON) is `id_text`, parsed one at a time.
pub fn find_doc(id: u64, id_text: &str) -> Option<lumio_domain::doc::Doc> {
    let store = get(id)?.full.borrow().clone();
    store.find_by_id(id_text)
}

/// Every loaded row (export).
pub fn docs(id: u64) -> Vec<lumio_domain::doc::Doc> {
    let Some(v) = get(id) else { return Vec::new() };
    let store = v.full.borrow().clone();
    store.with_head(store.len(), <[lumio_domain::doc::Doc]>::to_vec)
}

/// Rows a command applies to in `view` (0 table, 1 tree, 2 JSON): the selection, else the cursor row.
pub fn target_rows(id: u64, view: u8) -> Vec<usize> {
    let Some(v) = get(id) else { return Vec::new() };
    match view {
        0 => {
            let sel = v.table.selected_rows();
            if sel.is_empty() { v.table.cursor().0.into_iter().collect() } else { sel }
        }
        2 => {
            let sel = v.json.selected_rows();
            if sel.is_empty() { v.json.core().rows.cursor().into_iter().collect() } else { sel }
        }
        _ => {
            let c = v.tree.core();
            let mut docs: Vec<usize> = c.rows.target_rows().iter().filter_map(|&r| c.nodes().get(r).map(|n| n.doc_index)).collect();
            docs.dedup();
            docs
        }
    }
}

/// Rows explicitly selected in `view`.
pub fn selected_count(id: u64, view: u8) -> usize {
    let Some(v) = get(id) else { return 0 };
    match view {
        0 => v.table.selected_rows().len(),
        2 => v.json.selected_rows().len(),
        _ => v.tree.core().rows.target_rows().len().min(1),
    }
}

pub fn copy_value(id: u64, row: usize, path: &str) -> Option<String> {
    get(id)?.table.copy_value(row, path)
}

pub fn copy_json(id: u64, rows: &[usize]) -> String {
    get(id).map(|v| v.table.copy_json(rows)).unwrap_or_default()
}

pub fn copy_csv(id: u64, rows: &[usize]) -> String {
    let docs: Vec<lumio_domain::doc::Doc> = rows.iter().filter_map(|&r| doc(id, r)).collect();
    lumio_domain::exporter::to_csv(&docs)
}

/// Columns of the loaded rows for an export (every leaf path, typed from the first 200 rows).
pub fn export_columns(id: u64) -> Vec<lumio_domain::schema::ColumnField> {
    let Some(v) = get(id) else { return Vec::new() };
    let store = v.full.borrow().clone();
    let schema = store.with_head(200, lumio_domain::schema::infer_schema);
    let paths = store.leaf_paths();
    let mut cols = lumio_domain::schema::merge_columns(Some(&schema), &[]);
    let known: std::collections::HashSet<String> = cols.iter().map(|c| c.path.clone()).collect();
    cols.extend(paths.into_iter().filter(|p| !known.contains(p)).map(lumio_domain::schema::ColumnField::new));
    cols
}

/// Routes an event of the shown tab's views: 0 table, 1 tree, 2 JSON.
pub fn route(view: u8, e: EventData) -> bool {
    let Some(v) = SHOWN.with(Cell::get).and_then(get) else { return false };
    match view {
        0 => v.table.handle_event(e),
        1 => v.tree.handle_event(e),
        _ => v.json.handle_event(e),
    }
}

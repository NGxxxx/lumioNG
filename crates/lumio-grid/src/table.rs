//! Table view glue: owns the documents, column layout, sort indicators, selection and pending
//! overlay, and exposes them as lazy Slint models for `DataTable` (`ui/data_grid.slint`).
//!
//! Row virtualization is the ListView's; column virtualization is done here: a row's cell list
//! holds only the unpinned columns inside [`ColumnLayout::window`] plus the pinned columns.
//!
//! Documents live in a [`DocStore`]: only the rows a view asks for are parsed (bounded cache), and
//! staged edits are applied per document when that document is read.
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;

use lumio_domain::cell_preview::{preview_cell_local, DEFAULT_PREVIEW_MAX};
use lumio_domain::celledit::set_by_path;
use lumio_domain::colwidth::{compute_column_widths, COLWIDTH_SAMPLE};
use lumio_domain::doc::Doc;
use lumio_domain::docid::id_json;
use lumio_domain::extjson::clipboard_text_of;
use lumio_domain::grid::{cycle_sort, SortDir, SortKey};
use lumio_domain::grid_nav::NavState;
use lumio_domain::pending_edits::{pending_key, pending_keys, PendingEdit};
use lumio_domain::schema::{get_by_path, get_by_segments, limit_columns_to_depth, merge_columns, CollectionSchema, ColumnField};
use slint::{Model, ModelRc, SharedString, VecModel};

use crate::common::{ActionHandler, FnModel, GridAction, NavKey, RowNav};
use crate::keys::{key_from_slint, GridKey};
use crate::layout::{merge_order, present_in_order, resized_width, ColumnLayout, Hit};
use crate::store::{DocRef, DocStore};
use crate::types::{preview_style, CellData, EventData, EventKind, GridEvent, HeaderData, Mods, StateData};

/// The persistable part of the table layout (the legacy `lumio.gridLayout.v1` entry has
/// `hidden`, `pinned`, `widths`; `order` is new — column reorder did not exist in 0.6.0).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TableLayout {
    pub hidden: Vec<String>,
    pub pinned: Vec<String>,
    pub widths: HashMap<String, f32>,
    pub order: Vec<String>,
}

type TzFn = Rc<dyn Fn(i64) -> i32>;

/// Window-free state of the table (all logic; unit-testable without Slint models).
pub struct TableCore {
    store: Rc<DocStore>,
    /// Staged edits by `_id` JSON, applied when a document is read.
    pending_by_id: HashMap<String, Vec<PendingEdit>>,
    pending: Vec<PendingEdit>,
    pending_keys: HashSet<String>,
    /// Column fields of the current docs (schema order, depth-limited).
    fields: Vec<ColumnField>,
    order: Vec<String>,
    widths: HashMap<String, f32>,
    pinned: HashSet<String>,
    hidden: HashSet<String>,
    sort: Vec<SortKey>,
    layout: ColumnLayout,
    segs: Vec<Vec<String>>,
    window: Range<usize>,
    pub rows: RowNav,
    cursor_path: Option<String>,
    row_offset: usize,
    preview_max: usize,
    tz: TzFn,
}

impl Default for TableCore {
    fn default() -> Self {
        TableCore {
            store: Rc::new(DocStore::default()),
            pending_by_id: HashMap::new(),
            pending: Vec::new(),
            pending_keys: HashSet::new(),
            fields: Vec::new(),
            order: Vec::new(),
            widths: HashMap::new(),
            pinned: HashSet::new(),
            hidden: HashSet::new(),
            sort: Vec::new(),
            layout: ColumnLayout::default(),
            segs: Vec::new(),
            window: 0..0,
            rows: RowNav::default(),
            cursor_path: None,
            row_offset: 0,
            preview_max: DEFAULT_PREVIEW_MAX,
            tz: Rc::new(|_| 0),
        }
    }
}

/// Width of the row-number column for `n` rows (+ page offset).
fn rownum_width(last_number: usize) -> f32 {
    let digits = last_number.max(1).to_string().len() as f32;
    (digits * 8.0 + 18.0).max(40.0)
}

/// What a mutation needs to notify; applied once the core borrow is released.
#[derive(Default)]
struct Changes {
    reset: bool,
    rows_all: bool,
    rows: Vec<usize>,
    sel_all: bool,
    sel: Vec<usize>,
    header: bool,
    state: bool,
    actions: Vec<GridAction>,
}

impl TableCore {
    /// The page's documents (without staged edits).
    pub fn store(&self) -> &Rc<DocStore> {
        &self.store
    }

    /// Number of rows (documents) of the page.
    pub fn doc_count(&self) -> usize {
        self.store.len()
    }

    /// Document of `row` with staged edits applied (parsed on demand, cached).
    pub fn doc(&self, row: usize) -> Option<DocRef<'_>> {
        self.store.get(row).map(|d| self.overlay(d))
    }

    /// `doc` without filling the store's cache (bulk reads).
    fn doc_uncached(&self, row: usize) -> Option<DocRef<'_>> {
        self.store.load(row).map(|d| self.overlay(d))
    }

    /// Staged values applied (like `overlay_pending`, one document at a time).
    fn overlay<'a>(&self, base: DocRef<'a>) -> DocRef<'a> {
        if self.pending_by_id.is_empty() {
            return base;
        }
        match id_json(&base).and_then(|id| self.pending_by_id.get(&id)) {
            None => base,
            Some(edits) => {
                let doc = edits.iter().fold((*base).clone(), |acc, p| set_by_path(&acc, &p.path, p.after.clone()));
                DocRef::Shared(Rc::new(doc))
            }
        }
    }

    pub fn layout(&self) -> &ColumnLayout {
        &self.layout
    }

    pub fn window(&self) -> Range<usize> {
        self.window.clone()
    }

    pub fn sort_keys(&self) -> &[SortKey] {
        &self.sort
    }

    pub fn cursor_col(&self) -> Option<usize> {
        self.cursor_path.as_deref().and_then(|p| self.layout.index_of(p))
    }

    pub fn table_layout(&self) -> TableLayout {
        let mut hidden: Vec<String> = self.hidden.iter().cloned().collect();
        hidden.sort();
        TableLayout {
            hidden,
            pinned: self.layout.paths[..self.layout.pinned].to_vec(),
            widths: self.widths.clone(),
            order: self.order.clone(),
        }
    }

    fn set_store(&mut self, store: Rc<DocStore>, schema: Option<&CollectionSchema>, max_depth: Option<usize>) {
        self.store = store;
        // = merge_columns(schema, all docs): schema fields, then paths found only in the page
        // (the store scans its text for paths without parsing values).
        let mut fields = merge_columns(schema, &[]);
        let known: HashSet<String> = fields.iter().map(|f| f.path.clone()).collect();
        fields.extend(self.store.leaf_paths().into_iter().filter(|p| !known.contains(p)).map(ColumnField::new));
        self.fields = limit_columns_to_depth(&fields, max_depth);
        let missing: Vec<ColumnField> =
            self.fields.iter().filter(|f| !self.widths.contains_key(&f.path)).cloned().collect();
        if !missing.is_empty() {
            let w = self.store.with_head(COLWIDTH_SAMPLE, |head| compute_column_widths(&missing, head));
            self.widths.extend(w);
        }
        self.rows.nav = NavState::default();
        // New page: back to the top-left; the bumped scroll-seq also makes the component report
        // its real viewport (see `changed scroll-seq` in data_grid.slint).
        self.rows.request_scroll(0.0, 0.0);
        self.rebuild_overlay();
        self.relayout();
    }

    fn rebuild_overlay(&mut self) {
        self.pending_keys = pending_keys(&self.pending);
        self.pending_by_id.clear();
        for p in &self.pending {
            self.pending_by_id.entry(p.id_json.clone()).or_default().push(p.clone());
        }
    }

    /// Recompute display order, positions and the column window.
    fn relayout(&mut self) {
        let current: Vec<String> =
            self.fields.iter().map(|f| f.path.clone()).filter(|p| !self.hidden.contains(p)).collect();
        self.order = merge_order(&self.order, &current);
        let display = present_in_order(&self.order, &current);
        let last = self.row_offset + self.store.len();
        self.layout = ColumnLayout::build(&display, &self.widths, &self.pinned, rownum_width(last));
        self.segs = self.layout.paths.iter().map(|p| p.split('.').map(str::to_string).collect()).collect();
        self.window = self.compute_window();
    }

    fn compute_window(&self) -> Range<usize> {
        self.layout.window(self.rows.scroll_x, self.rows.viewport_w, self.cursor_col())
    }

    fn field(&self, path: &str) -> Option<&ColumnField> {
        self.fields.iter().find(|f| f.path == path)
    }

    /// Header cells, unpinned first then pinned (draw order: pinned on top).
    pub fn header(&self) -> Vec<HeaderData> {
        let l = &self.layout;
        let multi = self.sort.len() > 1;
        (l.pinned..l.len())
            .chain(0..l.pinned)
            .map(|i| {
                let path = &l.paths[i];
                let badge = self.field(path).and_then(|f| {
                    f.ty.map(|t| format!("{}{}", t.as_str(), if f.mixed == Some(true) { "*" } else { "" }))
                });
                let (sort, rank) = match self.sort.iter().position(|k| &k.path == path) {
                    Some(r) => (self.sort[r].dir.as_i32(), if multi { r as i32 + 1 } else { 0 }),
                    None => (0, 0),
                };
                (
                    SharedString::from(badge.unwrap_or_default()),
                    i as i32,
                    i < l.pinned,
                    sort,
                    rank,
                    SharedString::from(path.as_str()),
                    l.widths[i],
                    l.xs[i],
                )
            })
            .collect()
    }

    /// Cells drawn for `row`: the unpinned window, then the pinned columns.
    pub fn cells(&self, row: usize) -> Option<Vec<CellData>> {
        let doc = self.doc(row)?;
        let id = if self.pending_keys.is_empty() { None } else { id_json(&doc) };
        let l = &self.layout;
        let cells = self
            .window
            .clone()
            .chain(0..l.pinned)
            .map(|c| {
                let p = preview_cell_local(get_by_segments(&doc, &self.segs[c]), self.preview_max, &*self.tz);
                let (kind, right) = preview_style(&p);
                let pending = id.as_ref().is_some_and(|id| self.pending_keys.contains(&pending_key(id, &l.paths[c])));
                (c as i32, kind, pending, c < l.pinned, right, SharedString::from(p.text), l.widths[c], l.xs[c])
            })
            .collect();
        Some(cells)
    }

    pub fn state(&self) -> StateData {
        let l = &self.layout;
        self.rows.state(
            l.content_w,
            self.cursor_col().map_or(-1, |c| c as i32),
            l.fixed_w,
            self.row_offset as i32,
            l.rownum_w,
        )
    }

    // ── copy helpers ────────────────────────────────────────────────────────────────────────

    /// Clipboard text of one cell (legacy `clipboardTextOf`): containers as pretty JSON, leaves as
    /// their display text; empty for a missing field.
    pub fn copy_value(&self, row: usize, path: &str) -> Option<String> {
        let doc = self.doc(row)?;
        Some(get_by_path(&doc, path).map(clipboard_text_of).unwrap_or_default())
    }

    /// Pretty Canonical ExtJSON array of the given rows (legacy `toJsonArray`).
    pub fn copy_json(&self, rows: &[usize]) -> String {
        let held: Vec<DocRef<'_>> = rows.iter().filter_map(|&r| self.doc_uncached(r)).collect();
        let docs: Vec<&Doc> = held.iter().map(|d| &**d).collect();
        serde_json::to_string_pretty(&docs).unwrap_or_default()
    }

    /// `_id` as Canonical ExtJSON.
    pub fn copy_id(&self, row: usize) -> Option<String> {
        self.doc(row).and_then(|d| id_json(&d))
    }

    // ── mutations (return what to notify) ───────────────────────────────────────────────────

    fn apply_nav(&mut self, next: NavState, ch: &mut Changes) {
        ch.sel.extend(self.rows.set_nav(next));
        if let Some(c) = self.rows.cursor() {
            self.rows.ensure_row_visible(c);
        }
        ch.state = true;
        ch.actions.push(GridAction::SelectionChanged);
    }

    fn set_cursor_col(&mut self, col: usize, ch: &mut Changes) {
        self.cursor_path = self.layout.paths.get(col).cloned();
        if let Some(x) = self.layout.scroll_to_column(col, self.rows.scroll_x, self.rows.viewport_w) {
            let y = self.rows.scroll_y;
            self.rows.request_scroll(x, y);
        }
        self.refresh_window(ch);
        ch.state = true;
    }

    fn refresh_window(&mut self, ch: &mut Changes) {
        let w = self.compute_window();
        if w != self.window {
            self.window = w;
            ch.rows_all = true;
        }
    }

    fn relayout_changes(&mut self, ch: &mut Changes) {
        self.relayout();
        ch.header = true;
        ch.rows_all = true;
        ch.state = true;
    }

    fn event(&mut self, e: &GridEvent, ch: &mut Changes) -> bool {
        let row = usize::try_from(e.row).ok();
        let col_path = |s: &Self, c: i32| usize::try_from(c).ok().and_then(|c| s.layout.paths.get(c).cloned());
        match e.kind {
            EventKind::Viewport => {
                let r = &mut self.rows;
                r.scroll_x = e.x;
                r.scroll_y = e.y;
                if e.w > 0.0 {
                    r.viewport_w = e.w;
                }
                if e.h > 0.0 {
                    r.viewport_h = e.h;
                }
                self.refresh_window(ch);
                true
            }
            EventKind::CellPress => {
                let Some(row) = row.filter(|&r| r < self.store.len()) else { return false };
                if let Hit::Column(c) = self.layout.hit(e.x, e.w) {
                    self.cursor_path = self.layout.paths.get(c).cloned();
                    self.refresh_window(ch);
                }
                let next = self.rows.click(row, e.mods);
                self.apply_nav(next, ch);
                true
            }
            EventKind::CellDouble => {
                let Some(row) = row.filter(|&r| r < self.store.len()) else { return false };
                match self.layout.hit(e.x, e.w) {
                    Hit::Column(c) => ch.actions.push(GridAction::EditCell { row, path: self.layout.paths[c].clone() }),
                    _ => ch.actions.push(GridAction::OpenDocument { row }),
                }
                true
            }
            EventKind::CellContext => {
                let Some(row) = row.filter(|&r| r < self.store.len()) else { return false };
                let path = match self.layout.hit(e.x, e.w) {
                    Hit::Column(c) => {
                        self.cursor_path = self.layout.paths.get(c).cloned();
                        Some(self.layout.paths[c].clone())
                    }
                    _ => None,
                };
                let next = self.rows.context(row);
                self.apply_nav(next, ch);
                let (x, y) = e.text.split_once(',').map_or((0.0, 0.0), |(a, b)| {
                    (a.trim().parse().unwrap_or(0.0), b.trim().parse().unwrap_or(0.0))
                });
                ch.actions.push(GridAction::ContextMenu { row, path, x, y });
                true
            }
            EventKind::HeaderClick => {
                let Some(path) = col_path(self, e.col) else { return false };
                self.sort = cycle_sort(&self.sort, &path, e.mods.shift);
                ch.header = true;
                ch.actions.push(GridAction::Sort(self.sort.clone()));
                true
            }
            EventKind::HeaderContext => {
                let Some(path) = col_path(self, e.col) else { return false };
                ch.actions.push(GridAction::HeaderMenu { path, x: e.x, y: e.y });
                true
            }
            EventKind::Resize => {
                let Some(path) = col_path(self, e.col) else { return false };
                let w = resized_width(e.w);
                if self.widths.get(&path) != Some(&w) {
                    self.widths.insert(path, w);
                    self.relayout_changes(ch);
                }
                true
            }
            EventKind::ResizeEnd => {
                ch.actions.push(GridAction::LayoutChanged);
                true
            }
            EventKind::Move => {
                let Ok(from) = usize::try_from(e.col) else { return false };
                if from >= self.layout.len() {
                    return false;
                }
                let display = self.layout.reorder(from, e.x);
                if display != self.layout.paths {
                    // Display order first (pinned_first keeps relative order), then absent saved paths.
                    let rest: Vec<String> = self.order.iter().filter(|p| !display.contains(p)).cloned().collect();
                    self.order = display;
                    self.order.extend(rest);
                    self.relayout_changes(ch);
                    ch.actions.push(GridAction::LayoutChanged);
                }
                true
            }
            EventKind::Key => self.key(&e.text, e.mods, ch),
            _ => false,
        }
    }

    fn key(&mut self, text: &str, mods: Mods, ch: &mut Changes) -> bool {
        let Some(key) = key_from_slint(text) else { return false };
        let n = self.store.len();
        let cursor = self.rows.cursor();
        if mods.command() {
            match key {
                GridKey::Char('a' | 'A') => {
                    let next = NavState { selected: (0..n).collect(), ..self.rows.nav.clone() };
                    ch.sel_all = true;
                    self.rows.set_nav(next);
                    ch.state = true;
                    ch.actions.push(GridAction::SelectionChanged);
                }
                GridKey::Char('i' | 'I') => {
                    let sel = &self.rows.nav.selected;
                    let inverted: BTreeSet<usize> = (0..n).filter(|r| !sel.contains(r)).collect();
                    let next = NavState { selected: inverted, ..self.rows.nav.clone() };
                    ch.sel_all = true;
                    self.rows.set_nav(next);
                    ch.actions.push(GridAction::SelectionChanged);
                }
                GridKey::Char('c' | 'C') => {
                    let rows = self.rows.target_rows();
                    if rows.is_empty() {
                        return false;
                    }
                    ch.actions.push(GridAction::Copy(self.copy_json(&rows)));
                }
                GridKey::Delete => ch.actions.push(GridAction::DeleteSelected),
                GridKey::Insert => ch.actions.push(GridAction::DuplicateSelected),
                GridKey::Home | GridKey::End => {
                    let nk = self.rows.key(key, mods, n);
                    let NavKey::Nav(next) = nk else { return false };
                    self.apply_nav(next, ch);
                }
                _ => return false,
            }
            return true;
        }
        if let NavKey::Nav(next) = self.rows.key(key, mods, n) {
            self.apply_nav(next, ch);
            return true;
        }
        let cols = self.layout.len();
        match key {
            GridKey::Left | GridKey::Char('h') | GridKey::Right | GridKey::Char('l') if cols > 0 => {
                let delta: isize = if matches!(key, GridKey::Left | GridKey::Char('h')) { -1 } else { 1 };
                let next = match self.cursor_col() {
                    None => 0,
                    Some(c) => (c as isize + delta).clamp(0, cols as isize - 1) as usize,
                };
                self.set_cursor_col(next, ch);
                if cursor.is_none() && n > 0 {
                    let nav = self.rows.click(0, Mods::default());
                    self.apply_nav(nav, ch);
                }
            }
            GridKey::Enter | GridKey::F2 => {
                let Some(row) = cursor else { return false };
                let path = self.cursor_path.clone().or_else(|| self.layout.paths.first().cloned());
                match path {
                    Some(path) => ch.actions.push(GridAction::EditCell { row, path }),
                    None => ch.actions.push(GridAction::OpenDocument { row }),
                }
            }
            GridKey::Escape => {
                let next = NavState { cursor: self.rows.nav.cursor, anchor: None, selected: BTreeSet::new() };
                ch.sel.extend(self.rows.set_nav(next));
                ch.actions.push(GridAction::Escape);
            }
            GridKey::Char(' ') | GridKey::Char('e') => {
                let Some(row) = cursor else { return false };
                ch.actions.push(GridAction::Peek { row, edit: key == GridKey::Char('e') });
            }
            GridKey::Char(']') => ch.actions.push(GridAction::NextPage),
            GridKey::Char('[') => ch.actions.push(GridAction::PrevPage),
            GridKey::Char('/') => ch.actions.push(GridAction::FocusSearch),
            GridKey::Char('g') => {
                let (Some(row), Some(path)) = (cursor, self.cursor_path.clone()) else { return false };
                ch.actions.push(GridAction::FollowRef { row, path });
            }
            GridKey::Insert => ch.actions.push(GridAction::NewDocument),
            _ => return false,
        }
        true
    }
}

/// The table glue. Create one per table instance, hand its four models to the `DataTable`
/// component and route the component's `event` callback to [`DataTableGrid::handle_event`].
pub struct DataTableGrid {
    core: Rc<RefCell<TableCore>>,
    header: Rc<VecModel<HeaderData>>,
    rows: Rc<FnModel<ModelRc<CellData>>>,
    selected: Rc<FnModel<bool>>,
    state: Rc<FnModel<StateData>>,
    on_action: RefCell<Option<ActionHandler>>,
}

impl DataTableGrid {
    pub fn new() -> Rc<Self> {
        let core = Rc::new(RefCell::new(TableCore::default()));
        let rows = {
            let (c1, c2) = (core.clone(), core.clone());
            FnModel::new(
                move || c1.borrow().store.len(),
                move |r| c2.borrow().cells(r).map(|v| ModelRc::new(VecModel::from(v))),
            )
        };
        let selected = {
            let (c1, c2) = (core.clone(), core.clone());
            FnModel::new(
                move || c1.borrow().store.len(),
                move |r| {
                    let c = c2.borrow();
                    (r < c.store.len()).then(|| c.rows.nav.selected.contains(&r))
                },
            )
        };
        let state = {
            let c = core.clone();
            FnModel::new(|| 1, move |r| (r == 0).then(|| c.borrow().state()))
        };
        Rc::new(DataTableGrid {
            core,
            header: Rc::new(VecModel::default()),
            rows: Rc::new(rows),
            selected: Rc::new(selected),
            state: Rc::new(state),
            on_action: RefCell::new(None),
        })
    }

    // ── models for the component ────────────────────────────────────────────────────────────
    pub fn header_model(&self) -> ModelRc<HeaderData> {
        ModelRc::from(self.header.clone())
    }
    pub fn rows_model(&self) -> ModelRc<ModelRc<CellData>> {
        ModelRc::from(self.rows.clone())
    }
    pub fn selected_model(&self) -> ModelRc<bool> {
        ModelRc::from(self.selected.clone())
    }
    pub fn state_model(&self) -> ModelRc<StateData> {
        ModelRc::from(self.state.clone())
    }

    /// Read access to the state (docs, layout, selection…).
    pub fn core(&self) -> std::cell::Ref<'_, TableCore> {
        self.core.borrow()
    }

    /// Host callback for everything the grid cannot do itself.
    pub fn on_action(&self, f: impl Fn(&GridAction) + 'static) {
        *self.on_action.borrow_mut() = Some(Box::new(f));
    }

    /// The component's `event` callback.
    pub fn handle_event(&self, e: EventData) -> bool {
        let e = GridEvent::from(e);
        let mut ch = Changes::default();
        let handled = self.core.borrow_mut().event(&e, &mut ch);
        self.commit(ch);
        handled
    }

    // ── host API ────────────────────────────────────────────────────────────────────────────

    /// New page of documents. Columns come from `merge_columns(schema, docs)` limited to
    /// `max_depth` (`GridDepthSelect`); widths are computed for columns without one.
    /// Clears the selection (row indices refer to the old page).
    ///
    /// Hosts with Canonical ExtJSON text (the core's pages) use
    /// `set_store(Rc::new(DocStore::from_raw(..)), …)` instead: same result, ~15× less memory.
    pub fn set_docs(&self, docs: Rc<Vec<Doc>>, schema: Option<&CollectionSchema>, max_depth: Option<usize>) {
        self.set_store(Rc::new(DocStore::from_docs(docs)), schema, max_depth);
    }

    /// New page from a [`DocStore`] (share the same `Rc` with the Tree and JSON views).
    pub fn set_store(&self, store: Rc<DocStore>, schema: Option<&CollectionSchema>, max_depth: Option<usize>) {
        self.core.borrow_mut().set_store(store, schema, max_depth);
        self.commit(Changes { reset: true, header: true, state: true, ..Changes::default() });
    }

    /// Apply a saved layout (call before or after `set_docs`).
    pub fn set_layout(&self, l: &TableLayout) {
        {
            let mut c = self.core.borrow_mut();
            c.hidden = l.hidden.iter().cloned().collect();
            c.pinned = l.pinned.iter().cloned().collect();
            c.widths.extend(l.widths.iter().map(|(k, v)| (k.clone(), *v)));
            c.order = l.order.clone();
            c.relayout();
        }
        self.commit(Changes { rows_all: true, header: true, state: true, ..Changes::default() });
    }

    pub fn layout(&self) -> TableLayout {
        self.core.borrow().table_layout()
    }

    pub fn set_pinned(&self, path: &str, pinned: bool) {
        self.mutate_layout(|c| {
            if pinned {
                c.pinned.insert(path.to_string());
            } else {
                c.pinned.remove(path);
            }
        });
    }

    pub fn set_hidden(&self, path: &str, hidden: bool) {
        self.mutate_layout(|c| {
            if hidden {
                c.hidden.insert(path.to_string());
            } else {
                c.hidden.remove(path);
            }
        });
    }

    pub fn set_width(&self, path: &str, w: f32) {
        self.mutate_layout(|c| {
            c.widths.insert(path.to_string(), resized_width(w));
        });
    }

    fn mutate_layout(&self, f: impl FnOnce(&mut TableCore)) {
        let mut ch = Changes::default();
        {
            let mut c = self.core.borrow_mut();
            f(&mut c);
            c.relayout_changes(&mut ch);
        }
        ch.actions.push(GridAction::LayoutChanged);
        self.commit(ch);
    }

    /// Sort indicators (e.g. from a saved layout); does not emit `Sort`.
    pub fn set_sort(&self, keys: Vec<SortKey>) {
        self.core.borrow_mut().sort = keys;
        self.commit(Changes { header: true, ..Changes::default() });
    }

    pub fn sort_keys(&self) -> Vec<SortKey> {
        self.core.borrow().sort.clone()
    }

    /// Staged edits: drawn with the pending highlight and their new values.
    pub fn set_pending(&self, list: &[PendingEdit]) {
        {
            let mut c = self.core.borrow_mut();
            c.pending = list.to_vec();
            c.rebuild_overlay();
        }
        self.commit(Changes { rows_all: true, ..Changes::default() });
    }

    /// Index of the first row of the page (row numbers start at `offset + 1`).
    pub fn set_row_offset(&self, offset: usize) {
        {
            let mut c = self.core.borrow_mut();
            c.row_offset = offset;
            c.relayout();
        }
        self.commit(Changes { rows_all: true, header: true, state: true, ..Changes::default() });
    }

    /// Row height in logical px (UI size).
    pub fn set_row_height(&self, h: f32) {
        self.core.borrow_mut().rows.row_h = h.max(8.0);
        self.commit(Changes { state: true, ..Changes::default() });
    }

    /// Local-time offset in minutes east of UTC for an epoch-ms instant (dates show local time).
    pub fn set_tz_offset(&self, f: impl Fn(i64) -> i32 + 'static) {
        self.core.borrow_mut().tz = Rc::new(f);
        self.commit(Changes { rows_all: true, ..Changes::default() });
    }

    pub fn selected_rows(&self) -> Vec<usize> {
        self.core.borrow().rows.nav.selected.iter().copied().collect()
    }

    /// Cursor row and column path.
    pub fn cursor(&self) -> (Option<usize>, Option<String>) {
        let c = self.core.borrow();
        (c.rows.cursor(), c.cursor_path.clone())
    }

    pub fn select_rows(&self, rows: impl IntoIterator<Item = usize>) {
        let mut ch = Changes { sel_all: true, state: true, ..Changes::default() };
        {
            let mut c = self.core.borrow_mut();
            let n = c.store.len();
            let selected: BTreeSet<usize> = rows.into_iter().filter(|&r| r < n).collect();
            let cursor = selected.iter().next().copied();
            c.rows.set_nav(NavState { cursor, anchor: cursor, selected });
            if let Some(r) = cursor {
                c.rows.ensure_row_visible(r);
            }
        }
        ch.actions.push(GridAction::SelectionChanged);
        self.commit(ch);
    }

    /// Scroll so that `row` is visible (no selection change).
    pub fn scroll_to_row(&self, row: usize) {
        let moved = self.core.borrow_mut().rows.ensure_row_visible(row);
        if moved {
            self.commit(Changes { state: true, ..Changes::default() });
        }
    }

    pub fn copy_value(&self, row: usize, path: &str) -> Option<String> {
        self.core.borrow().copy_value(row, path)
    }
    pub fn copy_json(&self, rows: &[usize]) -> String {
        self.core.borrow().copy_json(rows)
    }
    pub fn copy_id(&self, row: usize) -> Option<String> {
        self.core.borrow().copy_id(row)
    }

    fn commit(&self, ch: Changes) {
        if ch.header {
            let next = self.core.borrow().header();
            if next.len() == self.header.row_count() {
                for (i, h) in next.into_iter().enumerate() {
                    if self.header.row_data(i).as_ref() != Some(&h) {
                        self.header.set_row_data(i, h);
                    }
                }
            } else {
                self.header.set_vec(next);
            }
        }
        if ch.reset {
            self.rows.reset();
            self.selected.reset();
        } else {
            if ch.rows_all {
                self.rows.changed_all();
            } else {
                for r in ch.rows {
                    self.rows.changed(r);
                }
            }
            if ch.sel_all {
                self.selected.changed_all();
            } else {
                for r in ch.sel {
                    self.selected.changed(r);
                }
            }
        }
        if ch.state || ch.reset {
            self.state.changed(0);
        }
        if !ch.actions.is_empty() {
            if let Some(f) = self.on_action.borrow().as_ref() {
                for a in &ch.actions {
                    f(a);
                }
            }
        }
    }
}

/// `SortDir` of a header's `sort` value (for hosts reading header models).
pub fn sort_dir_of(v: i32) -> Option<SortDir> {
    match v {
        1 => Some(SortDir::Asc),
        -1 => Some(SortDir::Desc),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use slint::platform::Key;

    fn doc(v: serde_json::Value) -> Doc {
        v.as_object().unwrap().clone()
    }

    fn docs(n: usize) -> Rc<Vec<Doc>> {
        Rc::new(
            (0..n)
                .map(|i| doc(json!({"_id": {"$oid": format!("{i:024x}")}, "name": format!("n{i}"), "age": {"$numberInt": i.to_string()}, "tags": ["a", "b"]})))
                .collect(),
        )
    }

    fn ev(kind: i32, row: i32, col: i32, x: f32, w: f32, mods: i32, text: &str) -> EventData {
        (col, 0.0, kind, mods, row, text.into(), w, x, 0.0)
    }

    fn key(k: Key) -> String {
        char::from(k).to_string()
    }

    fn grid(n: usize) -> (Rc<DataTableGrid>, Rc<RefCell<Vec<GridAction>>>) {
        let g = DataTableGrid::new();
        g.set_docs(docs(n), None, None);
        let log = Rc::new(RefCell::new(Vec::new()));
        let l = log.clone();
        g.on_action(move |a| l.borrow_mut().push(a.clone()));
        (g, log)
    }

    #[test]
    fn columns_header_and_cells() {
        let (g, _) = grid(3);
        let c = g.core();
        assert_eq!(c.layout().paths, vec!["_id", "name", "age", "tags"]);
        let h = c.header();
        assert_eq!(h.len(), 4);
        assert_eq!(h[1].5, "name");
        let cells = c.cells(1).unwrap();
        assert_eq!(cells.len(), 4);
        assert_eq!(cells[1].5, "n1");
        assert_eq!(cells[1].1, crate::types::kind::STRING);
        assert_eq!(cells[2].1, crate::types::kind::NUMBER);
        assert!(cells[2].4, "numbers right-aligned");
        assert!(c.cells(3).is_none());
        drop(c);
        assert_eq!(g.rows_model().row_count(), 3);
        assert_eq!(g.state_model().row_count(), 1);
    }

    #[test]
    fn header_click_cycles_sort_and_reports() {
        let (g, log) = grid(2);
        g.handle_event(ev(5, -1, 1, 0.0, 0.0, 0, ""));
        assert_eq!(g.sort_keys(), vec![SortKey::asc("name")]);
        g.handle_event(ev(5, -1, 2, 0.0, 0.0, 2, "")); // shift: add age
        assert_eq!(g.sort_keys(), vec![SortKey::asc("name"), SortKey::asc("age")]);
        let h = g.header_model().row_data(2).unwrap();
        assert_eq!((h.3, h.4), (1, 2), "age asc, rank 2");
        assert!(matches!(log.borrow().last(), Some(GridAction::Sort(k)) if k.len() == 2));
    }

    #[test]
    fn click_selects_and_sets_cursor_column() {
        let (g, log) = grid(10);
        let x = g.core().layout().xs[1] + 5.0;
        g.handle_event(ev(2, 4, 0, x, 0.0, 0, ""));
        assert_eq!(g.cursor(), (Some(4), Some("name".into())));
        assert_eq!(g.selected_rows(), vec![4]);
        assert_eq!(g.selected_model().row_data(4), Some(true));
        g.handle_event(ev(2, 6, 0, x, 0.0, 2, "")); // shift
        assert_eq!(g.selected_rows(), vec![4, 5, 6]);
        assert!(log.borrow().contains(&GridAction::SelectionChanged));
        let st = g.state_model().row_data(0).unwrap();
        assert_eq!((st.1, st.2), (1, 6), "cursor col 1, cursor row 6");
    }

    #[test]
    fn keyboard_navigation_copy_and_edit() {
        let (g, log) = grid(50);
        assert!(g.handle_event(ev(9, 0, 0, 0.0, 0.0, 0, &key(Key::DownArrow))));
        assert_eq!(g.cursor().0, Some(0));
        g.handle_event(ev(9, 0, 0, 0.0, 0.0, 0, "j"));
        g.handle_event(ev(9, 0, 0, 0.0, 0.0, 0, &key(Key::RightArrow)));
        assert_eq!(g.cursor(), (Some(1), Some("_id".into())));
        g.handle_event(ev(9, 0, 0, 0.0, 0.0, 0, "l"));
        assert_eq!(g.cursor().1.as_deref(), Some("name"));
        g.handle_event(ev(9, 0, 0, 0.0, 0.0, 0, &key(Key::F2)));
        assert_eq!(log.borrow().last(), Some(&GridAction::EditCell { row: 1, path: "name".into() }));
        g.handle_event(ev(9, 0, 0, 0.0, 0.0, 1, "c"));
        let Some(GridAction::Copy(text)) = log.borrow().last().cloned() else { panic!("copy") };
        assert!(text.starts_with('[') && text.contains("\"n1\""), "{text}");
        g.handle_event(ev(9, 0, 0, 0.0, 0.0, 1, "a"));
        assert_eq!(g.selected_rows().len(), 50);
        g.handle_event(ev(9, 0, 0, 0.0, 0.0, 0, &key(Key::Escape)));
        assert!(g.selected_rows().is_empty());
        assert!(!g.handle_event(ev(9, 0, 0, 0.0, 0.0, 0, "q")));
        g.handle_event(ev(9, 0, 0, 0.0, 0.0, 0, &key(Key::End)));
        assert_eq!(g.cursor().0, Some(49));
        let st = g.state_model().row_data(0).unwrap();
        assert!(st.7 > 0 && st.9 > 0.0, "scroll request to the end");
    }

    #[test]
    fn resize_move_and_pin() {
        let (g, log) = grid(3);
        g.handle_event(ev(7, -1, 1, 0.0, 300.0, 0, ""));
        assert_eq!(g.core().layout().widths[1], 300.0);
        g.handle_event(ev(10, -1, 1, 0.0, 0.0, 0, ""));
        assert_eq!(log.borrow().last(), Some(&GridAction::LayoutChanged));
        // drag "tags" (col 3) to the far left
        g.handle_event(ev(8, -1, 3, 0.0, 0.0, 0, ""));
        assert_eq!(g.core().layout().paths, vec!["tags", "_id", "name", "age"]);
        g.set_pinned("age", true);
        let c = g.core();
        assert_eq!(c.layout().paths[0], "age");
        assert_eq!(c.layout().pinned, 1);
        let h = c.header();
        assert!(h.last().unwrap().2, "pinned header drawn last");
        let cells = c.cells(0).unwrap();
        assert!(cells.last().unwrap().3, "pinned cell drawn last");
        drop(c);
        let l = g.layout();
        assert_eq!(l.pinned, vec!["age"]);
        assert_eq!(l.widths["name"], 300.0);
        let g2 = DataTableGrid::new();
        g2.set_layout(&l);
        g2.set_docs(docs(1), None, None);
        assert_eq!(g2.core().layout().paths, g.core().layout().paths);
    }

    #[test]
    fn column_window_limits_cells() {
        let g = DataTableGrid::new();
        let wide: Vec<Doc> =
            (0..3).map(|i| doc(serde_json::Value::Object((0..60).map(|c| (format!("f{c}"), json!(i))).collect()))).collect();
        g.set_docs(Rc::new(wide), None, None);
        g.handle_event((0, 400.0, 1, 0, 0, "".into(), 600.0, 0.0, 0.0));
        let n = g.core().cells(0).unwrap().len();
        assert!(n < 20, "only the visible window: {n}");
        // scroll right: window moves, cells change
        g.handle_event((0, 400.0, 1, 0, 0, "".into(), 600.0, 2000.0, 0.0));
        let first = g.core().cells(0).unwrap()[0].0;
        assert!(first > 10, "{first}");
    }

    #[test]
    fn pending_overlay_marks_cells() {
        let (g, _) = grid(3);
        let id = id_json(&g.core().doc(1).unwrap()).unwrap();
        g.set_pending(&[PendingEdit { id_json: id, path: "name".into(), before: Some(json!("n1")), after: json!("edited") }]);
        let cells = g.core().cells(1).unwrap();
        assert_eq!(cells[1].5, "edited");
        assert!(cells[1].2, "pending flag");
        assert!(!cells[2].2);
        assert!(!g.core().cells(0).unwrap()[1].2);
    }

    #[test]
    fn double_click_and_context_menu() {
        let (g, log) = grid(3);
        let x = g.core().layout().xs[2] + 1.0;
        g.handle_event(ev(3, 2, 0, x, 0.0, 0, ""));
        assert_eq!(log.borrow().last(), Some(&GridAction::EditCell { row: 2, path: "age".into() }));
        g.handle_event(ev(3, 2, 0, 1.0, 0.0, 0, ""));
        assert_eq!(log.borrow().last(), Some(&GridAction::OpenDocument { row: 2 }));
        g.handle_event(ev(4, 1, 0, x, 0.0, 0, "120,40"));
        assert_eq!(
            log.borrow().last(),
            Some(&GridAction::ContextMenu { row: 1, path: Some("age".into()), x: 120.0, y: 40.0 })
        );
        assert_eq!(g.copy_value(1, "tags").unwrap(), "[\n  \"a\",\n  \"b\"\n]");
        assert_eq!(g.copy_value(1, "nope").unwrap(), "");
        assert!(g.copy_id(0).unwrap().contains("$oid"));
    }

    fn raw_store(docs: &[Doc]) -> Rc<DocStore> {
        Rc::new(DocStore::from_raw(docs.iter().map(|d| serde_json::to_string(d).unwrap())))
    }

    #[test]
    fn raw_store_draws_like_parsed_docs() {
        let mut mixed: Vec<Doc> = docs(40).to_vec();
        mixed[33].insert("late".into(), json!({"deep": {"x": 1}, "w": {"$date": {"$numberLong": "5"}}}));
        let schema = lumio_domain::schema::infer_schema(&mixed[..5]);
        let (a, b) = (DataTableGrid::new(), DataTableGrid::new());
        a.set_docs(Rc::new(mixed.clone()), Some(&schema), None);
        b.set_store(raw_store(&mixed), Some(&schema), None);
        let (ca, cb) = (a.core(), b.core());
        assert_eq!(ca.layout().paths, cb.layout().paths);
        assert!(cb.layout().paths.contains(&"late.deep.x".to_string()), "paths of every doc, not a sample");
        assert_eq!(ca.layout().widths, cb.layout().widths);
        assert_eq!(ca.header(), cb.header());
        for r in 0..40 {
            assert_eq!(ca.cells(r), cb.cells(r), "row {r}");
        }
        assert!(cb.store().cached() <= crate::store::CACHE_DOCS);
        assert_eq!(ca.copy_json(&[1, 33]), cb.copy_json(&[1, 33]));
        assert_eq!(ca.copy_value(33, "late.w"), cb.copy_value(33, "late.w"));
        assert_eq!(ca.copy_id(2), cb.copy_id(2));
        drop((ca, cb));
        let id = id_json(&mixed[3]).unwrap();
        let edit = PendingEdit { id_json: id, path: "name".into(), before: Some(json!("n3")), after: json!("x") };
        a.set_pending(std::slice::from_ref(&edit));
        b.set_pending(&[edit]);
        assert_eq!(a.core().cells(3), b.core().cells(3));
        assert_eq!(b.core().cells(3).unwrap()[1].5, "x");
        assert!(b.copy_json(&[3]).contains("\"x\""));
        assert_eq!(b.core().doc(4).unwrap().get("name"), Some(&json!("n4")));
    }

    #[test]
    fn depth_limit_and_rownum_width() {
        let g = DataTableGrid::new();
        g.set_docs(Rc::new(vec![doc(json!({"a": {"b": {"c": 1}}}))]), None, Some(1));
        assert_eq!(g.core().layout().paths, vec!["a"]);
        assert_eq!(rownum_width(9), 40.0);
        assert!(rownum_width(25_000) > 40.0);
    }
}

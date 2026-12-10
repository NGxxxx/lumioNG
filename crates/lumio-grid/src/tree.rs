//! Tree view glue for `DataTree`: documents flattened with `lumio_domain::tree_flatten`, rows
//! built lazily (values are resolved from the document only for instantiated rows).
//!
//! Documents come from a [`DocStore`]: a closed document row needs nothing parsed; only open
//! documents are flattened (parsed once per rebuild) and rows read values on demand.
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use lumio_domain::cell_preview::{preview_cell_local, DEFAULT_PREVIEW_MAX};
use lumio_domain::doc::Doc;
use lumio_domain::extjson::{bson_type_of, clipboard_text_of, describe_value, BsonType};
use lumio_domain::grid_nav::NavState;
use lumio_domain::tree_flatten::{field_path, flatten_docs, full_depth_paths};
use serde_json::Value;
use slint::{ModelRc, SharedString};

use crate::common::{ActionHandler, FnModel, GridAction, NavKey, RowNav};
use crate::keys::{key_from_slint, GridKey};
use crate::store::DocStore;
use crate::types::{kind_code, EventData, EventKind, GridEvent, Mods, StateData, TreeRowData};

/// One visible tree row without its value (resolved on demand through `parent` keys).
#[derive(Debug, Clone, PartialEq)]
pub struct TreeNode {
    pub path: String,
    pub key: String,
    pub parent: Option<usize>,
    pub depth: usize,
    pub doc_index: usize,
    pub expandable: bool,
    pub child_count: Option<usize>,
}

/// Flatten `docs` with the open set into owned nodes; `parent` = index of the parent row.
pub fn build_nodes(docs: &[Doc], open: &HashSet<String>) -> Vec<TreeNode> {
    let rows = flatten_docs(docs, open);
    let mut stack: Vec<usize> = Vec::new(); // row index per depth
    let mut out = Vec::with_capacity(rows.len());
    for (i, r) in rows.into_iter().enumerate() {
        stack.truncate(r.depth);
        let parent = r.depth.checked_sub(1).and_then(|d| stack.get(d).copied());
        stack.push(i);
        out.push(TreeNode {
            path: r.path,
            key: r.key,
            parent,
            depth: r.depth,
            doc_index: r.doc_index,
            expandable: r.expandable,
            child_count: r.child_count,
        });
    }
    out
}

/// [`build_nodes`] over a store: closed documents are not parsed (their row has
/// `child_count: None`; the row text counts fields when drawn); each open document is parsed once.
pub fn build_store_nodes(store: &DocStore, open: &HashSet<String>) -> Vec<TreeNode> {
    // Open paths per document, re-rooted at "#0" so one document can be flattened on its own.
    let mut by_doc: HashMap<usize, HashSet<String>> = HashMap::new();
    for p in open {
        let Some(rest) = p.strip_prefix('#') else { continue };
        let (num, tail) = rest.find('.').map_or((rest, ""), |i| rest.split_at(i));
        if let Ok(i) = num.parse::<usize>() {
            by_doc.entry(i).or_default().insert(format!("#0{tail}"));
        }
    }
    let mut out = Vec::with_capacity(store.len());
    for i in 0..store.len() {
        let doc = by_doc.get(&i).filter(|o| o.contains("#0")).and_then(|o| Some((o, store.load(i)?)));
        let Some((doc_open, doc)) = doc else {
            out.push(TreeNode {
                path: format!("#{i}"),
                key: String::new(),
                parent: None,
                depth: 0,
                doc_index: i,
                expandable: true,
                child_count: None,
            });
            continue;
        };
        let base = out.len();
        let prefix = format!("#{i}");
        for n in build_nodes(std::slice::from_ref(&*doc), doc_open) {
            out.push(TreeNode {
                path: format!("{prefix}{}", &n.path[2..]),
                parent: n.parent.map(|p| p + base),
                doc_index: i,
                ..n
            });
        }
    }
    out
}

/// Keys from the document down to `row` (empty for a document row).
pub fn key_chain(nodes: &[TreeNode], row: usize) -> Vec<&str> {
    let mut keys = Vec::new();
    let mut cur = Some(row);
    while let Some(i) = cur {
        let n = &nodes[i];
        if n.depth == 0 {
            break;
        }
        keys.push(n.key.as_str());
        cur = n.parent;
    }
    keys.reverse();
    keys
}

/// Value at a key chain: object keys or array indices (exact, unlike dot-path splitting).
pub fn resolve<'a>(doc: &'a Doc, keys: &[&str]) -> Option<&'a Value> {
    let (first, rest) = keys.split_first()?;
    let mut cur = doc.get(*first)?;
    for k in rest {
        cur = match cur {
            Value::Object(o) => o.get(*k)?,
            Value::Array(a) => a.get(k.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

/// `{ k: v, … }` one-line preview of a whole document (without `_id`), capped at `max` chars.
pub fn doc_preview(doc: &Doc, max: usize) -> String {
    let mut out = String::from("{ ");
    let mut first = true;
    for (k, v) in doc.iter().filter(|(k, _)| k.as_str() != "_id") {
        if out.chars().count() >= max {
            out.push_str(", …");
            break;
        }
        if !first {
            out.push_str(", ");
        }
        first = false;
        out.push_str(k);
        out.push_str(": ");
        out.push_str(&preview_cell_local(Some(v), 40, &|_| 0).text);
    }
    out.push_str(" }");
    out
}

/// Row text on one line, as 0.6.0's `white-space: nowrap` rows: a line break and the blanks
/// around it become one space (a Slint `Text` would wrap onto the next row).
fn one_line(s: &str) -> String {
    if !s.contains(['\n', '\r']) {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    for (i, line) in s.split(['\n', '\r']).enumerate() {
        let line = if i == 0 { line.trim_end() } else { line.trim() };
        if line.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(line);
    }
    out
}

type TzFn = Rc<dyn Fn(i64) -> i32>;

pub struct TreeCore {
    store: Rc<DocStore>,
    open: HashSet<String>,
    nodes: Vec<TreeNode>,
    pub rows: RowNav,
    row_offset: usize,
    tz: TzFn,
}

impl Default for TreeCore {
    fn default() -> Self {
        TreeCore {
            store: Rc::new(DocStore::default()),
            open: HashSet::new(),
            nodes: Vec::new(),
            rows: RowNav::default(),
            row_offset: 0,
            tz: Rc::new(|_| 0),
        }
    }
}

impl TreeCore {
    pub fn nodes(&self) -> &[TreeNode] {
        &self.nodes
    }

    pub fn store(&self) -> &Rc<DocStore> {
        &self.store
    }

    /// Value of a field row (a copy; `None` for a document row or a missing value).
    pub fn value(&self, row: usize) -> Option<Value> {
        self.with_value(row, |v| v.cloned())
    }

    fn with_value<R>(&self, row: usize, f: impl FnOnce(Option<&Value>) -> R) -> R {
        let Some(n) = self.nodes.get(row) else { return f(None) };
        match self.store.get(n.doc_index) {
            Some(doc) => f(resolve(&doc, &key_chain(&self.nodes, row))),
            None => f(None),
        }
    }

    pub fn row(&self, row: usize) -> Option<TreeRowData> {
        let n = self.nodes.get(row)?;
        let open = self.open.contains(&n.path);
        if n.depth == 0 {
            let doc = self.store.get(n.doc_index)?;
            let key = match doc.get("_id") {
                Some(id) => describe_value(id).display,
                None => (self.row_offset + n.doc_index + 1).to_string(),
            };
            let fields = n.child_count.unwrap_or_else(|| doc.keys().filter(|k| k.as_str() != "_id").count());
            let meta = format!("{{{fields}}}");
            let text = if open { String::new() } else { one_line(&doc_preview(&doc, DEFAULT_PREVIEW_MAX)) };
            return Some((0, n.expandable, key.into(), kind_code(Some(BsonType::Object)), meta.into(), open, text.into()));
        }
        self.with_value(row, |v| self.field_row(n, open, v))
    }

    fn field_row(&self, n: &TreeNode, open: bool, v: Option<&Value>) -> Option<TreeRowData> {
        let p = preview_cell_local(v, DEFAULT_PREVIEW_MAX, &*self.tz);
        let meta = match (v.map(bson_type_of), n.child_count) {
            (Some(BsonType::Array), Some(c)) => format!("[{c}]"),
            (Some(_), Some(c)) => format!("{{{c}}}"),
            (Some(t), None) => t.as_str().to_string(),
            (None, _) => String::new(),
        };
        let text = if open { String::new() } else { one_line(&p.text) };
        Some((
            n.depth as i32,
            n.expandable,
            SharedString::from(n.key.as_str()),
            kind_code(p.kind),
            meta.into(),
            open,
            text.into(),
        ))
    }

    fn rebuild(&mut self) {
        self.nodes = build_store_nodes(&self.store, &self.open);
    }

    /// Toggle row `row`; keeps the cursor on the same node (or the toggled row when the cursor was
    /// inside the collapsed subtree). Returns false when the row is not expandable.
    fn toggle(&mut self, row: usize) -> bool {
        let Some(n) = self.nodes.get(row).filter(|n| n.expandable) else { return false };
        let path = n.path.clone();
        if !self.open.remove(&path) {
            self.open.insert(path.clone());
        }
        let cursor_path = self.rows.cursor().and_then(|c| self.nodes.get(c)).map(|n| n.path.clone());
        self.rebuild();
        let cursor = cursor_path
            .and_then(|p| self.nodes.iter().position(|n| n.path == p))
            .unwrap_or(row);
        self.rows.nav = NavState { cursor: Some(cursor), anchor: Some(cursor), selected: BTreeSet::from([cursor]) };
        true
    }

    fn state(&self) -> StateData {
        self.rows.state(0.0, -1, 0.0, self.row_offset as i32, 0.0)
    }
}

#[derive(Default)]
struct Changes {
    reset: bool,
    sel: Vec<usize>,
    rows: Vec<usize>,
    state: bool,
    actions: Vec<GridAction>,
}

/// Tree view glue: hand its three models to `DataTree`, route `event` to `handle_event`.
pub struct DataTreeGrid {
    core: Rc<RefCell<TreeCore>>,
    rows: Rc<FnModel<TreeRowData>>,
    selected: Rc<FnModel<bool>>,
    state: Rc<FnModel<StateData>>,
    on_action: RefCell<Option<ActionHandler>>,
}

impl DataTreeGrid {
    pub fn new() -> Rc<Self> {
        let core = Rc::new(RefCell::new(TreeCore::default()));
        let (c1, c2, c3, c4, c5) = (core.clone(), core.clone(), core.clone(), core.clone(), core.clone());
        Rc::new(DataTreeGrid {
            rows: Rc::new(FnModel::new(move || c1.borrow().nodes.len(), move |r| c2.borrow().row(r))),
            selected: Rc::new(FnModel::new(
                move || c3.borrow().nodes.len(),
                move |r| {
                    let c = c4.borrow();
                    (r < c.nodes.len()).then(|| c.rows.nav.selected.contains(&r))
                },
            )),
            state: Rc::new(FnModel::new(|| 1, move |r| (r == 0).then(|| c5.borrow().state()))),
            core,
            on_action: RefCell::new(None),
        })
    }

    pub fn rows_model(&self) -> ModelRc<TreeRowData> {
        ModelRc::from(self.rows.clone())
    }
    pub fn selected_model(&self) -> ModelRc<bool> {
        ModelRc::from(self.selected.clone())
    }
    pub fn state_model(&self) -> ModelRc<StateData> {
        ModelRc::from(self.state.clone())
    }
    pub fn core(&self) -> std::cell::Ref<'_, TreeCore> {
        self.core.borrow()
    }
    pub fn on_action(&self, f: impl Fn(&GridAction) + 'static) {
        *self.on_action.borrow_mut() = Some(Box::new(f));
    }

    /// New page (expansion state is cleared: row paths are page indices).
    pub fn set_docs(&self, docs: Rc<Vec<Doc>>) {
        self.set_store(Rc::new(DocStore::from_docs(docs)));
    }

    /// New page from a [`DocStore`] (the same `Rc` the table uses).
    pub fn set_store(&self, store: Rc<DocStore>) {
        {
            let mut c = self.core.borrow_mut();
            c.store = store;
            c.open.clear();
            c.rows.nav = NavState::default();
            c.rows.request_scroll(0.0, 0.0);
            c.rebuild();
        }
        self.commit(Changes { reset: true, state: true, ..Changes::default() });
    }

    pub fn set_row_offset(&self, offset: usize) {
        self.core.borrow_mut().row_offset = offset;
        self.commit(Changes { reset: true, state: true, ..Changes::default() });
    }

    pub fn set_row_height(&self, h: f32) {
        self.core.borrow_mut().rows.row_h = h.max(8.0);
        self.commit(Changes { state: true, ..Changes::default() });
    }

    pub fn set_tz_offset(&self, f: impl Fn(i64) -> i32 + 'static) {
        self.core.borrow_mut().tz = Rc::new(f);
        self.commit(Changes { reset: true, ..Changes::default() });
    }

    /// Expand or collapse every document row (toolbar "expand all").
    pub fn set_all_docs_expanded(&self, expanded: bool) {
        {
            let mut c = self.core.borrow_mut();
            c.open = if expanded { (0..c.store.len()).map(|i| format!("#{i}")).collect() } else { HashSet::new() };
            c.rows.nav = NavState::default();
            c.rebuild();
        }
        self.commit(Changes { reset: true, state: true, ..Changes::default() });
    }

    /// Whether every document row is open.
    pub fn all_docs_expanded(&self) -> bool {
        let c = self.core.borrow();
        !c.store.is_empty() && (0..c.store.len()).all(|i| c.open.contains(&format!("#{i}")))
    }

    /// "Expand full depth" of one document (context menu).
    pub fn expand_full_depth(&self, doc_index: usize) {
        {
            let mut c = self.core.borrow_mut();
            let store = c.store.clone();
            let Some(doc) = store.load(doc_index) else { return };
            let paths = full_depth_paths(&doc, doc_index);
            c.open.extend(paths);
            c.rebuild();
        }
        self.commit(Changes { reset: true, state: true, ..Changes::default() });
    }

    pub fn handle_event(&self, e: EventData) -> bool {
        let e = GridEvent::from(e);
        let mut ch = Changes::default();
        let handled = self.event(&e, &mut ch);
        self.commit(ch);
        handled
    }

    fn event(&self, e: &GridEvent, ch: &mut Changes) -> bool {
        let mut c = self.core.borrow_mut();
        let row = usize::try_from(e.row).ok().filter(|&r| r < c.nodes.len());
        match e.kind {
            EventKind::Viewport => {
                c.rows.scroll_y = e.y;
                if e.h > 0.0 {
                    c.rows.viewport_h = e.h;
                }
                if e.w > 0.0 {
                    c.rows.viewport_w = e.w;
                }
                true
            }
            EventKind::Toggle => {
                let Some(row) = row else { return false };
                if c.toggle(row) {
                    ch.reset = true;
                    ch.state = true;
                }
                true
            }
            EventKind::RowPress => {
                let Some(row) = row else { return false };
                let next = c.rows.click(row, e.mods);
                ch.sel.extend(c.rows.set_nav(next));
                ch.state = true;
                ch.actions.push(GridAction::SelectionChanged);
                true
            }
            EventKind::RowContext => {
                let Some(row) = row else { return false };
                let next = c.rows.context(row);
                ch.sel.extend(c.rows.set_nav(next));
                ch.state = true;
                let n = &c.nodes[row];
                let path = (n.depth > 0).then(|| field_path(&n.path).to_string());
                ch.actions.push(GridAction::ContextMenu { row: n.doc_index, path, x: e.x, y: e.y });
                true
            }
            EventKind::CellDouble => {
                let Some(row) = row else { return false };
                let n = &c.nodes[row];
                ch.actions.push(if n.depth == 0 {
                    GridAction::OpenDocument { row: n.doc_index }
                } else {
                    GridAction::EditCell { row: n.doc_index, path: field_path(&n.path).to_string() }
                });
                true
            }
            EventKind::Key => Self::key(&mut c, &e.text, e.mods, ch),
            _ => false,
        }
    }

    fn key(c: &mut TreeCore, text: &str, mods: Mods, ch: &mut Changes) -> bool {
        let Some(key) = key_from_slint(text) else { return false };
        let n = c.nodes.len();
        let cursor = c.rows.cursor();
        if mods.command() {
            if key == GridKey::Char('c') || key == GridKey::Char('C') {
                let Some(row) = cursor else { return false };
                let text = match c.nodes[row].depth {
                    0 => c.store.get(c.nodes[row].doc_index).and_then(|d| serde_json::to_string_pretty(&*d).ok()).unwrap_or_default(),
                    _ => c.with_value(row, |v| v.map(clipboard_text_of).unwrap_or_default()),
                };
                ch.actions.push(GridAction::Copy(text));
                return true;
            }
            return false;
        }
        let go = |c: &mut TreeCore, next: NavState, ch: &mut Changes| {
            ch.sel.extend(c.rows.set_nav(next));
            if let Some(r) = c.rows.cursor() {
                c.rows.ensure_row_visible(r);
            }
            ch.state = true;
            ch.actions.push(GridAction::SelectionChanged);
        };
        if let NavKey::Nav(next) = c.rows.key(key, mods, n) {
            go(c, next, ch);
            return true;
        }
        let Some(row) = cursor else { return false };
        let node = c.nodes[row].clone();
        let open = c.open.contains(&node.path);
        match key {
            GridKey::Right | GridKey::Char('l') => {
                if node.expandable && !open {
                    c.toggle(row);
                    ch.reset = true;
                    ch.state = true;
                } else if node.expandable && row + 1 < n {
                    let next = lumio_domain::grid_nav::jump_to(&c.rows.nav, row as isize + 1, n);
                    go(c, next, ch);
                }
            }
            GridKey::Left | GridKey::Char('h') => {
                if node.expandable && open {
                    c.toggle(row);
                    ch.reset = true;
                    ch.state = true;
                } else if let Some(p) = node.parent {
                    let next = lumio_domain::grid_nav::jump_to(&c.rows.nav, p as isize, n);
                    go(c, next, ch);
                }
            }
            GridKey::Enter => {
                if node.expandable {
                    c.toggle(row);
                    ch.reset = true;
                    ch.state = true;
                } else {
                    ch.actions.push(GridAction::EditCell { row: node.doc_index, path: field_path(&node.path).to_string() });
                }
            }
            GridKey::Char(' ') => ch.actions.push(GridAction::Peek { row: node.doc_index, edit: false }),
            GridKey::Escape => {
                let next = NavState { cursor: c.rows.nav.cursor, anchor: None, selected: BTreeSet::new() };
                ch.sel.extend(c.rows.set_nav(next));
                ch.actions.push(GridAction::Escape);
            }
            _ => return false,
        }
        true
    }

    fn commit(&self, ch: Changes) {
        if ch.reset {
            self.rows.reset();
            self.selected.reset();
        } else {
            for r in ch.rows {
                self.rows.changed(r);
            }
            for r in ch.sel {
                self.selected.changed(r);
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use slint::platform::Key;
    use slint::Model;

    fn docs() -> Rc<Vec<Doc>> {
        Rc::new(vec![
            json!({"_id": 1, "a": {"b": [10, {"c": "x"}]}, "s": "hi"}).as_object().unwrap().clone(),
            json!({"_id": 2, "k.dot": {"z": null}}).as_object().unwrap().clone(),
        ])
    }

    fn ev(kind: i32, row: i32, mods: i32, text: &str) -> EventData {
        (0, 0.0, kind, mods, row, text.into(), 0.0, 0.0, 0.0)
    }

    #[test]
    fn nodes_parents_and_resolution() {
        let d = docs();
        let open: HashSet<String> = ["#0", "#0.a", "#0.a.b", "#1", "#1.k.dot"].iter().map(|s| s.to_string()).collect();
        let nodes = build_nodes(&d, &open);
        let keys: Vec<&str> = nodes.iter().map(|n| n.key.as_str()).collect();
        assert_eq!(keys, vec!["", "a", "b", "0", "1", "s", "", "k.dot", "z"]);
        assert_eq!(nodes[3].parent, Some(2));
        assert_eq!(nodes[5].parent, Some(0));
        assert_eq!(key_chain(&nodes, 4), vec!["a", "b", "1"]);
        assert_eq!(resolve(&d[0], &key_chain(&nodes, 4)), Some(&json!({"c": "x"})));
        // A key containing a dot resolves exactly.
        assert_eq!(resolve(&d[1], &key_chain(&nodes, 8)), Some(&Value::Null));
    }

    #[test]
    fn store_nodes_match_build_nodes() {
        let d = docs();
        let raw = DocStore::from_raw(d.iter().map(|x| serde_json::to_string(x).unwrap()));
        for open in [
            vec![],
            vec!["#1"],
            vec!["#0", "#0.a", "#0.a.b", "#1", "#1.k.dot"],
            vec!["#0.a", "#1", "#7"], // "#0.a" without "#0": doc 0 stays closed
        ] {
            let open: HashSet<String> = open.iter().map(|s| s.to_string()).collect();
            let mut want = build_nodes(&d, &open);
            let got = build_store_nodes(&raw, &open);
            for (w, g) in want.iter_mut().zip(&got) {
                if w.depth == 0 && g.child_count.is_none() {
                    w.child_count = None; // closed documents are not parsed
                }
            }
            assert_eq!(got, want, "{open:?}");
        }
    }

    #[test]
    fn raw_store_rows_match_parsed() {
        let d = docs();
        let (a, b) = (DataTreeGrid::new(), DataTreeGrid::new());
        a.set_docs(d.clone());
        b.set_store(Rc::new(DocStore::from_raw(d.iter().map(|x| serde_json::to_string(x).unwrap()))));
        for g in [&a, &b] {
            g.set_all_docs_expanded(true);
            g.expand_full_depth(0);
        }
        let rows = |g: &DataTreeGrid| (0..g.rows_model().row_count()).map(|r| g.rows_model().row_data(r)).collect::<Vec<_>>();
        assert_eq!(rows(&a), rows(&b));
        assert_eq!(b.core().value(4), Some(json!({"c": "x"})));
    }

    #[test]
    fn multi_line_previews_stay_on_one_line() {
        // 0.6.0 `.tree-row` is `white-space: nowrap`: a line break and the blanks around it show as one space.
        let g = DataTreeGrid::new();
        g.set_docs(Rc::new(vec![json!({"_id": 1, "s": "a\nb \r\n  c\rd"}).as_object().unwrap().clone()]));
        assert_eq!(g.rows_model().row_data(0).unwrap().6, "{ s: a b c d }");
        g.set_all_docs_expanded(true);
        assert_eq!(g.rows_model().row_data(1).unwrap().6, "a b c d");
        assert_eq!(one_line("a  b"), "a  b");
    }

    #[test]
    fn doc_preview_skips_id_and_caps() {
        let d = docs();
        assert_eq!(doc_preview(&d[0], 120), "{ a: { b: […] }, s: hi }");
        let long = json!({"x": "a".repeat(50), "y": "b".repeat(50), "z": 1}).as_object().unwrap().clone();
        assert!(doc_preview(&long, 30).ends_with(", … }"));
    }

    #[test]
    fn toggle_keys_and_actions() {
        let g = DataTreeGrid::new();
        let log = Rc::new(RefCell::new(Vec::new()));
        let l = log.clone();
        g.on_action(move |a| l.borrow_mut().push(a.clone()));
        g.set_docs(docs());
        assert_eq!(g.rows_model().row_count(), 2);
        let r0 = g.rows_model().row_data(0).unwrap();
        assert_eq!((r0.0, r0.1, r0.2.as_str(), r0.4.as_str()), (0, true, "1", "{2}"));
        g.handle_event(ev(20, 0, 0, "")); // toggle doc 0
        assert_eq!(g.rows_model().row_count(), 4);
        let a = g.rows_model().row_data(1).unwrap();
        assert_eq!((a.0, a.2.as_str(), a.4.as_str()), (1, "a", "{1}"));
        // keyboard: Down to "a", Right expands it, Right again moves to its child
        g.handle_event(ev(9, 0, 0, &char::from(Key::DownArrow).to_string()));
        g.handle_event(ev(9, 0, 0, &char::from(Key::RightArrow).to_string()));
        assert_eq!(g.rows_model().row_count(), 5);
        g.handle_event(ev(9, 0, 0, &char::from(Key::RightArrow).to_string()));
        assert_eq!(g.core().rows.cursor(), Some(2));
        g.handle_event(ev(9, 0, 0, &char::from(Key::LeftArrow).to_string())); // b is closed → parent
        assert_eq!(g.core().rows.cursor(), Some(1));
        g.handle_event(ev(9, 0, 0, &char::from(Key::LeftArrow).to_string())); // collapse a
        assert_eq!(g.rows_model().row_count(), 4);
        g.handle_event(ev(9, 0, 0, &char::from(Key::DownArrow).to_string())); // s
        g.handle_event(ev(9, 0, 1, "c"));
        assert_eq!(log.borrow().last(), Some(&GridAction::Copy("hi".into())));
        g.handle_event(ev(3, 2, 0, ""));
        assert_eq!(log.borrow().last(), Some(&GridAction::EditCell { row: 0, path: "s".into() }));
        g.handle_event(ev(22, 1, 0, ""));
        assert!(matches!(log.borrow().last(), Some(GridAction::ContextMenu { row: 0, path: Some(p), .. }) if p == "a"));
        g.set_all_docs_expanded(true);
        assert!(g.all_docs_expanded());
        g.expand_full_depth(0);
        // doc 0 fully open (#0 a b 0 1 c s), doc 1 only its own row open (#1 k.dot)
        assert_eq!(g.rows_model().row_count(), 7 + 2);
    }
}

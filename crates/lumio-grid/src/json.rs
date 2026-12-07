//! JSON view glue for `DataJson`: one block per document, pretty Canonical ExtJSON built only for
//! the blocks the ListView instantiates.
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use lumio_domain::doc::Doc;
use lumio_domain::grid_nav::NavState;
use slint::{ModelRc, SharedString};

use crate::common::{ActionHandler, FnModel, GridAction, NavKey, RowNav};
use crate::keys::{key_from_slint, GridKey};
use crate::store::{DocRef, DocStore};
use crate::types::{EventData, EventKind, GridEvent, JsonRowData, StateData};

/// Lines shown per document block; longer documents are cut with a "… N more lines" marker
/// (one Slint `Text` per block: a 50k-line document would be a huge single text layout).
pub const MAX_BLOCK_LINES: usize = 400;

/// Pretty JSON of `doc`, cut to `max_lines`; returns `(text, shown line count)`.
pub fn block_text(doc: &Doc, max_lines: usize) -> (String, usize) {
    let full = serde_json::to_string_pretty(doc).unwrap_or_default();
    let total = full.lines().count();
    if total <= max_lines {
        return (full, total);
    }
    let mut out: String = full.lines().take(max_lines).collect::<Vec<_>>().join("\n");
    out.push_str(&format!("\n… {} more lines", total - max_lines));
    (out, max_lines + 1)
}

#[derive(Default)]
pub struct JsonCore {
    store: Rc<DocStore>,
    pub rows: RowNav,
}

impl JsonCore {
    pub fn store(&self) -> &Rc<DocStore> {
        &self.store
    }

    pub fn row(&self, i: usize) -> Option<JsonRowData> {
        let doc = self.store.get(i)?;
        let (text, lines) = block_text(&doc, MAX_BLOCK_LINES);
        Some((i as i32, lines as i32, SharedString::from(text)))
    }
}

/// JSON view glue: hand its three models to `DataJson`, route `event` to `handle_event`.
pub struct DataJsonGrid {
    core: Rc<RefCell<JsonCore>>,
    rows: Rc<FnModel<JsonRowData>>,
    selected: Rc<FnModel<bool>>,
    state: Rc<FnModel<StateData>>,
    on_action: RefCell<Option<ActionHandler>>,
}

impl DataJsonGrid {
    pub fn new() -> Rc<Self> {
        let core = Rc::new(RefCell::new(JsonCore::default()));
        let (c1, c2, c3, c4, c5) = (core.clone(), core.clone(), core.clone(), core.clone(), core.clone());
        Rc::new(DataJsonGrid {
            rows: Rc::new(FnModel::new(move || c1.borrow().store.len(), move |r| c2.borrow().row(r))),
            selected: Rc::new(FnModel::new(
                move || c3.borrow().store.len(),
                move |r| {
                    let c = c4.borrow();
                    (r < c.store.len()).then(|| c.rows.nav.selected.contains(&r))
                },
            )),
            state: Rc::new(FnModel::new(|| 1, move |r| (r == 0).then(|| c5.borrow().rows.state(0.0, -1, 0.0, 0, 0.0)))),
            core,
            on_action: RefCell::new(None),
        })
    }

    pub fn rows_model(&self) -> ModelRc<JsonRowData> {
        ModelRc::from(self.rows.clone())
    }
    pub fn selected_model(&self) -> ModelRc<bool> {
        ModelRc::from(self.selected.clone())
    }
    pub fn state_model(&self) -> ModelRc<StateData> {
        ModelRc::from(self.state.clone())
    }
    pub fn core(&self) -> std::cell::Ref<'_, JsonCore> {
        self.core.borrow()
    }
    pub fn on_action(&self, f: impl Fn(&GridAction) + 'static) {
        *self.on_action.borrow_mut() = Some(Box::new(f));
    }

    pub fn set_docs(&self, docs: Rc<Vec<Doc>>) {
        self.set_store(Rc::new(DocStore::from_docs(docs)));
    }

    /// New page from a [`DocStore`] (the same `Rc` the table uses).
    pub fn set_store(&self, store: Rc<DocStore>) {
        {
            let mut c = self.core.borrow_mut();
            c.store = store;
            c.rows.nav = NavState::default();
            c.rows.request_scroll(0.0, 0.0);
        }
        self.rows.reset();
        self.selected.reset();
        self.state.changed(0);
    }

    pub fn selected_rows(&self) -> Vec<usize> {
        self.core.borrow().rows.target_rows()
    }

    pub fn handle_event(&self, e: EventData) -> bool {
        let e = GridEvent::from(e);
        let mut sel = Vec::new();
        let mut actions = Vec::new();
        let mut state = false;
        let handled = {
            let mut c = self.core.borrow_mut();
            let n = c.store.len();
            let row = usize::try_from(e.row).ok().filter(|&r| r < n);
            match e.kind {
                EventKind::Viewport => {
                    c.rows.scroll_y = e.y;
                    if e.h > 0.0 {
                        c.rows.viewport_h = e.h;
                    }
                    true
                }
                EventKind::RowPress | EventKind::RowContext => match row {
                    None => false,
                    Some(r) => {
                        let next = if e.kind == EventKind::RowPress { c.rows.click(r, e.mods) } else { c.rows.context(r) };
                        sel.extend(c.rows.set_nav(next));
                        state = true;
                        actions.push(if e.kind == EventKind::RowPress {
                            GridAction::SelectionChanged
                        } else {
                            GridAction::ContextMenu { row: r, path: None, x: e.x, y: e.y }
                        });
                        true
                    }
                },
                EventKind::CellDouble => match row {
                    None => false,
                    Some(r) => {
                        actions.push(GridAction::OpenDocument { row: r });
                        true
                    }
                },
                EventKind::Key => match key_from_slint(&e.text) {
                    None => false,
                    Some(GridKey::Char('c' | 'C')) if e.mods.command() => {
                        let rows = c.rows.target_rows();
                        let held: Vec<DocRef<'_>> = rows.iter().filter_map(|&r| c.store.load(r)).collect();
                        let docs: Vec<&Doc> = held.iter().map(|d| &**d).collect();
                        actions.push(GridAction::Copy(serde_json::to_string_pretty(&docs).unwrap_or_default()));
                        true
                    }
                    Some(_) if e.mods.command() => false,
                    Some(k) => match c.rows.key(k, e.mods, n) {
                        // No ensure_row_visible here: blocks have different heights; the
                        // component scrolls with ListView.ensure-row-visible on cursor change.
                        NavKey::Nav(next) => {
                            sel.extend(c.rows.set_nav(next));
                            state = true;
                            actions.push(GridAction::SelectionChanged);
                            true
                        }
                        NavKey::NotNav => match (k, c.rows.cursor()) {
                            (GridKey::Enter, Some(r)) => {
                                actions.push(GridAction::OpenDocument { row: r });
                                true
                            }
                            (GridKey::Char(' '), Some(r)) => {
                                actions.push(GridAction::Peek { row: r, edit: false });
                                true
                            }
                            (GridKey::Escape, _) => {
                                let next = NavState { cursor: c.rows.nav.cursor, anchor: None, selected: BTreeSet::new() };
                                sel.extend(c.rows.set_nav(next));
                                actions.push(GridAction::Escape);
                                true
                            }
                            _ => false,
                        },
                    },
                },
                _ => false,
            }
        };
        for r in sel {
            self.selected.changed(r);
        }
        if state {
            self.state.changed(0);
        }
        if let Some(f) = self.on_action.borrow().as_ref() {
            for a in &actions {
                f(a);
            }
        }
        handled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use slint::Model;

    #[test]
    fn block_text_caps_lines() {
        let d = json!({"a": 1, "b": [1, 2]}).as_object().unwrap().clone();
        let (t, n) = block_text(&d, 100);
        assert_eq!(n, 7);
        assert!(t.starts_with("{\n  \"a\": 1,"));
        let (t, n) = block_text(&d, 3);
        assert_eq!(n, 4);
        assert!(t.ends_with("… 4 more lines"), "{t}");
    }

    #[test]
    fn raw_store_blocks_match_parsed() {
        let docs: Vec<Doc> = (0..3).map(|i| json!({"i": {"$numberInt": i.to_string()}, "a": [1, {"b": null}]}).as_object().unwrap().clone()).collect();
        let (a, b) = (DataJsonGrid::new(), DataJsonGrid::new());
        a.set_docs(Rc::new(docs.clone()));
        b.set_store(Rc::new(DocStore::from_raw(docs.iter().map(|d| serde_json::to_string(d).unwrap()))));
        for r in 0..3 {
            assert_eq!(a.rows_model().row_data(r), b.rows_model().row_data(r));
        }
    }

    #[test]
    fn model_selection_and_copy() {
        let g = DataJsonGrid::new();
        let log = Rc::new(RefCell::new(Vec::new()));
        let l = log.clone();
        g.on_action(move |a| l.borrow_mut().push(a.clone()));
        let docs: Vec<Doc> = (0..5).map(|i| json!({"i": i}).as_object().unwrap().clone()).collect();
        g.set_docs(Rc::new(docs));
        assert_eq!(g.rows_model().row_count(), 5);
        assert_eq!(g.rows_model().row_data(2).unwrap().1, 3);
        g.handle_event((0, 0.0, 21, 0, 1, "".into(), 0.0, 0.0, 0.0));
        g.handle_event((0, 0.0, 21, 2, 3, "".into(), 0.0, 0.0, 0.0)); // shift
        assert_eq!(g.selected_rows(), vec![1, 2, 3]);
        assert_eq!(g.selected_model().row_data(2), Some(true));
        g.handle_event((0, 0.0, 9, 1, 0, "c".into(), 0.0, 0.0, 0.0));
        let Some(GridAction::Copy(t)) = log.borrow().last().cloned() else { panic!() };
        assert!(t.contains("\"i\": 3") && t.starts_with('['));
    }
}

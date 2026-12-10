//! Row actions of a query tab's results (port of `scriptResultGrid.svelte.ts`): the row / cell menu,
//! the DocPeek drawer, following references, deletes with undo, cell edits (in the cell or a dialog,
//! written at once) and Expand full depth. Edit / delete / open act only on single-collection results
//! ("provenance"); results without a source collection export the rows in memory (ruling 222).

use std::sync::Arc;

use lumio_core::services::{mutation, query};
use lumio_core::state::AppState;
use lumio_domain::doc::Doc;
use lumio_domain::docid::id_json;
use lumio_domain::mongosh::update_one_cmd;
use lumio_domain::ref_target::{followable_value, is_self_id, memory_key, normalize_ref_path, ref_id_text, resolve_ref, RefResolution, RefTarget};
use lumio_domain::schema::get_by_path;
use lumio_domain::pending_edits::PendingEdit;
use lumio_domain::undo::UndoKind;
use lumio_grid::GridAction;
use slint::ComponentHandle;

use super::{grid, QueryTabs};
use crate::controllers::collection_edit::{cell_undo, commit_request, edit_seed, edit_value, EditKind};
use crate::controllers::collection_tabs::RefDeliver;
use crate::controllers::docs::export::{ColumnChoice, Scope as ExportScope};
use crate::controllers::peek::{self, Next, Source};
use crate::controllers::{grid_menu, ref_memory, toasts, undo};
use crate::msg::{error_msg, msg, raw};
use crate::{AppWindow, CollUi, Msg, QueryUi, ToastLevel};

use crate::controllers::grid_menu::{menu_heading as heading, menu_row as row};

use crate::controllers::now_ms;

fn view_index(v: super::View) -> u8 {
    match v {
        super::View::Tree => 1,
        super::View::Json => 2,
        _ => 0,
    }
}

impl QueryTabs {
    /// `(session, db, coll)` of an editable (single-collection) result.
    fn provenance(&self, id: u64) -> Option<(String, String, String)> {
        self.with_tab(id, |t| t.result.provenance.clone().map(|(d, c)| (t.session.clone(), d, c))).flatten()
    }

    fn copy(&self, text: String) {
        self.b.with_ui(|ui| {
            ui.invoke_copy_text(text.into());
            ui.set_status(msg("about_dialog_copied", &[]));
        });
    }

    pub(super) fn grid_action(self: &Arc<Self>, id: u64, view: u8, a: GridAction) {
        match a {
            GridAction::Copy(text) => self.copy(text),
            GridAction::ContextMenu { row, path, x, y } => self.open_row_menu(id, view, row, path, x, y),
            GridAction::OpenDocument { row } => self.open_peek(id, row, false),
            GridAction::Peek { row, edit } => self.open_peek(id, row, edit),
            GridAction::SelectionChanged => self.peek_follow_selection(id, view),
            GridAction::DeleteSelected => self.request_delete(id, view, None),
            GridAction::FollowRef { row, path, x, y } => self.follow_ref(id, row, &path, x, y),
            GridAction::EditCell { row, path } => self.begin_edit(id, row, &path),
            GridAction::CommitEdit { row, path, text, advance } => self.inline_commit(id, row, &path, &text, advance),
            GridAction::CancelEdit => self.b.with_ui(|ui| ui.global::<CollUi>().set_edit_error(Msg::default())),
            GridAction::EditBlurred { row, path, text } => self.inline_blurred(id, row, path, text),
            GridAction::FocusSearch => self.b.with_ui(|ui| {
                let g = ui.global::<QueryUi>();
                g.set_search_focus_seq(g.get_search_focus_seq().wrapping_add(1));
            }),
            _ => {}
        }
    }

    /// Rows a command applies to: the selection, else the clicked row.
    fn picked(id: u64, view: u8, row: Option<usize>) -> Vec<usize> {
        let mut rows = grid::target_rows(id, view);
        if rows.is_empty() {
            rows.extend(row);
        }
        rows
    }

    fn open_row_menu(self: &Arc<Self>, id: u64, view: u8, r: usize, path: Option<String>, x: f32, y: f32) {
        let editable = self.provenance(id).is_some();
        let n = Self::picked(id, view, Some(r)).len().max(1);
        let doc = grid::doc(id, r);
        let has_id = doc.as_ref().and_then(id_json).is_some();
        let has_path = path.is_some();
        let followable = path.as_deref().is_some_and(|p| followable_value(p, doc.as_ref().and_then(|d| get_by_path(d, p))).is_some());
        let has_recipe = self.with_tab(id, |t| t.result.recipe.is_some()).unwrap_or(false);
        let all_have_id = Self::picked(id, view, Some(r)).iter().all(|&i| grid::doc(id, i).as_ref().and_then(id_json).is_some());
        let linked = self.links.get().is_some();
        let count = n.to_string();
        let cell_editable = path.as_deref().is_some_and(|p| edit_seed(p, doc.as_ref().and_then(|d| get_by_path(d, p))).is_some());
        let mut rows = vec![row(msg("peek_quick_look", &[]), "peek", true)];
        if editable {
            rows.push(row(msg("context_menu_open_document", &[]), "open", linked && has_id && n == 1));
        }
        // Expand full depth in the Tree view, Edit cell on editable results.
        if view == 1 {
            rows.push(row(msg("context_menu_expand_full_depth", &[]), "expand_full", true));
        }
        rows.push(row(msg("ref_follow", &[]), "follow", followable));
        rows.push(row(msg("context_menu_refresh", &[]), "refresh", has_recipe));
        if editable {
            rows.push(heading(Msg::default()));
            rows.push(row(msg("context_menu_edit_cell", &[]), "edit", has_id && cell_editable));
        }
        // 0.6.0 `scriptResultGrid`: Copy is a submenu on editable results, its items inline otherwise;
        // Export is a submenu.
        rows.push(heading(Msg::default()));
        let copy = grid_menu::copy_children(&count, has_path, has_id);
        if editable {
            rows.extend(grid_menu::menu_sub(msg("context_menu_copy", &[]), copy));
        } else {
            rows.extend(copy);
        }
        rows.extend(grid_menu::menu_sub(
            msg("context_menu_export", &[]),
            vec![
                row(msg("context_menu_export_selected", &[&count]), "export_sel", linked && (!editable || all_have_id)),
                row(msg("context_menu_export_all_results", &[]), "export_all", linked),
            ],
        ));
        if editable {
            rows.push(heading(Msg::default()));
            rows.push(row(msg("context_menu_delete_selected_n", &[&count]), "delete", linked && all_have_id));
        }
        let me = self.clone();
        let p = path.clone().unwrap_or_default();
        self.b.with_ui(|ui| grid_menu::show(ui, rows, x, y, move |a| me.row_menu_action(id, view, r, &p, a)));
    }

    fn row_menu_action(self: &Arc<Self>, id: u64, view: u8, r: usize, path: &str, action: &str) {
        let rows = Self::picked(id, view, Some(r));
        match action {
            "peek" => self.open_peek(id, r, false),
            "open" => self.open_document(id, r),
            "follow" => {
                let (x, y) = crate::controllers::grid_menu::anchor(&self.b.ui);
                self.follow_ref(id, r, path, x, y);
            }
            "expand_full" => grid::expand_full_depth(id, r),
            "edit" => self.begin_edit(id, r, path),
            "refresh" => {
                let page = self.with_tab(id, |t| t.result.page.max(1)).unwrap_or(1);
                self.page_to(page);
            }
            "copy_value" => {
                if let Some(t) = grid::copy_value(id, r, path) {
                    self.copy(t);
                }
            }
            "copy_path" => self.copy(path.to_string()),
            "copy_id" => {
                if let Some(t) = grid::doc(id, r).as_ref().and_then(id_json) {
                    self.copy(t);
                }
            }
            "copy_json" => self.copy(grid::copy_json(id, &rows)),
            "copy_csv" => self.copy(grid::copy_csv(id, &rows)),
            "export_sel" => self.export(id, Some(rows)),
            "export_all" => self.export(id, None),
            "delete" => self.request_delete(id, view, Some(r)),
            _ => {}
        }
    }

    /// The whole document of a result row: re-read from the source collection when the result has
    /// one (a `find()` may be projected — 0.6.0 `fullDocFor`).
    async fn full_doc(core: lumio_core::Core, prov: Option<(String, String, String)>, d: Doc) -> Result<Doc, Msg> {
        let (Some((s, db, c)), Some(doc_id)) = (prov, id_json(&d)) else { return Ok(d) };
        match query::find_by_id(s, db, c, doc_id, core.clone(), core.state::<AppState>()).await {
            Ok(Some(t)) => serde_json::from_str(&t).map_err(|e| raw(e.to_string())),
            Ok(None) => Ok(d),
            Err(e) => Err(error_msg(&e)),
        }
    }

    fn open_document(self: &Arc<Self>, id: u64, r: usize) {
        let (Some((docs, _)), Some(prov), Some(d)) = (self.links.get().cloned(), self.provenance(id), grid::doc(id, r)) else { return };
        let core = self.b.core.clone();
        let p = prov.clone();
        self.b.run(Self::full_doc(core, Some(p), d), move |ui, res| match res {
            Ok(full) => docs.request_document(&prov.0, &prov.1, &prov.2, crate::controllers::nav::DocMode::Edit, Some(full)),
            Err(m) => toasts::push(ui, ToastLevel::Error, m),
        });
    }

    /// Export with a source collection: the selected rows by `_id`, or every result of the cursor
    /// (the run's query and sort).
    fn export(&self, id: u64, rows: Option<Vec<usize>>) {
        let Some((docs, _)) = self.links.get().cloned() else { return };
        let lang = self.b.ui.upgrade().map(|ui| ui.get_language_key().to_string()).unwrap_or_default();
        let columns: Vec<ColumnChoice> = grid::export_columns(id).into_iter().map(|col| ColumnChoice { visible: true, path: col.path, ty: col.ty }).collect();
        let Some((s, d, c)) = self.provenance(id) else {
            // No source collection: the loaded rows themselves (0.6.0 `scopedMemory`, file / table
            // name "results").
            let Some(session) = self.with_tab(id, |t| t.session.clone()) else { return };
            let picked: Vec<Doc> = match rows {
                Some(rows) => rows.iter().filter_map(|&r| grid::doc(id, r)).collect(),
                None => grid::docs(id),
            };
            let n = picked.len();
            let key = if n == 1 { "export_dialog_summary_selection_one" } else { "export_dialog_summary_selection_many" };
            let summary = crate::msg::text_now(&lang, key, &[&n.to_string()]);
            let scope = ExportScope { db: String::new(), coll: "results".into(), filter: String::new(), sort: None, columns, summary };
            return docs.open_export_memory(&session, scope, picked);
        };
        let (filter, sort, n) = match rows {
            Some(rows) => {
                let ids: Option<Vec<String>> = rows.iter().map(|&r| grid::doc(id, r).as_ref().and_then(id_json)).collect();
                let Some(ids) = ids else {
                    return self.b.with_ui(|ui| ui.set_status(msg("query_run_selection_missing_id", &[])));
                };
                (lumio_domain::selection::id_in_filter(&ids), None, ids.len())
            }
            None => {
                let (recipe, total) = self.with_tab(id, |t| (t.result.recipe.clone(), t.result.total)).unwrap_or((None, 0));
                match recipe.filter(|r| r.fixed_limit.is_none()) {
                    Some(r) if r.kind == "find" => (r.query, r.sort, total),
                    // A paged aggregate: the loaded page is only part of it; the whole result is read.
                    Some(r) => return self.export_whole_aggregate(docs, s, d, c, r, columns, lang),
                    None => {
                        // A static result (or a fixed `.limit(n)`, loaded whole): its rows by `_id`.
                        let ids: Option<Vec<String>> = grid::docs(id).iter().map(id_json).collect();
                        let Some(ids) = ids else {
                            return self.b.with_ui(|ui| ui.set_status(msg("query_run_selection_missing_id", &[])));
                        };
                        let n = ids.len();
                        (lumio_domain::selection::id_in_filter(&ids), None, n)
                    }
                }
            }
        };
        let key = if n == 1 { "export_dialog_summary_selection_one" } else { "export_dialog_summary_selection_many" };
        let summary = crate::msg::text_now(&lang, key, &[&n.to_string()]);
        docs.open_export_scoped(&s, ExportScope { db: d, coll: c, filter, sort, columns, summary });
    }

    /// "All results to file…" of a paged aggregate: reads every result (the script's own skip kept),
    /// then exports those rows.
    #[allow(clippy::too_many_arguments)]
    fn export_whole_aggregate(&self, docs: Arc<crate::controllers::docs::Docs>, s: String, d: String, c: String, r: super::outcome::Recipe, columns: Vec<ColumnChoice>, lang: String) {
        let (core, timeout) = (self.b.core.clone(), self.timeout_ms());
        let (session, db, coll) = (s.clone(), d.clone(), c.clone());
        self.b.run(
            async move { query::aggregate(s, d, c, r.query, Some(r.base_skip), None, Some(timeout), core.clone(), core.state::<AppState>()).await },
            move |ui, res| match res {
                Ok(rows) => {
                    let picked: Vec<Doc> = rows.iter().filter_map(|r| serde_json::from_str(r.get()).ok()).collect();
                    let n = picked.len();
                    let key = if n == 1 { "export_dialog_summary_selection_one" } else { "export_dialog_summary_selection_many" };
                    let summary = crate::msg::text_now(&lang, key, &[&n.to_string()]);
                    docs.open_export_memory(&session, ExportScope { db, coll, filter: String::new(), sort: None, columns, summary }, picked);
                }
                Err(e) => toasts::push(ui, ToastLevel::Error, error_msg(&e)),
            },
        );
    }

    /// Delete selected (single-collection results): the collection tabs' confirmation, snapshot for
    /// undo, then the result is refreshed.
    fn request_delete(self: &Arc<Self>, id: u64, view: u8, r: Option<usize>) {
        let (Some((_, tabs)), Some((s, d, c))) = (self.links.get().cloned(), self.provenance(id)) else { return };
        let picked: Vec<Doc> = Self::picked(id, view, r).iter().filter_map(|&i| grid::doc(id, i)).collect();
        if picked.is_empty() {
            return;
        }
        if picked.iter().any(|d| id_json(d).is_none()) {
            return self.b.with_ui(|ui| ui.set_status(msg("query_run_selection_missing_id", &[])));
        }
        let me = self.clone();
        tabs.ask_delete(&s, &d, &c, &picked, move |_| me.after_write(id));
    }

    /// A write changed the result's collection: re-fetch a cursor's page; drop deleted rows of a
    /// static result.
    fn after_write(self: &Arc<Self>, id: u64) {
        let page = self.with_tab(id, |t| t.result.recipe.as_ref().map(|_| t.result.page.max(1))).flatten();
        match page {
            Some(p) => {
                if self.active_id() == Some(id) {
                    self.page_to(p);
                }
            }
            None => self.refresh(),
        }
    }

    // ── drawer ────────────────────────────────────────────────────────────────────────────────

    fn open_peek(self: &Arc<Self>, id: u64, r: usize, edit: bool) {
        let Some(d) = grid::doc(id, r) else { return };
        self.peek_load(id, d, edit);
    }

    fn peek_load(self: &Arc<Self>, id: u64, d: Doc, edit: bool) {
        let prov = self.provenance(id);
        let read_only = self.read_only(id);
        self.with_tab(id, |t| t.peek.read_only = read_only);
        let src = match &prov {
            Some((_, db, c)) => Source { db: db.clone(), coll: c.clone() },
            None => Source { db: self.with_tab(id, |t| t.db.clone()).unwrap_or_default(), coll: String::new() },
        };
        let Some(seq) = self.with_tab(id, |t| t.peek.begin_load(d.clone(), src, edit)) else { return };
        self.refresh();
        let core = self.b.core.clone();
        let me = self.clone();
        self.b.run(Self::full_doc(core, prov, d), move |_, res| {
            me.with_tab(id, |t| t.peek.finish_load(seq, res));
            me.refresh();
        });
    }

    fn peek_follow_selection(self: &Arc<Self>, id: u64, view: u8) {
        if !self.with_tab(id, |t| t.peek.open).unwrap_or(false) {
            return;
        }
        let rows = grid::target_rows(id, view);
        let target = if rows.len() == 1 { grid::doc(id, rows[0]) } else { None };
        let next = target.and_then(|d| self.with_tab(id, |t| t.peek.follow(d)).flatten());
        match next {
            Some(d) => self.peek_load(id, d, false),
            None => self.refresh(),
        }
    }

    /// New result rows: the drawer refreshes, keeps a dirty draft (stale), or closes.
    pub(super) fn peek_sync(self: &Arc<Self>, id: u64) {
        let Some(target) = self.with_tab(id, |t| t.peek.sync_target()).flatten() else { return };
        let row = grid::find_doc(id, &target);
        if let Some(d) = self.with_tab(id, |t| t.peek.sync_row(row)).flatten() {
            self.peek_load(id, d, false);
        }
    }

    pub(super) fn peek_action(self: &Arc<Self>, action: &str) {
        let Some(id) = self.active_id() else { return };
        let view = self.with_tab(id, |t| view_index(t.view)).unwrap_or(0);
        let doc = self.with_tab(id, |t| t.peek.doc.clone()).flatten();
        match action {
            "copy-id" => {
                if let Some(t) = doc.as_ref().and_then(id_json) {
                    self.copy(t);
                }
            }
            "copy" => {
                let t = self.with_tab(id, |t| t.peek.json()).unwrap_or_default();
                self.copy(t);
            }
            "pin" | "unpin" => self.prefs.set(peek::PINNED_KEY, if action == "pin" { "true" } else { "false" }),
            "close" => {
                self.with_tab(id, |t| t.peek.request_close());
            }
            "back" => {
                self.with_tab(id, |t| t.peek.back());
            }
            "tab-fields" | "tab-json" => {
                self.with_tab(id, |t| t.peek.tab = u8::from(action == "tab-json"));
            }
            "diff" => {
                self.with_tab(id, |t| t.peek.diff_open = !t.peek.diff_open);
            }
            "edit" => {
                self.with_tab(id, |t| t.peek.start_edit());
            }
            "discard" => {
                self.with_tab(id, |t| t.peek.discard());
            }
            "retry" => {
                if let Some((row, _, edit)) = self.with_tab(id, |t| t.peek.retry()).flatten() {
                    return self.peek_load(id, row, edit);
                }
            }
            "save" => return self.peek_save(id, false),
            "confirm-save" => return self.peek_save(id, true),
            "confirm-discard" => {
                let next = self.with_tab(id, |t| {
                    t.peek.discard();
                    t.peek.continue_pending()
                });
                if let Some(Next::Load(row)) = next {
                    return self.peek_load(id, row, false);
                }
            }
            "confirm-stay" => {
                self.with_tab(id, |t| t.peek.confirm_stay());
            }
            "open-tab" => {
                if let (Some((docs, _)), Some((s, d, c)), Some(doc)) = (self.links.get().cloned(), self.provenance(id), doc) {
                    docs.request_document(&s, &d, &c, crate::controllers::nav::DocMode::Edit, Some(doc));
                }
            }
            "duplicate" => {
                if let (Some((docs, _)), Some((s, d, c)), Some(doc)) = (self.links.get().cloned(), self.provenance(id), doc) {
                    docs.request_document(&s, &d, &c, crate::controllers::nav::DocMode::Insert, Some(doc));
                }
            }
            "delete" => {
                if let (Some((_, tabs)), Some((s, d, c)), Some(doc)) = (self.links.get().cloned(), self.provenance(id), doc) {
                    let me = self.clone();
                    tabs.ask_delete(&s, &d, &c, &[doc], move |_| me.after_write(id));
                }
            }
            "open-ref-tab" => {
                let target = self.with_tab(id, |t| Some((t.session.clone(), t.peek.source.clone()?))).flatten();
                if let (Some((_, tabs)), Some((session, src)), Some(doc)) = (self.links.get().cloned(), target, doc) {
                    let id_text = doc.get("_id").map(serde_json::Value::to_string).unwrap_or_default();
                    tabs.open_ref(session, RefTarget { db: src.db, coll: src.coll }, &id_text);
                }
            }
            "bulk-copy" => {
                let rows = grid::target_rows(id, view);
                self.copy(grid::copy_json(id, &rows));
            }
            "bulk-export" => self.export(id, Some(grid::target_rows(id, view))),
            "bulk-delete" => self.request_delete(id, view, None),
            _ => {}
        }
        self.refresh();
    }

    fn peek_save(self: &Arc<Self>, id: u64, then_continue: bool) {
        let job = self.with_tab(id, |t| t.peek.save_request().map(|r| (t.session.clone(), r))).flatten();
        let Some((session, (doc_id, src, before, after))) = job else { return self.refresh() };
        self.refresh();
        let core = self.b.core.clone();
        let me = self.clone();
        let json = serde_json::to_string(&after).unwrap_or_default();
        let (s, d, c) = (session.clone(), src.db.clone(), src.coll.clone());
        self.b.run(
            async move { mutation::replace_document(s, d, c, doc_id, json, None, core.state::<AppState>()).await.map_err(|e| error_msg(&e)) },
            move |_, res| {
                let ok = res.is_ok();
                let next = me.with_tab(id, |t| {
                    t.peek.save_done(res.map(|()| after.clone()));
                    if ok && then_continue {
                        t.peek.continue_pending()
                    } else {
                        Next::Nothing
                    }
                });
                if ok {
                    undo::record(&session, &src.db, &src.coll, UndoKind::Replace { before, after });
                    me.after_write(id);
                }
                me.refresh();
                if let Some(Next::Load(row)) = next {
                    me.peek_load(id, row, false);
                }
            },
        );
    }

    pub(super) fn peek_toggle(self: &Arc<Self>, i: usize) {
        if let Some(id) = self.active_id() {
            self.with_tab(id, |t| t.peek.toggle(i));
            self.refresh();
        }
    }

    pub(super) fn peek_draft_edited(self: &Arc<Self>, text: &str) {
        if let Some(id) = self.active_id() {
            self.with_tab(id, |t| t.peek.set_draft_text(text));
            self.refresh();
        }
    }

    pub(super) fn peek_resize(self: &Arc<Self>, w: f32) {
        let max = self.b.ui.upgrade().map_or(f32::MAX, |ui| ui.window().size().to_logical(ui.window().scale_factor()).width / 2.0);
        let w = w.min(max).max(peek::MIN_W).round();
        self.prefs.set(peek::WIDTH_KEY, &(w as i64).to_string());
        self.refresh();
    }

    /// "→" on a drawer field.
    pub(super) fn peek_follow_field(self: &Arc<Self>, i: usize) {
        let Some(id) = self.active_id() else { return };
        let found = self.with_tab(id, |t| Some((t.peek.field_at(i)?, t.peek.source.clone()?))).flatten();
        let Some(((path, value), src)) = found else { return };
        if let Some(v) = followable_value(&path, Some(&value)).cloned() {
            self.ref_jump(id, &src.db, &src.coll, &path, v);
        }
    }

    /// Follow a reference of result row `r` (the result's collection, else the tab's database):
    /// the collection tabs' lookup and "Where is this ID from?" menu (0.6.0 QueryTab `onref`), the
    /// found document goes to this tab's drawer.
    fn follow_ref(self: &Arc<Self>, id: u64, r: usize, path: &str, x: f32, y: f32) {
        let Some(d) = grid::doc(id, r) else { return };
        let Some(v) = followable_value(path, get_by_path(&d, path)).cloned() else { return };
        let (db, coll) = match self.provenance(id) {
            Some((_, db, c)) => (db, c),
            None => (self.with_tab(id, |t| t.db.clone()).unwrap_or_default(), String::new()),
        };
        let (Some((_, tabs)), Some(session)) = (self.links.get().cloned(), self.with_tab(id, |t| t.session.clone())) else {
            return self.ref_jump(id, &db, &coll, path, v);
        };
        let me = Arc::downgrade(self);
        let deliver = RefDeliver(Arc::new(move |doc: Doc, t: RefTarget, via: String| {
            if let Some(me) = me.upgrade() {
                let ro = me.read_only(id);
                me.with_tab(id, |tab| {
                    tab.peek.read_only = ro;
                    tab.peek.show_ref(doc, Source { db: t.db, coll: t.coll }, &via)
                });
                me.refresh();
            }
        }));
        tabs.ref_jump_for(&session, &db, &coll, path, &v, x, y, deliver);
    }

    // ── cell edits ────────────────────────────────────────────────────────────────────────────

    /// Edit cell (single-collection results, 0.6.0 scriptResultGrid): in the cell, or the shared dialog
    /// for long strings and objects / arrays. The value is written at once (`$set`, 0.6.0
    /// `commitEditFlow` without staging) and lands on the undo stack.
    fn begin_edit(self: &Arc<Self>, id: u64, r: usize, path: &str) {
        let Some((session, db, coll)) = self.provenance(id) else { return };
        let Some(doc) = grid::doc(id, r) else { return };
        let Some(doc_id) = id_json(&doc) else {
            return self.b.with_ui(|ui| ui.set_status(msg("query_run_selection_missing_id", &[])));
        };
        let original = get_by_path(&doc, path).cloned();
        let Some((text, kind)) = edit_seed(path, original.as_ref()) else {
            return self.b.with_ui(|ui| ui.set_status(msg("err_inline_unsupported", &[])));
        };
        if kind != EditKind::Modal {
            return self.b.with_ui(|ui| {
                ui.global::<CollUi>().set_edit_error(Msg::default());
                grid::begin_inline_edit(id, r, path, &text);
            });
        }
        let me = self.clone();
        let p = path.to_string();
        self.b.with_ui(|ui| {
            grid_menu::show_edit(ui, path, &text, true, move |typed| {
                let after = match edit_value(original.as_ref(), &kind, typed) {
                    Ok(v) => v,
                    Err(key) => return me.b.with_ui(|ui| ui.global::<CollUi>().set_edit_error(msg(key, &[]))),
                };
                me.b.with_ui(|ui| ui.global::<CollUi>().set_edit_open(false));
                let edit = PendingEdit { id_json: doc_id.clone(), path: p.clone(), before: original.clone(), after };
                me.write_edit(id, (session.clone(), db.clone(), coll.clone()), edit, None);
            });
        });
    }

    /// Inline editor Enter: written at once; `advance` (bare Enter) then edits the next row's cell.
    fn inline_commit(self: &Arc<Self>, id: u64, r: usize, path: &str, text: &str, advance: bool) {
        if !grid::inline_edit(id).is_some_and(|e| e.row == r && e.path == path && !e.saving) {
            return;
        }
        let Some(ns) = self.provenance(id) else { return };
        let Some(doc) = grid::doc(id, r) else { return };
        let Some(doc_id) = id_json(&doc) else { return };
        let original = get_by_path(&doc, path).cloned();
        let Some((_, kind)) = edit_seed(path, original.as_ref()) else { return };
        let after = match edit_value(original.as_ref(), &kind, text) {
            Ok(v) => v,
            Err(key) => return self.b.with_ui(|ui| ui.global::<CollUi>().set_edit_error(msg(key, &[]))),
        };
        grid::set_inline_edit_saving(id, true);
        let edit = PendingEdit { id_json: doc_id, path: path.to_string(), before: original, after };
        self.write_edit(id, ns, edit, Some((r, advance)));
    }

    /// The inline editor lost focus with a changed value: Save or discard (0.6.0 `cellEditBlur`).
    fn inline_blurred(self: &Arc<Self>, id: u64, row: usize, path: String, text: String) {
        let (save, discard) = (self.clone(), self.clone());
        self.b.with_ui(|ui| {
            grid_menu::ask_blur(
                ui,
                move || save.inline_commit(id, row, &path, &text, false),
                move || {
                    grid::end_inline_edit(id);
                    discard.b.with_ui(|ui| ui.global::<CollUi>().set_edit_error(Msg::default()));
                },
            );
        });
    }

    /// `inline`: the inline editor's `(row, advance)` (it closes on success, else shows the reason).
    fn write_edit(self: &Arc<Self>, id: u64, ns: (String, String, String), edit: PendingEdit, inline: Option<(usize, bool)>) {
        let Some((filter, update)) = commit_request(&edit) else { return };
        let core = self.b.core.clone();
        let me = self.clone();
        let (session, db, coll) = ns;
        let (s, d, c) = (session.clone(), db.clone(), coll.clone());
        // The command log line (0.6.0 `commandLog.pushTimed(updateOneCmd(…))`).
        let cmd = update_one_cmd(&coll, &filter, &update);
        self.b.run(
            async move {
                let started = std::time::Instant::now();
                let res = mutation::update_one(s, d, c, Some(filter), update, false, None, core.state::<AppState>()).await;
                res.map(|r| (r.matched, started.elapsed().as_millis() as u64)).map_err(|e| error_msg(&e))
            },
            move |ui, res| {
                if let (Ok((_, ms)), Some((docs, _))) = (&res, me.links.get()) {
                    docs.log_write(&session, cmd, *ms);
                }
                let editing = inline.filter(|(row, _)| grid::inline_edit(id).is_some_and(|e| e.row == *row && e.path == edit.path));
                let res = match res {
                    Ok((0, _)) => Err(msg("pending_missing_one", &[])),
                    Ok(_) => Ok(()),
                    Err(m) => Err(m),
                };
                match (res, editing) {
                    (Ok(()), _) => {
                        undo::record(&session, &db, &coll, cell_undo(&edit));
                        ui.global::<CollUi>().set_edit_error(Msg::default());
                        // New rows close the editor.
                        me.patch_row(id, &edit);
                        if let Some((row, true)) = editing {
                            if row + 1 < grid::row_count(id) {
                                me.begin_edit(id, row + 1, &edit.path);
                            }
                        }
                    }
                    (Err(m), Some(_)) => {
                        grid::set_inline_edit_saving(id, false);
                        ui.global::<CollUi>().set_edit_error(m);
                    }
                    (Err(m), None) => toasts::push(ui, ToastLevel::Error, m),
                }
            },
        );
    }

    /// The written value replaces the cell in the loaded rows (0.6.0 patched `docs` in place).
    fn patch_row(self: &Arc<Self>, id: u64, edit: &PendingEdit) {
        let patched = grid::patch_row(id, |r| {
            let d: Doc = serde_json::from_str(r).ok()?;
            if id_json(&d).as_deref() != Some(edit.id_json.as_str()) {
                return None;
            }
            serde_json::to_string(&lumio_domain::celledit::set_by_path(&d, &edit.path, edit.after.clone())).ok()
        });
        if patched {
            self.peek_sync(id);
        }
        self.refresh();
    }

    /// Looks the referenced document up and shows it in the drawer. Query results have no "Where is
    /// this ID from?" menu: the remembered / guessed candidates are tried in order (ruling 134).
    fn ref_jump(self: &Arc<Self>, id: u64, db: &str, coll: &str, path: &str, value: serde_json::Value) {
        let path = normalize_ref_path(path);
        let (Some(id_text), false) = (ref_id_text(Some(&value)), is_self_id(&path)) else { return };
        let Some(session) = self.with_tab(id, |t| t.session.clone()) else { return };
        let colls = self.sessions.coll_context(&session, db).map(|(_, _, c)| c).unwrap_or_default();
        let conn = self.sessions.session_info(&session).and_then(|i| i.conn_id).map(i64::from);
        let key = memory_key(conn, db, coll, &path);
        let remembered = ref_memory::get_remembered(self.prefs.get(ref_memory::KEY).as_deref(), &key);
        let targets = match resolve_ref(&path, Some(&value), db, &colls, remembered.as_deref()) {
            RefResolution::One { target, .. } => vec![target],
            RefResolution::Many(t) => t,
            _ => Vec::new(),
        };
        if targets.is_empty() {
            return self.b.with_ui(|ui| toasts::push(ui, ToastLevel::Info, msg("ref_not_found_anywhere", &[])));
        }
        let core = self.b.core.clone();
        let me = self.clone();
        let many = targets.len() > 1;
        self.b.run(
            async move {
                for t in targets {
                    if let Ok(Some(text)) = query::find_by_id(session.clone(), t.db.clone(), t.coll.clone(), id_text.clone(), core.clone(), core.state::<AppState>()).await {
                        if let Ok(d) = serde_json::from_str::<Doc>(&text) {
                            return Some((t, d));
                        }
                    }
                }
                None
            },
            move |ui, found| match found {
                Some((t, d)) => {
                    if many {
                        me.prefs.set(ref_memory::KEY, &ref_memory::remember(me.prefs.get(ref_memory::KEY).as_deref(), &key, &t.coll, now_ms()));
                    }
                    let ro = me.read_only(id);
                    me.with_tab(id, |tab| {
                        tab.peek.read_only = ro;
                        tab.peek.show_ref(d, Source { db: t.db.clone(), coll: t.coll.clone() }, &path)
                    });
                    me.refresh();
                }
                None => toasts::push(ui, ToastLevel::Info, msg("ref_not_found_anywhere", &[])),
            },
        );
    }

    /// The tab's session refuses writes (the drawer then offers no Edit / Delete).
    pub(super) fn read_only(&self, id: u64) -> bool {
        self.with_tab(id, |t| t.session.clone()).and_then(|s| self.sessions.session_info(&s)).is_some_and(|i| i.read_only)
    }

    /// The drawer model of tab `t` (part of `push`). UI thread.
    pub(super) fn push_peek(&self, ui: &AppWindow, t: &super::Tab) {
        let g = ui.global::<QueryUi>();
        let pinned = peek::read_pinned(self.prefs.get(peek::PINNED_KEY).as_deref());
        let width = peek::read_width(self.prefs.get(peek::WIDTH_KEY).as_deref());
        let view = view_index(t.view);
        let can_dup = t.result.provenance.is_some() && self.links.get().is_some();
        let mut data = t.peek.data(pinned, width, grid::selected_count(t.id, view), can_dup);
        // Delete / Edit need the result's own collection (0.6.0 `canEdit` + host `ondelete`).
        data.can_edit = data.can_edit && t.result.provenance.is_some();
        g.set_peek(data);
        g.set_peek_draft(t.peek.draft_text.as_str().into());
    }
}

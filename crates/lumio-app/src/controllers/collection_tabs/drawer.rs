//! DocPeek drawer and reference following of a collection tab (0.6.0 `ResultTable` drawer wiring,
//! `refJump.svelte.ts`, `RefMenu.svelte`): each tab keeps its own drawer (state survives tab
//! switches); following an ObjectId looks the document up by `_id` and shows it in the drawer, or
//! opens the "Where is this ID from?" menu (candidates, any collection, whole-database search,
//! "Forget" for a remembered choice).

use std::sync::Arc;

use lumio_core::services::{connection, mutation, query};
use lumio_core::state::AppState;
use lumio_domain::doc::Doc;
use lumio_domain::docid::id_json;
use lumio_domain::environment::Environment;
use lumio_domain::filter_chips::{filter_from_chips, Chip, ChipOp};
use lumio_domain::ref_target::{followable_value, is_self_id, memory_key, normalize_ref_path, ref_id_text, resolve_ref, RefResolution, RefTarget};
use lumio_domain::schema::get_by_path;
use lumio_domain::undo::UndoKind;
use serde_json::Value;
use slint::ComponentHandle;

use super::{menu_heading, menu_row, now_ms, CollectionTabs, MenuCtx};
use crate::bridge::lock;
use crate::controllers::grid_bridge::{self as gb, View};
use crate::controllers::peek::{self, Next, Source};
use crate::controllers::sessions::parse_color;
use crate::controllers::{ref_memory, undo};
use crate::msg::{error_msg, msg, raw};
use crate::{CollUi, GridMenuRow, Msg};

/// Where a found reference goes when the menu belongs to another screen (a query tab's drawer):
/// `(document, its collection, followed path)`. UI thread.
#[derive(Clone)]
pub struct RefDeliver(pub Arc<dyn Fn(Doc, RefTarget, String) + Send + Sync>);

impl std::fmt::Debug for RefDeliver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RefDeliver")
    }
}

/// The open "Where is this ID from?" menu (0.6.0 `RefMenu` state).
#[derive(Debug, Clone, Default)]
pub(super) struct RefMenu {
    /// The collection tab whose drawer shows the found document (unused with `deliver`).
    pub tab: u64,
    /// Set when the menu was opened for another screen (query results, ruling 223).
    pub deliver: Option<RefDeliver>,
    pub session: String,
    /// Database / collection the followed field lives in (the memory key's namespace).
    pub db: String,
    pub coll: String,
    pub path: String,
    pub id_text: String,
    pub targets: Vec<RefTarget>,
    pub not_found_in: Option<String>,
    pub error: Option<Msg>,
    pub remembered: Option<String>,
    pub choosing: bool,
    pub confirm_search: bool,
    pub searching: Option<(usize, usize)>,
    pub not_found_anywhere: bool,
    pub pending: bool,
}

/// Most collections listed by "Choose another collection…" (0.6.0 `slice(0, 50)`), after the
/// menu's filter box narrowed them (ruling 224).
const CHOOSE_MAX: usize = 50;

/// "Choose another collection…": the database's collections (no `system.*`) whose name contains
/// `filter` (case-insensitive, 0.6.0 RefMenu filter), at most [`CHOOSE_MAX`].
pub fn choose_candidates(colls: &[String], filter: &str) -> Vec<String> {
    let f = filter.trim().to_lowercase();
    colls.iter().filter(|c| !c.starts_with("system.") && (f.is_empty() || c.to_lowercase().contains(&f))).take(CHOOSE_MAX).cloned().collect()
}

fn src_of(db: &str, coll: &str) -> Source {
    Source { db: db.to_string(), coll: coll.to_string() }
}

impl CollectionTabs {
    // ── drawer ────────────────────────────────────────────────────────────────────────────────

    /// Opens the drawer on row `row` (`edit`: straight into edit mode). A projected page (hidden
    /// columns) re-reads the full document first.
    pub(super) fn open_peek(self: &Arc<Self>, id: u64, row: usize, edit: bool) {
        let Some(doc) = gb::doc(id, row) else { return };
        self.peek_load(id, doc, edit);
    }

    fn peek_load(self: &Arc<Self>, id: u64, doc: Doc, edit: bool) {
        let session = lock(&self.st).tab(id).map(|t| t.session.clone()).unwrap_or_default();
        let read_only = self.session_read_only(&session);
        let job = {
            let mut st = lock(&self.st);
            let Some(t) = st.tab(id) else { return };
            // Read-only sessions get no Edit (0.6.0 hid it; "e" opens the drawer read-only).
            t.peek.read_only = read_only;
            let projected = !t.saved.hidden.is_empty();
            let seq = t.peek.begin_load(doc.clone(), src_of(&t.db, &t.coll), edit);
            (seq, projected, t.session.clone(), t.db.clone(), t.coll.clone())
        };
        let (seq, projected, session, db, coll) = job;
        match id_json(&doc).filter(|_| projected) {
            None => {
                if let Some(t) = lock(&self.st).tab(id) {
                    t.peek.finish_load(seq, Ok(doc));
                }
                self.b.with_ui(|ui| self.push(ui));
            }
            Some(doc_id) => {
                self.b.with_ui(|ui| self.push(ui));
                let core = self.b.core.clone();
                let me = self.clone();
                self.b.run(
                    async move {
                        let r = query::find_by_id(session, db, coll, doc_id, core.clone(), core.state::<AppState>()).await;
                        match r {
                            Ok(Some(t)) => serde_json::from_str::<Doc>(&t).map_err(|e| raw(e.to_string())),
                            Ok(None) => Ok(doc),
                            Err(e) => Err(error_msg(&e)),
                        }
                    },
                    move |ui, res| {
                        if let Some(t) = lock(&me.st).tab(id) {
                            t.peek.finish_load(seq, res);
                        }
                        me.push(ui);
                    },
                );
            }
        }
    }

    /// The grid selection moved while the drawer is open: it follows the single selected row.
    pub(super) fn peek_follow_selection(self: &Arc<Self>, id: u64, view: View) {
        let open = lock(&self.st).tab(id).is_some_and(|t| t.peek.open);
        if !open {
            return;
        }
        let rows = gb::target_docs(id, view);
        let target = if rows.len() == 1 { gb::doc(id, rows[0]) } else { None };
        match target {
            Some(d) => {
                let next = lock(&self.st).tab(id).and_then(|t| t.peek.follow(d));
                match next {
                    Some(d) => self.peek_load(id, d, false),
                    None => self.b.with_ui(|ui| self.push(ui)),
                }
            }
            None => self.b.with_ui(|ui| self.push(ui)), // selection count changed
        }
    }

    /// After a page arrived: the drawer refreshes, keeps a dirty draft (stale), or closes.
    pub(super) fn peek_sync(self: &Arc<Self>, id: u64) {
        let open = lock(&self.st).tab(id).is_some_and(|t| t.peek.open);
        if !open {
            return;
        }
        let docs = gb::page_docs(id);
        let reload = lock(&self.st).tab(id).and_then(|t| t.peek.sync(&docs));
        if let Some(d) = reload {
            self.peek_load(id, d, false);
        }
    }

    /// An undo wrote to `(session, db, coll)`: a clean drawer showing it reloads, a dirty one is flagged.
    pub(super) fn peek_undo_changed(self: &Arc<Self>, session: &str, db: &str, coll: &str) {
        let ids: Vec<u64> = lock(&self.st).tabs.iter().filter(|t| t.session == session).map(|t| t.id).collect();
        for id in ids {
            let reload = lock(&self.st).tab(id).and_then(|t| t.peek.refresh_if_showing(db, coll));
            if let Some((row, src)) = reload {
                let same = lock(&self.st).tab(id).is_some_and(|t| t.db == src.db && t.coll == src.coll);
                if same {
                    self.peek_load(id, row, false);
                }
            }
        }
    }

    /// Esc in the grid closes the drawer (asks first with unsaved edits).
    pub(super) fn escape_key(self: &Arc<Self>, e: &lumio_grid::types::EventData) -> bool {
        let ev = lumio_grid::types::GridEvent::from(e.clone());
        if ev.kind != lumio_grid::types::EventKind::Key || ev.text != "\u{1b}" {
            return false;
        }
        let mut handled = false;
        self.with_current(|me, id| {
            if let Some(t) = lock(&me.st).tab(id) {
                if t.peek.open {
                    t.peek.request_close();
                    handled = true;
                }
            }
            if handled {
                me.b.with_ui(|ui| me.push(ui));
            }
        });
        handled
    }

    pub(super) fn peek_toggle(&self, id: u64, index: usize) {
        if let Some(t) = lock(&self.st).tab(id) {
            t.peek.toggle(index);
        }
        self.b.with_ui(|ui| self.push(ui));
    }

    pub(super) fn peek_draft_edited(&self, id: u64, text: &str) {
        if let Some(t) = lock(&self.st).tab(id) {
            t.peek.set_draft_text(text);
        }
        self.b.with_ui(|ui| self.push(ui));
    }

    /// Drag on the drawer's left edge: between the minimum and half the window (0.6.0: half the grid).
    pub(super) fn peek_resize(&self, w: f32) {
        let max = self.b.ui.upgrade().map_or(f32::MAX, |ui| ui.window().size().to_logical(ui.window().scale_factor()).width / 2.0);
        let w = w.min(max).max(peek::MIN_W).round();
        lock(&self.st).peek_width = w;
        self.prefs.set(peek::WIDTH_KEY, &(w as i64).to_string());
        self.b.with_ui(|ui| self.push(ui));
    }

    /// A drawer button (`CollUi.peek-action`, ids in `edit_dialogs.slint`).
    pub(super) fn peek_action(self: &Arc<Self>, id: u64, view: View, action: &str) {
        let doc = lock(&self.st).tab(id).and_then(|t| t.peek.doc.clone());
        match action {
            "copy-id" => {
                if let Some(text) = doc.as_ref().and_then(id_json) {
                    self.copy(text);
                }
            }
            "copy" => {
                let text = lock(&self.st).tab(id).map(|t| t.peek.json()).unwrap_or_default();
                self.copy(text);
            }
            "pin" | "unpin" => {
                let on = action == "pin";
                lock(&self.st).peek_pinned = on;
                self.prefs.set(peek::PINNED_KEY, if on { "true" } else { "false" });
            }
            "close" => {
                if let Some(t) = lock(&self.st).tab(id) {
                    t.peek.request_close();
                }
            }
            "back" => {
                if let Some(t) = lock(&self.st).tab(id) {
                    t.peek.back();
                }
            }
            "tab-fields" | "tab-json" => {
                if let Some(t) = lock(&self.st).tab(id) {
                    t.peek.tab = u8::from(action == "tab-json");
                }
            }
            "diff" => {
                if let Some(t) = lock(&self.st).tab(id) {
                    t.peek.diff_open = !t.peek.diff_open;
                }
            }
            "edit" => {
                if let Some(t) = lock(&self.st).tab(id) {
                    t.peek.start_edit();
                }
            }
            "discard" => {
                if let Some(t) = lock(&self.st).tab(id) {
                    t.peek.discard();
                }
            }
            "retry" => {
                let again = lock(&self.st).tab(id).and_then(|t| t.peek.retry());
                if let Some((row, _, edit)) = again {
                    return self.peek_load(id, row, edit);
                }
            }
            "save" => return self.peek_save(id, false),
            "confirm-save" => return self.peek_save(id, true),
            "confirm-discard" => {
                let next = lock(&self.st).tab(id).map(|t| {
                    t.peek.discard();
                    t.peek.continue_pending()
                });
                if let Some(Next::Load(row)) = next {
                    return self.peek_load(id, row, false);
                }
            }
            "confirm-stay" => {
                if let Some(t) = lock(&self.st).tab(id) {
                    t.peek.confirm_stay();
                }
            }
            "open-tab" => {
                if let (Some(docs), Some((s, d, c)), Some(doc)) = (self.docs(), self.tab_target(id), doc) {
                    docs.open_edit(&s, &d, &c, doc);
                }
            }
            "duplicate" => {
                if let (Some(docs), Some((s, d, c)), Some(doc)) = (self.docs(), self.tab_target(id), doc) {
                    docs.open_duplicate(&s, &d, &c, &doc);
                }
            }
            "delete" => {
                if let Some(doc) = doc {
                    self.begin_delete_docs(id, vec![doc]);
                }
            }
            "open-ref-tab" => {
                let target = lock(&self.st).tab(id).and_then(|t| Some((t.session.clone(), t.peek.source.clone()?)));
                if let (Some((session, src)), Some(doc)) = (target, doc) {
                    let id_text = doc.get("_id").map(Value::to_string).unwrap_or_default();
                    self.open_ref(session, RefTarget { db: src.db, coll: src.coll }, &id_text);
                }
            }
            "bulk-copy" => {
                let rows = gb::target_docs(id, view);
                self.copy(gb::copy_json(id, &rows));
            }
            "bulk-export" => self.export(id, Some((view, None))),
            "bulk-delete" => self.begin_delete(id, view),
            _ => {}
        }
        self.b.with_ui(|ui| self.push(ui));
    }

    /// Save (`then_continue`: answering the unsaved-changes question): replace by `_id`, record the
    /// undo entry, show the saved document, reload the tab when it is the document's collection.
    fn peek_save(self: &Arc<Self>, id: u64, then_continue: bool) {
        let job = lock(&self.st).tab(id).and_then(|t| t.peek.save_request().map(|r| (t.session.clone(), t.db.clone(), t.coll.clone(), r)));
        let Some((session, tab_db, tab_coll, (doc_id, src, before, after))) = job else {
            return self.b.with_ui(|ui| self.push(ui));
        };
        self.b.with_ui(|ui| self.push(ui));
        let core = self.b.core.clone();
        let me = self.clone();
        let json = serde_json::to_string(&after).unwrap_or_default();
        let (s, d, c) = (session.clone(), src.db.clone(), src.coll.clone());
        self.b.run(
            async move { mutation::replace_document(s, d, c, doc_id, json, None, core.state::<AppState>()).await.map_err(|e| error_msg(&e)) },
            move |ui, res| {
                let ok = res.is_ok();
                let next = lock(&me.st).tab(id).map(|t| {
                    t.peek.save_done(res.map(|()| after.clone()));
                    if ok && then_continue {
                        t.peek.continue_pending()
                    } else {
                        Next::Nothing
                    }
                });
                if ok {
                    undo::record(&session, &src.db, &src.coll, UndoKind::Replace { before, after });
                    if src.db == tab_db && src.coll == tab_coll {
                        me.load(id, false);
                    }
                }
                me.push(ui);
                if let Some(Next::Load(row)) = next {
                    me.peek_load(id, row, false);
                }
            },
        );
    }

    // ── references ────────────────────────────────────────────────────────────────────────────

    /// Follows the reference at `path` (value `value`) of a document from `db.coll` of tab `id`:
    /// one known target → `_id` lookup → drawer; otherwise the "Where is this ID from?" menu.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn ref_jump(self: &Arc<Self>, id: u64, db: &str, coll: &str, path: &str, value: &Value, x: f32, y: f32) {
        let path = normalize_ref_path(path);
        let Some(id_text) = ref_id_text(Some(value)) else { return };
        if is_self_id(&path) {
            return;
        }
        let Some(session) = lock(&self.st).tab(id).map(|t| t.session.clone()) else { return };
        let menu = RefMenu { tab: id, session, db: db.into(), coll: coll.into(), path, id_text, ..RefMenu::default() };
        self.ref_open(menu, value, x, y);
    }

    /// Follows a reference for another screen (query results, 0.6.0 QueryTab `onref`): the same
    /// lookup and "Where is this ID from?" menu; a found document goes to `deliver`.
    #[allow(clippy::too_many_arguments)]
    pub fn ref_jump_for(self: &Arc<Self>, session: &str, db: &str, coll: &str, path: &str, value: &Value, x: f32, y: f32, deliver: RefDeliver) {
        let path = normalize_ref_path(path);
        let Some(id_text) = ref_id_text(Some(value)) else { return };
        if is_self_id(&path) {
            return;
        }
        let menu = RefMenu { deliver: Some(deliver), session: session.into(), db: db.into(), coll: coll.into(), path, id_text, ..RefMenu::default() };
        self.ref_open(menu, value, x, y);
    }

    fn ref_open(self: &Arc<Self>, mut menu: RefMenu, value: &Value, x: f32, y: f32) {
        let (session, db, coll, path) = (menu.session.clone(), menu.db.clone(), menu.coll.clone(), menu.path.clone());
        let colls = self.session_info(&session, &db).map(|(_, _, c)| c).unwrap_or_default();
        let key = memory_key(self.conn_id_of(&session), &db, &coll, &path);
        let remembered = ref_memory::get_remembered(self.prefs.get(ref_memory::KEY).as_deref(), &key);
        menu.remembered = remembered.clone();
        lock(&self.st).ref_xy = (x, y);
        match resolve_ref(&path, Some(value), &db, &colls, remembered.as_deref()) {
            RefResolution::One { target, .. } => self.ref_lookup(menu, target, false),
            res => {
                menu.targets = if let RefResolution::Many(t) = res { t } else { Vec::new() };
                self.show_ref_menu(menu);
            }
        }
    }

    /// One `_id` lookup in `target` (the newest click wins). Found → drawer (and remembered when the
    /// user picked it); not found / failed → the menu says so.
    fn ref_lookup(self: &Arc<Self>, mut menu: RefMenu, target: RefTarget, picked: bool) {
        let seq = {
            let mut st = lock(&self.st);
            st.ref_seq += 1;
            st.ref_seq
        };
        if picked {
            menu.pending = true;
            self.show_ref_menu(menu.clone());
        }
        let core = self.b.core.clone();
        let me = self.clone();
        let (s, d, c, i) = (menu.session.clone(), target.db.clone(), target.coll.clone(), menu.id_text.clone());
        self.b.run(
            async move { query::find_by_id(s, d, c, i, core.clone(), core.state::<AppState>()).await },
            move |ui, res| {
                if lock(&me.st).ref_seq != seq {
                    return; // a newer click took over
                }
                menu.pending = false;
                match res {
                    Ok(Some(text)) => match serde_json::from_str::<Doc>(&text) {
                        Ok(found) => {
                            if picked {
                                let key = memory_key(me.conn_id_of(&menu.session), &menu.db, &menu.coll, &menu.path);
                                me.prefs.set(ref_memory::KEY, &ref_memory::remember(me.prefs.get(ref_memory::KEY).as_deref(), &key, &target.coll, now_ms()));
                            }
                            me.ref_found(ui, &menu, found, target.clone());
                        }
                        Err(e) => {
                            menu.error = Some(raw(e.to_string()));
                            me.show_ref_menu(menu);
                        }
                    },
                    Ok(None) => {
                        menu.not_found_in = Some(target.coll.clone());
                        menu.error = None;
                        me.show_ref_menu(menu);
                    }
                    Err(e) => {
                        menu.error = Some(error_msg(&e));
                        me.show_ref_menu(menu);
                    }
                }
            },
        );
    }

    /// A looked-up reference was found: close the menu, show it in the owner's drawer.
    fn ref_found(&self, ui: &crate::AppWindow, menu: &RefMenu, found: Doc, target: RefTarget) {
        lock(&self.st).ref_menu = None;
        ui.invoke_close_grid_menu();
        ui.global::<CollUi>().set_menu_filter_shown(false);
        match &menu.deliver {
            Some(d) => (d.0)(found, target, menu.path.clone()),
            None => {
                if let Some(t) = lock(&self.st).tab(menu.tab) {
                    t.peek.show_ref(found, src_of(&target.db, &target.coll), &menu.path);
                }
                self.push(ui);
            }
        }
    }

    /// Menu rows of the reference menu (0.6.0 RefMenu layout).
    fn ref_menu_rows(&self, m: &RefMenu) -> Vec<GridMenuRow> {
        let mut rows = vec![menu_heading(msg("ref_menu_title", &[]))];
        if let Some(c) = &m.not_found_in {
            rows.push(menu_row(msg("ref_not_found_in", &[c]), "", false));
        }
        if let Some(e) = &m.error {
            rows.push(menu_row(e.clone(), "", false));
        }
        if let Some((done, total)) = m.searching {
            rows.push(menu_row(msg("ref_search_progress", &[&done.to_string(), &total.to_string()]), "", false));
            rows.push(menu_row(msg("ref_search_cancel", &[]), "ref_cancel", true));
            return rows;
        }
        if m.confirm_search {
            rows.push(menu_row(msg("ref_search_confirm", &[]), "", false));
            rows.push(menu_row(msg("common_cancel", &[]), "ref_close", true));
            rows.push(menu_row(msg("ref_search_all", &[]), "ref_search_go", true));
            return rows;
        }
        if m.not_found_anywhere {
            rows.push(menu_row(msg("ref_not_found_anywhere", &[]), "", false));
        }
        if !m.targets.is_empty() {
            rows.push(menu_heading(msg("ref_look_in", &[])));
            rows.extend(m.targets.iter().enumerate().map(|(i, t)| menu_row(raw(t.coll.clone()), &format!("ref:{i}"), !m.pending)));
        }
        if m.choosing {
            for (i, c) in self.ref_all_collections(m).iter().enumerate() {
                let tried = m.not_found_in.as_deref() == Some(c.as_str());
                rows.push(menu_row(raw(c.clone()), &format!("refc:{i}"), !m.pending && !tried));
            }
        } else {
            rows.push(menu_row(msg("ref_choose_other", &[]), "ref_other", true));
        }
        rows.push(menu_row(msg("ref_search_all", &[]), "ref_search", true));
        if m.pending {
            rows.push(menu_row(msg("ref_looking", &[]), "", false));
        }
        if let Some(coll) = &m.remembered {
            let field = m.path.rsplit('.').next().unwrap_or(&m.path).to_string();
            rows.push(menu_row(msg("ref_remembered", &[&field, coll]), "", false));
            rows.push(menu_row(msg("ref_forget", &[]), "ref_forget", true));
        }
        rows
    }

    /// The database's collections (no `system.*`) as the sidebar knows them, narrowed by the
    /// menu's filter box, first 50.
    fn ref_all_collections(&self, m: &RefMenu) -> Vec<String> {
        let colls = self.session_info(&m.session, &m.db).map(|(_, _, c)| c).unwrap_or_default();
        let filter = self.b.ui.upgrade().map(|ui| ui.global::<CollUi>().get_menu_filter().to_string()).unwrap_or_default();
        choose_candidates(&colls, if m.choosing { &filter } else { "" })
    }

    fn show_ref_menu(&self, m: RefMenu) {
        let rows = self.ref_menu_rows(&m);
        let tab = m.tab;
        let choosing = m.choosing;
        lock(&self.st).ref_menu = Some(m);
        let (x, y) = lock(&self.st).ref_xy;
        self.show_menu(MenuCtx { tab, view: View::Table, row: None, path: None }, rows, x, y);
        // "Choose another collection…" gets its filter box (`show_menu` hides it).
        self.b.with_ui(|ui| ui.global::<CollUi>().set_menu_filter_shown(choosing));
    }

    /// Typing in the reference menu's filter box narrows the collection list (the menu stays open).
    pub(super) fn ref_filter_edited(&self) {
        let Some(m) = lock(&self.st).ref_menu.clone().filter(|m| m.choosing) else { return };
        let rows = self.ref_menu_rows(&m);
        self.b.with_ui(|ui| ui.global::<CollUi>().set_menu(slint::ModelRc::new(slint::VecModel::from(rows))));
    }

    /// A reference-menu row (`ref:` / `refc:` / `ref_*` ids); true when it was one.
    pub(super) fn ref_menu_action(self: &Arc<Self>, action: &str) -> bool {
        let Some(mut m) = lock(&self.st).ref_menu.clone() else { return action.starts_with("ref") };
        let indexed = |prefix: &str| action.strip_prefix(prefix).and_then(|n| n.parse::<usize>().ok());
        if let Some(i) = indexed("ref:") {
            if let Some(t) = m.targets.get(i).cloned() {
                self.ref_lookup(m, t, true);
            }
            return true;
        }
        if let Some(i) = indexed("refc:") {
            if let Some(c) = self.ref_all_collections(&m).get(i).cloned() {
                let t = RefTarget { db: m.db.clone(), coll: c };
                self.ref_lookup(m, t, true);
            }
            return true;
        }
        match action {
            "ref_other" => {
                m.choosing = true;
                self.b.with_ui(|ui| ui.global::<CollUi>().set_menu_filter(Default::default()));
                self.show_ref_menu(m);
            }
            "ref_forget" => {
                let key = memory_key(self.conn_id_of(&m.session), &m.db, &m.coll, &m.path);
                self.prefs.set(ref_memory::KEY, &ref_memory::forget(self.prefs.get(ref_memory::KEY).as_deref(), &key));
                m.remembered = None;
                self.show_ref_menu(m);
            }
            "ref_close" => {
                lock(&self.st).ref_seq += 1;
                lock(&self.st).ref_menu = None;
            }
            "ref_cancel" => {
                lock(&self.st).ref_seq += 1;
                m.searching = None;
                self.show_ref_menu(m);
            }
            "ref_search" | "ref_search_go" => {
                let prod = self.session_info(&m.session, &m.db).and_then(|(e, _, _)| Environment::parse(&e)) == Some(Environment::Prod);
                if prod && action == "ref_search" && !m.confirm_search {
                    m.confirm_search = true;
                    self.show_ref_menu(m);
                } else {
                    m.confirm_search = false;
                    self.ref_search_all(m);
                }
            }
            _ => return false,
        }
        true
    }

    /// Looks in every plain collection of the database, one at a time, until the document is found.
    fn ref_search_all(self: &Arc<Self>, m: RefMenu) {
        let seq = {
            let mut st = lock(&self.st);
            st.ref_seq += 1;
            st.ref_seq
        };
        let core = self.b.core.clone();
        let me = self.clone();
        let (s, d) = (m.session.clone(), m.db.clone());
        // Real collections only: a lookup on a view would run its whole pipeline.
        self.b.run(
            async move { connection::list_plain_collections(s, d, core.state::<AppState>()).await },
            move |_, res| {
                if lock(&me.st).ref_seq != seq {
                    return;
                }
                let mut m = m;
                match res {
                    Err(e) => {
                        m.error = Some(error_msg(&e));
                        m.searching = None;
                        me.show_ref_menu(m);
                    }
                    Ok(listed) => {
                        let colls: Vec<String> = listed.into_iter().filter(|c| !c.starts_with("system.") && m.not_found_in.as_deref() != Some(c.as_str())).collect();
                        m.searching = Some((0, colls.len()));
                        m.error = None;
                        me.show_ref_menu(m.clone());
                        me.ref_search_step(m, colls, 0, seq);
                    }
                }
            },
        );
    }

    fn ref_search_step(self: &Arc<Self>, mut m: RefMenu, colls: Vec<String>, i: usize, seq: u64) {
        if lock(&self.st).ref_seq != seq {
            return;
        }
        let Some(coll) = colls.get(i).cloned() else {
            m.searching = None;
            m.not_found_anywhere = true;
            return self.show_ref_menu(m);
        };
        let core = self.b.core.clone();
        let me = self.clone();
        let (s, d, id_text) = (m.session.clone(), m.db.clone(), m.id_text.clone());
        let c = coll.clone();
        self.b.run(
            async move { query::find_by_id(s, d, c, id_text, core.clone(), core.state::<AppState>()).await },
            move |ui, res| {
                if lock(&me.st).ref_seq != seq {
                    return;
                }
                // A view or a forbidden collection: keep going.
                if let Ok(Some(text)) = res {
                    if let Ok(found) = serde_json::from_str::<Doc>(&text) {
                        let key = memory_key(me.conn_id_of(&m.session), &m.db, &m.coll, &m.path);
                        me.prefs.set(ref_memory::KEY, &ref_memory::remember(me.prefs.get(ref_memory::KEY).as_deref(), &key, &coll, now_ms()));
                        return me.ref_found(ui, &m, found, RefTarget { db: m.db.clone(), coll: coll.clone() });
                    }
                }
                m.searching = Some((i + 1, colls.len()));
                if let Some(cur) = lock(&me.st).ref_menu.as_mut() {
                    cur.searching = m.searching;
                }
                let rows = me.ref_menu_rows(&m);
                ui.global::<CollUi>().set_menu(slint::ModelRc::new(slint::VecModel::from(rows)));
                me.ref_search_step(m, colls, i + 1, seq);
            },
        );
    }

    /// The `_id` filter chip of a referenced document's "Open in <coll> tab" (0.6.0 `openRefTab`).
    pub(super) fn id_chip_filter(id_text: &str) -> String {
        filter_from_chips(&[Chip::new("_id", ChipOp::Eq, vec![id_text.to_string()])], now_ms(), &crate::local_time::utc_offset_minutes)
    }

    /// Follow a reference (`g` / menu): DBRef, or a guess from the field name against the database's
    /// collections; the document is looked up by `_id` and shown in the drawer, several candidates
    /// open the "Where is this ID from?" menu.
    pub(super) fn follow_ref(self: &Arc<Self>, id: u64, row: usize, path: &str, x: f32, y: f32) {
        let Some(doc) = gb::doc(id, row) else { return };
        let Some(value) = followable_value(path, get_by_path(&doc, path)).cloned() else { return };
        let Some((_, db, coll)) = self.tab_target(id) else { return };
        self.ref_jump(id, &db, &coll, path, &value, x, y);
    }

    /// "→" on a drawer field: the reference is resolved from the drawer document's own collection.
    pub(super) fn peek_follow_field(self: &Arc<Self>, id: u64, index: usize, x: f32, y: f32) {
        let found = lock(&self.st).tab(id).and_then(|t| Some((t.peek.field_at(index)?, t.peek.source.clone()?)));
        let Some(((path, value), src)) = found else { return };
        let Some(v) = followable_value(&path, Some(&value)).cloned() else { return };
        self.ref_jump(id, &src.db, &src.coll, &path, &v, x, y);
    }

    /// Opens (or shows) the referenced collection's tab filtered to its `_id` (0.6.0 `openRefTab`:
    /// an `_id` chip).
    pub(crate) fn open_ref(&self, session: String, target: RefTarget, id_text: &str) {
        let Some(me) = self.me.upgrade() else { return };
        let color = self.session_info(&session, &target.db).and_then(|(_, c, _)| parse_color(&c));
        me.open(session.clone(), color, target.db.clone(), target.coll.clone());
        let id = {
            let mut st = lock(&self.st);
            let Some(t) = st.tabs.iter_mut().find(|t| t.session == session && t.db == target.db && t.coll == target.coll) else { return };
            t.drafts.filter = Self::id_chip_filter(id_text);
            t.id
        };
        me.run(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0.6.0 RefMenu "Choose another collection…" filter: case-insensitive substring, no system.*, 50 max.
    #[test]
    fn choose_candidates_filter_the_collections() {
        let colls: Vec<String> = ["Orders", "users", "system.views", "order_items"].iter().map(|s| s.to_string()).collect();
        assert_eq!(choose_candidates(&colls, ""), vec!["Orders", "users", "order_items"]);
        assert_eq!(choose_candidates(&colls, " ORD "), vec!["Orders", "order_items"]);
        assert!(choose_candidates(&colls, "zzz").is_empty());
        let many: Vec<String> = (0..80).map(|i| format!("c{i}")).collect();
        assert_eq!(choose_candidates(&many, "c").len(), CHOOSE_MAX);
    }
}

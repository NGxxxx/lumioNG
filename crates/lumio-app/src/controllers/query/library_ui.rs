//! Save, the saved-query library panel and the history panel of the query tabs.

use std::sync::Arc;

use lumio_core::query_library::QueryNode;
use lumio_core::services::query_library;
use lumio_domain::query_tree::folder_options;
use slint::ComponentHandle;

use crate::bridge::lock;
use crate::controllers::shell::SAVED_QUERIES_OPEN_PREF_KEY as SAVED_OPEN_KEY;
use crate::msg::{msg, raw, raw_error_text};
use crate::QueryUi;

use super::*;

impl QueryTabs {
    /// Shows / hides the saved-queries panel and remembers it (0.6.0 `toggleSavedQueries`:
    /// `saved-queries-open` = "true" / "false").
    pub(super) fn set_saved_open(&self, open: bool) {
        lock(&self.st).saved_open = open;
        self.prefs.set(SAVED_OPEN_KEY, if open { "true" } else { "false" });
    }


    /// Save: overwrite the associated saved query, else ask for a name (Save as).
    pub fn save(self: &Arc<Self>) {
        let Some(id) = self.active_id() else { return };
        let Some((saved, db)) = self.with_tab(id, |t| (t.saved_id, t.db.clone())) else { return };
        let (blocked, exists) = {
            let lib = lock(&self.lib);
            (lib.load_error.is_some(), saved.and_then(|s| library::query_name(&lib.nodes, s)).is_some())
        };
        if blocked {
            return;
        }
        if let (true, Some(sid)) = (exists, saved) {
            let text = editor::text(id);
            let db = (!db.is_empty()).then_some(db);
            library::overwrite(&mut lock(&self.lib).nodes, sid, &text, db, now_ms());
            self.persist_library(Some("toast_query_updated"));
            return;
        }
        lock(&self.st).save_tab = Some(id);
        self.set_dialog("save", "", false);
    }

    pub(super) fn submit_save(self: &Arc<Self>, name: &str) {
        if name.is_empty() {
            return;
        }
        let folder = self.b.ui.upgrade().map_or(0, |ui| ui.global::<QueryUi>().get_save_folder());
        let tab = {
            let mut st = lock(&self.st);
            st.dialog.clear();
            st.save_tab.take()
        };
        let Some(id) = tab else { return self.refresh() };
        let Some(db) = self.with_tab(id, |t| t.db.clone()) else { return self.refresh() };
        let text = editor::text(id);
        let saved = {
            let mut lib = lock(&self.lib);
            if lib.load_error.is_some() {
                None
            } else {
                let parent = folder_options(&library::tree_nodes(&lib.nodes), "").get(folder.max(0) as usize).and_then(|f| f.id);
                Some(library::add_query(&mut lib.nodes, name, &text, (!db.is_empty()).then_some(db), parent, now_ms()))
            }
        };
        if let Some(sid) = saved {
            self.with_tab(id, |t| t.saved_id = Some(sid));
            self.persist_library(Some("toast_query_saved"));
        }
        self.refresh();
    }

    pub(super) fn load_library(self: &Arc<Self>) {
        let core = self.b.core.clone();
        let me = self.clone();
        self.b.run(async move { query_library::load_query_library(core) }, move |_, res| {
            {
                let mut lib = lock(&me.lib);
                lib.loaded = true;
                match res {
                    Ok(nodes) => {
                        lib.nodes = nodes;
                        lib.load_error = None;
                    }
                    // Corrupt file: keep it, show the error and block writes.
                    Err(e) => {
                        lib.nodes.clear();
                        lib.load_error = Some(raw_error_text(&e));
                    }
                }
            }
            me.refresh();
        });
    }

    /// Writes the whole library; `toast` on success (0.6.0 toasts Save / Save as).
    pub(super) fn persist_library(self: &Arc<Self>, toast: Option<&'static str>) {
        let nodes = lock(&self.lib).nodes.clone();
        let core = self.b.core.clone();
        let me = self.clone();
        self.b.run(async move { query_library::save_query_library(core, nodes) }, move |ui, res| {
            let err = res.err().map(|e| raw_error_text(&e));
            lock(&me.lib).save_error = err.clone();
            match (err, toast) {
                (Some(e), _) => crate::controllers::toasts::push(ui, crate::ToastLevel::Error, raw(e)),
                (None, Some(key)) => crate::controllers::toasts::push(ui, crate::ToastLevel::Info, msg(key, &[])),
                _ => {}
            }
            me.refresh();
        });
    }

    pub(super) fn saved_click(self: &Arc<Self>, id: u32) {
        let node = lock(&self.lib).nodes.iter().find(|n| library::node_id(n) == id).cloned();
        match node {
            Some(QueryNode::Folder { .. }) => {
                {
                    let mut lib = lock(&self.lib);
                    if !lib.expanded.remove(&id) {
                        lib.expanded.insert(id);
                    }
                }
                self.refresh();
            }
            Some(QueryNode::Query { .. }) => self.saved_action(Some(id), "open"),
            None => {}
        }
    }

    /// Saved-query row menu: open (new tab on the shown tab's session), rename, delete, new folder.
    pub(super) fn saved_action(self: &Arc<Self>, id: Option<u32>, action: &str) {
        let node = id.and_then(|id| lock(&self.lib).nodes.iter().find(|n| library::node_id(n) == id).cloned());
        match action {
            "open" => {
                let Some(QueryNode::Query { id, statement, db, .. }) = node else { return };
                let session = self.active_id().and_then(|a| self.with_tab(a, |t| t.session.clone())).or_else(|| self.sessions.active_session().map(|s| s.id));
                let Some(session) = session else { return };
                let db = db.filter(|d| self.sessions.databases(&session).contains(d)).unwrap_or_else(|| self.default_db(&session));
                self.open(&session, &db, &statement, Some(id));
            }
            "rename" => {
                let Some(n) = node else { return };
                lock(&self.st).name_target = Some(("rename".into(), Some(library::node_id(&n))));
                self.set_dialog("name", "", false);
                self.b.with_ui(|ui| ui.global::<QueryUi>().set_dialog_input(library::node_name(&n).into()));
            }
            "new-folder" => {
                let parent = match node {
                    Some(QueryNode::Folder { id, .. }) => Some(id),
                    _ => None,
                };
                lock(&self.st).name_target = Some(("new-folder".into(), parent));
                self.set_dialog("name", "", false);
            }
            "delete" => {
                let Some(n) = node else { return };
                let nid = library::node_id(&n);
                lock(&self.st).delete_target = Some(nid);
                // A folder's message also names how many saved queries go with it.
                let count = match &n {
                    QueryNode::Query { .. } => String::new(),
                    QueryNode::Folder { .. } => lumio_domain::query_tree::query_count_in(&library::tree_nodes(&lock(&self.lib).nodes), nid).to_string(),
                };
                self.set_dialog2("delete-saved", library::node_name(&n), &count, false);
            }
            _ => {}
        }
    }

    /// Drag-and-drop move of saved node `id` onto shown row `row`: into it when it is a folder, else
    /// to the root (0.6.0: a drop outside a folder row lands on the list background = root).
    pub(super) fn saved_move(self: &Arc<Self>, id: u32, row: i32) {
        let moved = {
            let mut lib = lock(&self.lib);
            if lib.load_error.is_some() {
                return;
            }
            let rows = library::rows(&lib.nodes, &lib.expanded);
            let target = usize::try_from(row).ok().and_then(|r| rows.get(r)).filter(|r| r.folder).map(|r| r.id as u32);
            let moved = library::move_node(&mut lib.nodes, id, target);
            if let (true, Some(t)) = (moved, target) {
                lib.expanded.insert(t);
            }
            moved
        };
        if moved {
            self.persist_library(None);
        }
        self.refresh();
    }

    pub(super) fn submit_name(self: &Arc<Self>, name: &str) {
        if name.is_empty() {
            return;
        }
        let target = {
            let mut st = lock(&self.st);
            st.dialog.clear();
            st.name_target.take()
        };
        let blocked = lock(&self.lib).load_error.is_some();
        if let (Some((mode, id)), false) = (target, blocked) {
            {
                let mut lib = lock(&self.lib);
                match (mode.as_str(), id) {
                    ("rename", Some(id)) => library::rename(&mut lib.nodes, id, name),
                    ("new-folder", parent) => {
                        library::add_folder(&mut lib.nodes, name, parent);
                        if let Some(p) = parent {
                            lib.expanded.insert(p);
                        }
                    }
                    _ => {}
                }
            }
            self.persist_library(None);
        }
        self.refresh();
    }

    pub(super) fn submit_delete(self: &Arc<Self>) {
        let target = {
            let mut st = lock(&self.st);
            st.dialog.clear();
            st.delete_target.take()
        };
        let blocked = lock(&self.lib).load_error.is_some();
        if let (Some(id), false) = (target, blocked) {
            library::remove(&mut lock(&self.lib).nodes, id);
            self.persist_library(None);
        }
        self.refresh();
    }

    pub(super) fn history_changed(self: &Arc<Self>) {
        if let Some(ui) = self.b.ui.upgrade() {
            let g = ui.global::<QueryUi>();
            let mut st = lock(&self.st);
            st.history_query = g.get_history_query().to_string();
            st.history_this_tab = g.get_history_this_tab();
            st.history_errors = g.get_history_errors();
        }
        self.refresh();
    }

    pub(super) fn history_toggle(self: &Arc<Self>, id: &str) {
        {
            let mut st = lock(&self.st);
            st.history_expanded = if st.history_expanded.as_deref() == Some(id) { None } else { Some(id.to_string()) };
        }
        self.refresh();
    }

    /// History "Load": replacing a different script asks first.
    pub(super) fn history_load(self: &Arc<Self>, entry: &str) {
        let (Some(e), Some(id)) = (self.history.get(entry), self.active_id()) else { return };
        let current = editor::text(id);
        if !current.trim().is_empty() && current != e.script {
            lock(&self.st).replace_with = Some((id, e.script));
            self.set_dialog("replace", "", false);
        } else {
            editor::set_text(id, &e.script);
        }
    }

    /// Command palette (controllers/palette.rs): every saved query as `(id, name, db)`.
    pub fn saved_queries(&self) -> Vec<(u32, String, Option<String>)> {
        lock(&self.lib)
            .nodes
            .iter()
            .filter_map(|n| match n {
                QueryNode::Query { id, name, db, .. } => Some((*id, name.clone(), db.clone())),
                QueryNode::Folder { .. } => None,
            })
            .collect()
    }

    /// Command palette: opens a saved query (as its panel's "Open") or a history entry in a new tab.
    pub fn open_saved(self: &Arc<Self>, id: u32) {
        self.saved_action(Some(id), "open");
    }
    pub fn open_history_entry(self: &Arc<Self>, entry: &str) {
        self.history_open_tab(entry);
    }

    /// History "Open in new tab": on the entry's own session (by saved connection, else label).
    pub(super) fn history_open_tab(self: &Arc<Self>, entry: &str) {
        let Some(e) = self.history.get(entry) else { return };
        let s = self.sessions.all_sessions().into_iter().find(|s| match e.conn_id {
            Some(c) => s.conn_id.map(i64::from) == Some(c),
            None => s.label == e.session_label,
        });
        match s.filter(|s| s.live) {
            Some(s) => {
                let db = if self.sessions.databases(&s.id).contains(&e.db) { e.db.clone() } else { self.default_db(&s.id) };
                self.open(&s.id, &db, &e.script, None);
            }
            None => self.b.with_ui(|ui| crate::controllers::toasts::push(ui, crate::ToastLevel::Error, msg("history_connect_first", &[&e.session_label]))),
        }
    }
}

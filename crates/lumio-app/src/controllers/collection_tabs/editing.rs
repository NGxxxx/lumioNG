//! Cell edits (staged, then committed with undo) and document deletes with confirmation.

use std::collections::HashSet;
use std::sync::Arc;

use lumio_core::services::{mutation, query};
use lumio_core::state::AppState;
use lumio_domain::confirm_policy::{confirm_level, describe_destructive, DestructiveOp, DestructiveTarget};
use lumio_domain::doc::Doc;
use lumio_domain::docid::id_json;
use lumio_domain::environment::Environment;
use lumio_domain::pending_edits::{stage_edit, PendingEdit};
use lumio_domain::schema::get_by_path;
use lumio_domain::undo::UndoKind;
use slint::ComponentHandle;

use crate::bridge::lock;
use crate::controllers::collection_edit::{cell_undo, commit_request, edit_seed, edit_value, ids_filter, EditKind};
use crate::controllers::grid_bridge::{self as gb, View};
use crate::controllers::toasts;
use crate::controllers::undo::{self, UNDO_DELETE_CAP};
use crate::msg::msg;
use crate::{AppWindow, CollUi, Msg, ToastLevel};

use super::*;

impl CollectionTabs {
    /// Opens the edit dialog for `path` of document `row` (a staged value is edited further).
    pub(crate) fn begin_edit(&self, id: u64, row: usize, path: &str) {
        crate::controllers::grid_menu::release_edit();
        let Some(doc) = gb::doc(id, row) else { return };
        let Some(id_json) = id_json(&doc) else {
            return self.status(msg("collection_view_no_id_update", &[]));
        };
        let current = get_by_path(&doc, path).cloned();
        let Some((text, kind)) = edit_seed(path, current.as_ref()) else {
            return self.status(msg("err_inline_unsupported", &[]));
        };
        let multiline = kind == EditKind::Modal;
        lock(&self.st).edit = Some(EditCtx { tab: id, id_json, path: path.to_string(), original: current, kind });
        self.b.with_ui(|ui| {
            let g = ui.global::<CollUi>();
            g.set_edit_path(path.into());
            g.set_edit_text(text.into());
            g.set_edit_multiline(multiline);
            g.set_edit_error(Msg::default());
            g.set_edit_open(true);
        });
    }

    /// Edit dialog Save: stages the value (pending edits bar), or shows why it is invalid.
    pub(crate) fn edit_commit(&self, text: &str) {
        let Some(ctx) = lock(&self.st).edit.clone() else { return };
        match edit_value(ctx.original.as_ref(), &ctx.kind, text) {
            Err(key) => self.b.with_ui(|ui| ui.global::<CollUi>().set_edit_error(msg(key, &[]))),
            Ok(after) => {
                let pending = {
                    let mut st = lock(&self.st);
                    st.edit = None;
                    let Some(t) = st.tab(ctx.tab) else { return };
                    // The staged "before" is the stored value, not an earlier staged one (stage_edit keeps it).
                    let edit = PendingEdit { id_json: ctx.id_json, path: ctx.path, before: ctx.original, after };
                    t.pending = stage_edit(&t.pending, edit);
                    t.pending.clone()
                };
                gb::set_pending(ctx.tab, &pending);
                self.b.with_ui(|ui| {
                    ui.global::<CollUi>().set_edit_open(false);
                    self.push(ui);
                });
            }
        }
    }

    pub(super) fn discard_pending(&self, id: u64) {
        if let Some(t) = lock(&self.st).tab(id) {
            t.pending.clear();
        }
        gb::set_pending(id, &[]);
        self.b.with_ui(|ui| self.push(ui));
    }

    /// Commit: one `update_one({_id}, {$set})` per staged edit (audited, read-only sessions refuse).
    /// Each written edit lands on the app-wide undo stack (one toast for the batch, as 0.6.0).
    pub(super) fn commit_pending(self: &Arc<Self>, id: u64) {
        let job = {
            let mut st = lock(&self.st);
            let Some(t) = st.tab(id) else { return };
            if t.pending.is_empty() || t.loading {
                return;
            }
            t.loading = true;
            (t.session.clone(), t.db.clone(), t.coll.clone(), t.pending.clone())
        };
        self.b.with_ui(|ui| self.push(ui));
        let (session, db, coll, edits) = job;
        let core = self.b.core.clone();
        let me = self.clone();
        let (s, d, c) = (session.clone(), db.clone(), coll.clone());
        self.b.run(
            async move {
                let (mut written, mut missing) = (Vec::new(), 0usize);
                for e in edits {
                    let Some((filter, update)) = commit_request(&e) else { continue };
                    match mutation::update_one(s.clone(), d.clone(), c.clone(), Some(filter), update, false, None, core.state::<AppState>()).await {
                        Ok(r) if r.matched == 0 => missing += 1,
                        Ok(_) => written.push(e),
                        Err(err) => return (written, missing, Some(crate::msg::error_msg(&err))),
                    }
                }
                (written, missing, None)
            },
            move |ui, (written, missing, error)| {
                if let Some(u) = undo::get() {
                    for e in &written {
                        u.record(&session, &db, &coll, cell_undo(e), false);
                    }
                }
                {
                    let mut st = lock(&me.st);
                    if let Some(t) = st.tab(id) {
                        t.loading = false;
                        t.pending.retain(|p| !written.contains(p));
                        if error.is_none() {
                            t.pending.clear(); // the rest matched no document
                        }
                    }
                }
                let pending = lock(&me.st).tab(id).map(|t| t.pending.clone()).unwrap_or_default();
                gb::set_pending(id, &pending);
                if !written.is_empty() {
                    let n = written.len().to_string();
                    let done = if written.len() == 1 { msg("pending_committed_one", &[]) } else { msg("pending_committed", &[&n]) };
                    toasts::push(ui, ToastLevel::Success, done);
                }
                if missing > 0 {
                    let m = if missing == 1 { msg("pending_missing_one", &[]) } else { msg("pending_missing", &[&missing.to_string()]) };
                    toasts::push(ui, ToastLevel::Error, m);
                }
                if let Some(m) = error {
                    toasts::push(ui, ToastLevel::Error, m);
                }
                me.load(id, false);
            },
        );
    }

    /// Delete selected: the confirm policy of the session's environment decides between a plain
    /// confirmation and typing the collection name.
    pub(crate) fn begin_delete(self: &Arc<Self>, id: u64, view: View) {
        let rows = gb::target_docs(id, view);
        if rows.is_empty() {
            return;
        }
        let docs: Vec<Doc> = rows.iter().filter_map(|&r| gb::doc(id, r)).collect();
        if docs.iter().any(|d| id_json(d).is_none()) {
            return self.status(msg("collection_view_selection_missing_id_delete", &[]));
        }
        self.begin_delete_docs(id, docs);
    }


    /// Asks to delete these documents of tab `id` (drawer Delete, Delete selected).
    pub(crate) fn begin_delete_docs(self: &Arc<Self>, id: u64, docs: Vec<Doc>) {
        let Some((session, db, coll)) = self.tab_target(id) else { return };
        let me = self.clone();
        self.ask_delete(&session, &db, &coll, &docs, move |_| me.load(id, true));
    }

    /// The delete confirmation (destructive policy of the session's environment) for documents of
    /// `db.coll`; once deleted (with an undo snapshot) `done` runs. Also used by query results.
    pub fn ask_delete(&self, session: &str, db: &str, coll: &str, docs: &[Doc], done: impl FnOnce(&AppWindow) + Send + 'static) {
        let ids: Option<Vec<String>> = docs.iter().map(id_json).collect();
        let Some(ids) = ids.filter(|v| !v.is_empty()) else {
            return self.status(msg("collection_view_no_id_delete", &[]));
        };
        let env = self.session_info(session, db).and_then(|(e, _, _)| Environment::parse(&e)).unwrap_or_default();
        let n = ids.len();
        let op = if n == 1 { DestructiveOp::DeleteOne } else { DestructiveOp::DeleteMany };
        let level = confirm_level(env, op, Some(n as u64));
        let target = DestructiveTarget { db: db.to_string(), coll: Some(coll.to_string()), ..DestructiveTarget::default() };
        let desc = describe_destructive(op, &target, Some(n as u64), level, n <= UNDO_DELETE_CAP);
        let count = n.to_string();
        let (title, action) = if n == 1 {
            (msg("destructive_title_deleteOne", &[]), msg("destructive_action_deleteOne", &[]))
        } else {
            (msg("destructive_title_deleteMany", &[]), msg("destructive_action_deleteMany", &[&count]))
        };
        lock(&self.st).delete = Some(DeleteJob { session: session.into(), db: db.into(), coll: coll.into(), ids, done: Box::new(done) });
        self.b.with_ui(|ui| {
            let g = ui.global::<CollUi>();
            g.set_delete_title(title);
            g.set_delete_action(action);
            g.set_delete_expected(desc.expected_name.unwrap_or_default().into());
            g.set_delete_open(true);
        });
    }

    /// Confirmed: full copies first (the grid may hold projected rows; an encrypting session's
    /// ciphertext is read as stored) so the delete can be undone, then `delete_many` by `_id`.
    pub(super) fn confirm_delete(self: &Arc<Self>) {
        let Some(job) = lock(&self.st).delete.take() else { return };
        self.b.with_ui(|ui| ui.global::<CollUi>().set_delete_open(false));
        let DeleteJob { session, db, coll, ids, done } = job;
        let Some(filter) = ids_filter(&ids) else { return };
        let core = self.b.core.clone();
        let (s, d, c) = (session.clone(), db.clone(), coll.clone());
        self.b.run(
            async move {
                let wanted: HashSet<String> = ids.iter().cloned().collect();
                let snapshot = if ids.len() <= UNDO_DELETE_CAP {
                    match query::find_raw_by_ids(s.clone(), d.clone(), c.clone(), ids.clone(), core.state::<AppState>()).await {
                        Ok(texts) => Some(texts.iter().filter_map(|t| serde_json::from_str::<Doc>(t).ok()).filter(|doc| id_json(doc).is_some_and(|i| wanted.contains(&i))).collect::<Vec<_>>()),
                        Err(_) => None,
                    }
                } else {
                    None
                };
                let snapshot_failed = ids.len() <= UNDO_DELETE_CAP && snapshot.is_none();
                let res = mutation::delete_many(s, d, c, Some(filter), false, core.state::<AppState>()).await.map_err(|e| crate::msg::error_msg(&e));
                (res, snapshot, snapshot_failed)
            },
            move |ui, (res, snapshot, snapshot_failed)| {
                if snapshot_failed {
                    toasts::push(ui, ToastLevel::Error, msg("undo_snapshot_failed", &[]));
                }
                match res {
                    Ok(n) => match snapshot.filter(|s| !s.is_empty()) {
                        Some(docs) => undo::record(&session, &db, &coll, UndoKind::Delete { docs }),
                        None => toasts::push(ui, ToastLevel::Success, msg("collection_view_bulk_deleted", &[&n.to_string()])),
                    },
                    Err(m) => toasts::push(ui, ToastLevel::Error, m),
                }
                done(ui);
            },
        );
    }
}

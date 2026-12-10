//! App-wide undo stack (0.6.0 `undo.svelte.ts`): cell edits, drawer / form saves (replace), inserts
//! and selection deletes. Each write records an entry and offers "Undo" in a toast for 10 s; an undo
//! re-reads the document first and never overwrites someone else's change without asking
//! (`CollUi.undo-conflict-open`). Newest first, at most 20 entries.
//!
//! One instance on the UI thread ([`install`] / [`get`]) so any screen can record a write (the document
//! form included) without plumbing. Views of a namespace an undo wrote to are told through
//! [`Undo::on_changed`] hooks (the collection tabs reload, the drawer refreshes).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use lumio_core::services::{mutation, query};
use lumio_core::state::AppState;
use lumio_domain::doc::Doc;
use lumio_domain::docid::id_json;
use lumio_domain::undo::{cap_entries, describe_undo, has_conflict, inverse_update, UndoEntry, UndoKind};
use slint::ComponentHandle;

use super::collection_edit::id_filter;
use super::toasts;
use crate::bridge::{lock, Bridge};
use crate::controllers::now_ms;
use crate::msg::{error_msg, msg, raw, raw_error_text};
use crate::{AppWindow, CollUi, Msg, ToastLevel};

/// Entries kept (0.6.0 `UNDO_CAP`).
pub const UNDO_CAP: usize = 20;
/// Text bytes the entries may keep (`lumio_domain::undo::undo_weight`); the newest is always kept.
pub const UNDO_MAX_BYTES: usize = 16_000_000;
/// How long the "<what happened> · Undo" toast stays.
const TOAST_TTL: Duration = Duration::from_secs(10);
/// Most documents one delete keeps for undo (0.6.0 `UNDO_DELETE_CAP`); above it the delete is irreversible.
pub const UNDO_DELETE_CAP: usize = 1000;

/// `(session, db, coll)` an undo wrote to.
/// `(window, session, db, coll, _id of the document the undo rewrote / removed — None for restores)`.
type ChangedHook = Box<dyn Fn(&AppWindow, &str, &str, &str, Option<&str>) + Send + Sync>;

#[derive(Default)]
struct State {
    entries: Vec<UndoEntry>,
    conflict: Option<UndoEntry>,
    busy: bool,
    next_id: u64,
}

pub struct Undo {
    b: Bridge,
    st: Mutex<State>,
    hooks: Mutex<Vec<ChangedHook>>,
}

thread_local! {
    /// The UI thread's stack (one window per process; tests each run their own window on their own thread).
    static UNDO: std::cell::RefCell<Option<Arc<Undo>>> = const { std::cell::RefCell::new(None) };
}

/// Creates the app-wide stack (once; later calls return the first one).
pub fn install(b: Bridge) -> Arc<Undo> {
    UNDO.with(|u| u.borrow_mut().get_or_insert_with(|| Arc::new(Undo { b, st: Mutex::new(State::default()), hooks: Mutex::new(Vec::new()) })).clone())
}

/// The app-wide stack, once installed.
pub fn get() -> Option<Arc<Undo>> {
    UNDO.with(|u| u.borrow().clone())
}

/// Records a write on the app-wide stack (no-op before [`install`]). UI thread.
pub fn record(session: &str, db: &str, coll: &str, kind: UndoKind) {
    if let Some(u) = get() {
        u.record(session, db, coll, kind, true);
    }
}

/// Toast text of an entry (0.6.0 `label`: `describeUndo` + `msgCount`).
pub fn label(e: &UndoEntry) -> Msg {
    let d = describe_undo(e);
    match (d.key, d.path) {
        (key, Some(path)) => msg(key, &[&path]),
        ("undo_delete", None) if d.count == 1 => msg("undo_delete_one", &["1"]),
        (key, None) => msg(key, &[&d.count.to_string()]),
    }
}

/// `_id` (canonical ExtJSON) of the document an entry is about (`None` for deletes).
pub fn id_of(e: &UndoEntry) -> Option<String> {
    match &e.kind {
        UndoKind::Cell(c) => Some(c.id_json.clone()),
        UndoKind::Replace { after, .. } => id_json(after),
        UndoKind::Insert { doc } => id_json(doc),
        UndoKind::Delete { .. } => None,
    }
}

/// A failed re-insert that can never succeed (the `_id` exists again).
fn is_duplicate(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    t.contains("e11000") || t.contains("duplicate key")
}

/// What a write did, for the caller's UI thread.
enum Applied {
    Done,
    /// Deleted documents restored: `(restored, total, duplicates, kept for retry)`.
    Restore { restored: usize, total: usize, duplicates: usize, retry: Vec<Doc> },
}

impl Undo {
    /// Hook told after an undo wrote to `(session, db, coll)`.
    pub fn on_changed(&self, f: impl Fn(&AppWindow, &str, &str, &str, Option<&str>) + Send + Sync + 'static) {
        lock(&self.hooks).push(Box::new(f));
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<CollUi>();
        let me = self.clone();
        g.on_undo_overwrite(move || me.confirm_overwrite());
        let me = self.clone();
        g.on_undo_cancel(move || me.cancel_overwrite());
    }

    pub fn is_empty(&self) -> bool {
        lock(&self.st).entries.is_empty()
    }

    #[cfg(test)]
    pub fn entries(&self) -> Vec<UndoEntry> {
        lock(&self.st).entries.clone()
    }

    /// Adds an entry (newest first, capped) and, with `toast`, shows "<what happened> · Undo".
    /// Returns its id.
    pub fn record(self: &Arc<Self>, session: &str, db: &str, coll: &str, kind: UndoKind, toast: bool) -> u64 {
        let (id, text) = {
            let mut st = lock(&self.st);
            st.next_id += 1;
            let e = UndoEntry { id: st.next_id, session_id: session.into(), db: db.into(), coll: coll.into(), at: now_ms(), kind };
            let out = (e.id, toast.then(|| label(&e)));
            st.entries.insert(0, e);
            cap_entries(&mut st.entries, UNDO_CAP, UNDO_MAX_BYTES);
            out
        };
        self.b.with_ui(|ui| {
            self.push_flag(ui);
            if let Some(text) = text {
                let me = self.clone();
                toasts::push_action(ui, ToastLevel::Success, text, msg("undo_action", &[]), TOAST_TTL, move |_| me.undo(id));
            }
        });
        id
    }

    fn remove(&self, id: u64) {
        lock(&self.st).entries.retain(|e| e.id != id);
    }

    fn push_flag(&self, ui: &AppWindow) {
        let st = lock(&self.st);
        let g = ui.global::<CollUi>();
        g.set_undo_available(!st.entries.is_empty());
        g.set_undo_conflict_open(st.conflict.is_some());
    }

    fn toast(&self, level: ToastLevel, m: Msg) {
        self.b.with_ui(|ui| toasts::push(ui, level, m));
    }

    /// Undoes the newest entry (Ctrl+Z, "Undo last change").
    pub fn undo_last(self: &Arc<Self>) {
        let first = lock(&self.st).entries.first().map(|e| e.id);
        match first {
            Some(id) => self.undo(id),
            None => self.toast(ToastLevel::Info, msg("undo_nothing", &[])),
        }
    }

    /// Undoes one entry. Edits, saves and inserts re-read the document first: if it changed since,
    /// nothing is written and the conflict dialog asks.
    pub fn undo(self: &Arc<Self>, id: u64) {
        let entry = {
            let mut st = lock(&self.st);
            let Some(e) = st.entries.iter().find(|e| e.id == id).cloned() else {
                drop(st);
                return self.toast(ToastLevel::Info, msg("undo_expired", &[]));
            };
            if st.busy {
                drop(st);
                return self.toast(ToastLevel::Info, msg("undo_busy", &[]));
            }
            st.busy = true;
            e
        };
        let core = self.b.core.clone();
        let me = self.clone();
        self.b.run(
            async move {
                if !matches!(entry.kind, UndoKind::Delete { .. }) {
                    let current = match id_of(&entry) {
                        None => None,
                        Some(doc_id) => {
                            let found = query::find_by_id(entry.session_id.clone(), entry.db.clone(), entry.coll.clone(), doc_id, core.clone(), core.state::<AppState>()).await;
                            match found {
                                Ok(text) => text.and_then(|t| serde_json::from_str::<Doc>(&t).ok()),
                                Err(e) => return (entry, Err(error_msg(&e)), false),
                            }
                        }
                    };
                    if matches!(entry.kind, UndoKind::Insert { .. }) && current.is_none() {
                        return (entry, Ok(None), false); // already gone: nothing left to undo
                    }
                    if has_conflict(&entry, current.as_ref()) {
                        return (entry, Ok(None), true);
                    }
                }
                let res = apply(&core, &entry).await;
                (entry, res.map(Some), false)
            },
            move |ui, (entry, res, conflict)| {
                lock(&me.st).busy = false;
                if conflict {
                    lock(&me.st).conflict = Some(entry);
                    return me.push_flag(ui);
                }
                me.finish(ui, &entry, res);
            },
        );
    }

    /// After an undo write (or its failure): drops / trims the entry, toasts, notifies the views.
    fn finish(&self, ui: &AppWindow, entry: &UndoEntry, res: Result<Option<Applied>, Msg>) {
        match res {
            Err(m) => toasts::push(ui, ToastLevel::Error, m),
            Ok(None) => {
                // An insert whose document is already gone.
                self.remove(entry.id);
                toasts::push(ui, ToastLevel::Info, msg("undo_gone", &[]));
            }
            Ok(Some(Applied::Done)) => {
                self.remove(entry.id);
                toasts::push(ui, ToastLevel::Success, msg("undo_done", &[]));
                self.changed(ui, entry);
            }
            Ok(Some(Applied::Restore { restored, total, duplicates, retry })) => {
                let lang = ui.get_language_key().to_string();
                if !retry.is_empty() {
                    // Keep the copies that could not be written: they are the only ones left.
                    let failed = retry.len();
                    if let Some(e) = lock(&self.st).entries.iter_mut().find(|e| e.id == entry.id) {
                        e.kind = UndoKind::Delete { docs: retry };
                    }
                    let text = crate::msg::text_now(&lang, "undo_failed_restore", &[&restored.to_string(), &total.to_string(), &failed.to_string()]);
                    toasts::push(ui, ToastLevel::Error, raw(text));
                } else {
                    self.remove(entry.id);
                    if restored == total {
                        let n = total.to_string();
                        toasts::push(ui, ToastLevel::Success, if total == 1 { msg("undo_restored_one", &[&n]) } else { msg("undo_restored", &[&n]) });
                    } else {
                        let text = crate::msg::text_now(&lang, "undo_partial", &[&restored.to_string(), &total.to_string(), &duplicates.to_string()]);
                        toasts::push(ui, ToastLevel::Error, raw(text));
                    }
                }
                if restored > 0 {
                    self.changed(ui, entry);
                }
            }
        }
        self.push_flag(ui);
    }

    fn changed(&self, ui: &AppWindow, e: &UndoEntry) {
        let id = id_of(e);
        for h in lock(&self.hooks).iter() {
            h(ui, &e.session_id, &e.db, &e.coll, id.as_deref());
        }
    }

    /// Conflict dialog "Overwrite": writes the earlier version anyway.
    pub fn confirm_overwrite(self: &Arc<Self>) {
        let entry = {
            let mut st = lock(&self.st);
            let Some(e) = st.conflict.take() else { return };
            st.busy = true;
            e
        };
        self.b.with_ui(|ui| self.push_flag(ui));
        let core = self.b.core.clone();
        let me = self.clone();
        self.b.run(
            async move {
                let res = apply(&core, &entry).await;
                (entry, res)
            },
            move |ui, (entry, res)| {
                lock(&me.st).busy = false;
                me.finish(ui, &entry, res.map(Some));
            },
        );
    }

    pub fn cancel_overwrite(&self) {
        lock(&self.st).conflict = None;
        self.b.with_ui(|ui| self.push_flag(ui));
    }
}

/// Writes the inverse of `e` (no conflict check).
async fn apply(core: &lumio_core::Core, e: &UndoEntry) -> Result<Applied, Msg> {
    let (s, d, c) = (e.session_id.clone(), e.db.clone(), e.coll.clone());
    let state = || core.state::<AppState>();
    match &e.kind {
        UndoKind::Replace { before, .. } => {
            let id = id_of(e).ok_or_else(|| msg("undo_gone", &[]))?;
            let json = serde_json::to_string(before).unwrap_or_default();
            mutation::replace_document(s, d, c, id, json, None, state()).await.map_err(|err| error_msg(&err))?;
            Ok(Applied::Done)
        }
        UndoKind::Cell(cell) => {
            let filter = id_filter(&cell.id_json).ok_or_else(|| msg("undo_gone", &[]))?;
            let r = mutation::update_one(s, d, c, Some(filter), inverse_update(cell), false, None, state()).await.map_err(|err| error_msg(&err))?;
            if r.matched == 0 {
                return Err(msg("undo_gone", &[]));
            }
            Ok(Applied::Done)
        }
        UndoKind::Insert { .. } => {
            let id = id_of(e).ok_or_else(|| msg("undo_gone", &[]))?;
            mutation::delete_document(s, d, c, id, state()).await.map_err(|err| error_msg(&err))?;
            Ok(Applied::Done)
        }
        UndoKind::Delete { docs } => {
            let (mut restored, mut duplicates, mut retry) = (0, 0, Vec::new());
            for doc in docs {
                let json = serde_json::to_string(doc).unwrap_or_default();
                match mutation::insert_document(s.clone(), d.clone(), c.clone(), json, state()).await {
                    Ok(_) => restored += 1,
                    // A re-created _id can never be restored; anything else (offline, read-only…) can be retried.
                    Err(err) if is_duplicate(&raw_error_text(&err)) => duplicates += 1,
                    Err(_) => retry.push(doc.clone()),
                }
            }
            Ok(Applied::Restore { restored, total: docs.len(), duplicates, retry })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumio_domain::undo::CellUndo;

    fn entry(kind: UndoKind) -> UndoEntry {
        UndoEntry { id: 1, session_id: "s".into(), db: "d".into(), coll: "c".into(), at: 0, kind }
    }
    fn doc(t: &str) -> Doc {
        serde_json::from_str(t).unwrap()
    }

    #[test]
    fn labels_follow_0_6_0_msg_count() {
        let cell = entry(UndoKind::Cell(CellUndo { id_json: "1".into(), path: "a.b".into(), before: None, after: None }));
        let l = label(&cell);
        assert_eq!((l.key.as_str(), l.arg.as_str()), ("undo_cell", "a.b"));
        assert_eq!(label(&entry(UndoKind::Delete { docs: vec![doc("{}")] })).key, "undo_delete_one");
        let many = label(&entry(UndoKind::Delete { docs: vec![doc("{}"), doc("{}")] }));
        assert_eq!((many.key.as_str(), many.arg.as_str()), ("undo_delete", "2"));
        assert_eq!(label(&entry(UndoKind::Insert { doc: doc("{}") })).key, "undo_insert");
        assert_eq!(label(&entry(UndoKind::Replace { before: doc("{}"), after: doc("{}") })).key, "undo_replace");
    }

    #[test]
    fn ids_of_entries() {
        assert_eq!(id_of(&entry(UndoKind::Insert { doc: doc(r#"{"_id":{"$oid":"64b000000000000000000001"}}"#) })).as_deref(), Some(r#"{"$oid":"64b000000000000000000001"}"#));
        assert_eq!(id_of(&entry(UndoKind::Replace { before: doc(r#"{"_id":2}"#), after: doc(r#"{"_id":2,"a":1}"#) })).as_deref(), Some("2"));
        assert_eq!(id_of(&entry(UndoKind::Delete { docs: vec![doc(r#"{"_id":1}"#)] })), None);
    }

    #[test]
    fn duplicate_key_errors_are_not_retried() {
        assert!(is_duplicate("Write: E11000 duplicate key error collection: d.c index: _id_"));
        assert!(is_duplicate("Duplicate Key"));
        assert!(!is_duplicate("Connection: timed out"));
    }
}

//! Watch tab (port of `watch.svelte.ts` / `queryWatch.svelte.ts`): "Data changes" records a change
//! stream, "Queries" follows the database profiler. A recording keeps running while its tab is in the
//! background and stops when the tab (or its session) closes. Batches are turned into display events
//! on the runtime thread; the window is refreshed by a UI timer at most every [`PUSH_EVERY`].

use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lumio_core::services::query;
use lumio_core::services::watch::watch_stop;
use lumio_core::state::AppState;
use lumio_domain::change_events::{
    doc_key, export_events, format_clock, trim_events,
    ChangeEvent, ChangeOp, EventFilter, KnownDocs, CHANGE_OPS,
};
use lumio_domain::doc::Doc;
use lumio_domain::profile_entries::{query_statement, QueryEntry, QueryKind, QUERY_KINDS};
use slint::ComponentHandle;

use super::confirm::Confirm;
use crate::bridge::{lock, Bridge};
use crate::controllers::toasts;
use crate::local_time::utc_offset_minutes;
use crate::msg::{msg, raw};
use crate::{AppWindow, Msg, ToastLevel, WatchUi};

mod push;
mod streams;
mod tail;

/// Legacy `WATCH_MAX_EVENTS` / `WATCH_MAX_CHARS`: older events drop off past either bound.
pub const MAX_EVENTS: usize = 10_000;
pub const MAX_CHARS: usize = 64_000_000;
/// Bound of a change recording, on `ChangeEvent::mem` (raw text plus the before / after states it
/// keeps parsed): the legacy bound, now counting every copy an event holds.
pub const MAX_CHANGE_MEM: usize = 64_000_000;
/// The shown tab is redrawn at most this often while events stream in.
const PUSH_EVERY: Duration = Duration::from_millis(250);

thread_local! {
    static PUSH_TIMER: slint::Timer = slint::Timer::default();
    static PUSH_OWNER: std::cell::RefCell<std::sync::Weak<Watch>> = const { std::cell::RefCell::new(std::sync::Weak::new()) };
}

static WATCH_SEQ: AtomicU64 = AtomicU64::new(0);

/// What a Watch tab watches: a collection, a database (`coll` empty) or the deployment (both empty).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Scope {
    pub session: String,
    pub db: String,
    pub coll: String,
    /// One document only (`_id` as canonical ExtJSON, grid row menu "Watch this document"); "" = all.
    pub id: String,
}

impl Scope {
    /// "db.coll", "db" or "" (whole deployment).
    pub fn label(&self) -> String {
        match (self.db.as_str(), self.coll.as_str()) {
            ("", _) => String::new(),
            (db, "") => db.to_string(),
            (db, coll) => format!("{db}.{coll}"),
        }
    }
    fn db(&self) -> Option<String> {
        (!self.db.is_empty()).then(|| self.db.clone())
    }
    fn coll(&self) -> Option<String> {
        (!self.db.is_empty() && !self.coll.is_empty()).then(|| self.coll.clone())
    }
    /// Legacy `documentPipeline` for a one-document watch.
    fn pipeline(&self) -> Option<String> {
        (!self.id.is_empty() && self.coll().is_some()).then(|| lumio_domain::change_events::document_pipeline(&self.id))
    }
}

/// `KnownDocs` key of a one-document scope, as `to_change_event` builds it (`ns|JSON.stringify(_id)`).
fn seed_key(s: &Scope) -> String {
    let id = serde_json::from_str::<serde_json::Value>(&s.id).map_or_else(|_| s.id.clone(), |v| v.to_string());
    doc_key(&format!("{}.{}", s.db, s.coll), &id)
}

fn now_ms() -> f64 {
    crate::controllers::now_ms() as f64
}

fn clock(ms: f64) -> String {
    format_clock(ms as i64, &utc_offset_minutes)
}

fn pretty(d: &Doc) -> String {
    serde_json::to_string_pretty(d).unwrap_or_default()
}

fn value_text(v: Option<&serde_json::Value>) -> String {
    v.map(|v| serde_json::to_string(v).unwrap_or_default()).unwrap_or_default()
}

/// Legacy `isDenied`: the user lacks the changeStream / find privilege.
pub fn is_denied(raw: &str) -> bool {
    raw.contains("Unauthorized") || raw.contains("(code 13)")
}

fn op_index(op: ChangeOp) -> usize {
    CHANGE_OPS.iter().position(|o| *o == op).unwrap_or(4)
}

fn kind_index(k: QueryKind) -> usize {
    QUERY_KINDS.iter().position(|o| *o == k).unwrap_or(2)
}

/// Appends `batch` and drops the oldest past [`MAX_EVENTS`] or `max_size`; returns how many were dropped.
pub fn append_bounded<T>(list: &mut Vec<T>, batch: Vec<T>, max_size: usize, size: impl Fn(&T) -> usize) -> u64 {
    list.extend(batch);
    let kept = trim_events(list, MAX_EVENTS, max_size, size).len();
    let drop = list.len() - kept;
    list.drain(..drop);
    drop as u64
}

/// Shows only `i`; when it is already the only one shown, shows every one again (legacy `soloOp`).
pub fn solo<T: Copy + Eq + std::hash::Hash>(set: &HashSet<T>, all: &[T], v: T) -> HashSet<T> {
    if set.len() == 1 && set.contains(&v) {
        all.iter().copied().collect()
    } else {
        HashSet::from([v])
    }
}

pub fn toggle<T: Copy + Eq + std::hash::Hash>(set: &mut HashSet<T>, v: T) {
    if !set.remove(&v) {
        set.insert(v);
    }
}

struct Changes {
    status: &'static str,
    error: Option<Msg>,
    denied: bool,
    pre_images: bool,
    events: Vec<ChangeEvent>,
    dropped: u64,
    ops: HashSet<ChangeOp>,
    text: String,
    selected: Option<u64>,
    known: KnownDocs,
    seq: u64,
    watch_id: Option<String>,
    d_tab: &'static str,
    started: bool,
}

impl Default for Changes {
    fn default() -> Self {
        Changes {
            status: "paused",
            error: None,
            denied: false,
            pre_images: false,
            events: Vec::new(),
            dropped: 0,
            ops: CHANGE_OPS.into_iter().collect(),
            text: String::new(),
            selected: None,
            known: KnownDocs::default(),
            seq: 0,
            watch_id: None,
            d_tab: "changes",
            started: false,
        }
    }
}

impl Changes {
    fn filter(&self) -> EventFilter {
        EventFilter { ops: self.ops.clone(), text: self.text.clone() }
    }
}

struct Queries {
    status: &'static str,
    unavailable: (&'static str, String),
    error: Option<Msg>,
    capture_all: bool,
    slowms: i64,
    entries: Vec<QueryEntry>,
    dropped: u64,
    kinds: HashSet<QueryKind>,
    needs_index: bool,
    text: String,
    selected: Option<u64>,
    seq: u64,
    watch_id: Option<String>,
    q_tab: &'static str,
}

impl Queries {
    fn new(db: bool) -> Queries {
        Queries {
            status: if db { "idle" } else { "unavailable" },
            unavailable: if db { ("", String::new()) } else { ("deployment", String::new()) },
            error: None,
            capture_all: true,
            slowms: 100,
            entries: Vec::new(),
            dropped: 0,
            kinds: QUERY_KINDS.into_iter().collect(),
            needs_index: false,
            text: String::new(),
            selected: None,
            seq: 0,
            watch_id: None,
            q_tab: "command",
        }
    }
}

struct Tab {
    mode: &'static str,
    changes: Changes,
    queries: Queries,
}

#[derive(Default)]
struct State {
    tabs: HashMap<Scope, Tab>,
    shown: Option<Scope>,
    /// Seqs of the rows on screen (index = row).
    visible: Vec<u64>,
    q_visible: Vec<u64>,
    /// What the tables on screen were built from, and the newest seq they have looked at: new rows
    /// are appended and trimmed ones dropped while these stay the same (`push::tail`).
    rows_view: Option<push::ChangesView>,
    q_rows_view: Option<push::QueriesView>,
    last_seq: u64,
    q_last_seq: u64,
    /// The selected event / query the detail panes show (`(tab, seq, pre-images)`), and the event
    /// range the history was listed for: they are rebuilt only when these change.
    detail: Option<(Scope, Option<u64>, bool)>,
    history: Option<(Option<u64>, u64)>,
    q_detail: Option<(Scope, Option<u64>)>,
    dirty: bool,
}

impl State {
    /// Another tab is shown (or the shown one closed): the next push rebuilds everything.
    fn forget_shown(&mut self) {
        self.visible.clear();
        self.q_visible.clear();
        self.rows_view = None;
        self.q_rows_view = None;
        self.detail = None;
        self.history = None;
        self.q_detail = None;
    }
}

/// Called after a stream / profiler starts: `(session, mongosh statement, ms)` for the command log.
pub type LogHook = Box<dyn Fn(&str, String, u64) + Send + Sync>;
/// "Open document": `(session, db, coll, current document)` (the document form).
pub type OpenDocHook = Box<dyn Fn(&str, &str, &str, Doc) + Send + Sync>;
/// "Open in Query tab": `(session, db, statement)`.
pub type OpenQueryHook = Box<dyn Fn(&str, &str, &str) + Send + Sync>;

pub struct Watch {
    b: Bridge,
    confirm: Arc<Confirm>,
    st: Mutex<State>,
    log: Mutex<Option<LogHook>>,
    open_doc: Mutex<Option<OpenDocHook>>,
    open_query: Mutex<Option<OpenQueryHook>>,
    /// Called when the set of recording tabs changed (the strip's dot), and that set.
    on_live: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    live: Mutex<Vec<Scope>>,
}

impl Watch {
    pub fn new(b: Bridge, confirm: Arc<Confirm>) -> Arc<Watch> {
        Arc::new(Watch {
            b,
            confirm,
            st: Mutex::new(State::default()),
            log: Mutex::new(None),
            open_doc: Mutex::new(None),
            open_query: Mutex::new(None),
            on_live: Mutex::new(None),
            live: Mutex::new(Vec::new()),
        })
    }

    pub fn set_on_live_changed(&self, f: impl Fn() + Send + Sync + 'static) {
        *lock(&self.on_live) = Some(Box::new(f));
    }

    /// Calls the live hook when a tab started or stopped recording since the last check.
    pub(super) fn note_live(&self) {
        let now: Vec<Scope> = {
            let st = lock(&self.st);
            let mut v: Vec<Scope> = st.tabs.iter().filter(|(_, t)| t.changes.status == "recording" || t.queries.status == "recording").map(|(s, _)| s.clone()).collect();
            v.sort_by(|a, b| (&a.session, &a.db, &a.coll, &a.id).cmp(&(&b.session, &b.db, &b.coll, &b.id)));
            v
        };
        let changed = {
            let mut live = lock(&self.live);
            let changed = *live != now;
            *live = now;
            changed
        };
        if changed {
            if let Some(f) = lock(&self.on_live).as_ref() {
                f();
            }
        }
    }

    /// "Open document" on a change event opens the document form through `f`.
    pub fn set_on_open_document(&self, f: impl Fn(&str, &str, &str, Doc) + Send + Sync + 'static) {
        *lock(&self.open_doc) = Some(Box::new(f));
    }

    /// "Open in Query tab" on a profiled query opens a query tab through `f`.
    pub fn set_on_open_query(&self, f: impl Fn(&str, &str, &str) + Send + Sync + 'static) {
        *lock(&self.open_query) = Some(Box::new(f));
    }

    /// The selected change event: `(session, ns, _id text, op)`.
    fn selected_event(&self) -> Option<(String, String, String, ChangeOp)> {
        let st = lock(&self.st);
        let s = st.shown.clone()?;
        let c = &st.tabs.get(&s)?.changes;
        let e = c.events.iter().find(|e| Some(e.seq) == c.selected)?;
        Some((s.session.clone(), e.ns.clone(), e.id_text.clone()?, e.op))
    }

    /// The re-runnable statement of the selected profiled query: `(session, db, statement)`.
    fn selected_statement(&self) -> Option<(String, String, String)> {
        let st = lock(&self.st);
        let s = st.shown.clone()?;
        let q = &st.tabs.get(&s)?.queries;
        let e = q.entries.iter().find(|e| Some(e.seq) == q.selected)?;
        let db = e.ns.split_once('.').map_or_else(|| s.db.clone(), |(d, _)| d.to_string());
        Some((s.session.clone(), db, query_statement(e)?))
    }

    /// "Open document" (0.6.0 `openCurrent`): reads the document as it is now; gone → toast.
    fn open_current(self: &Arc<Self>) {
        let Some((session, ns, id, op)) = self.selected_event() else { return };
        let Some((db, coll)) = ns.split_once('.').map(|(d, c)| (d.to_string(), c.to_string())) else { return };
        if op == ChangeOp::Delete {
            return;
        }
        let core = self.b.core.clone();
        let me = self.clone();
        let (s, d, c) = (session.clone(), db.clone(), coll.clone());
        self.b.run(async move { query::find_by_id(s, d, c, id, core.clone(), core.state::<AppState>()).await }, move |ui, res| match res {
            Ok(Some(text)) => match serde_json::from_str::<Doc>(&text) {
                Ok(doc) => {
                    if let Some(f) = lock(&me.open_doc).as_ref() {
                        f(&session, &db, &coll, doc);
                    }
                }
                Err(_) => toasts::push(ui, ToastLevel::Error, msg("watch_doc_gone", &[])),
            },
            Ok(None) => toasts::push(ui, ToastLevel::Error, msg("watch_doc_gone", &[])),
            Err(e) => toasts::push(ui, ToastLevel::Error, crate::msg::error_msg(&e)),
        });
    }

    pub fn set_log(&self, f: impl Fn(&str, String, u64) + Send + Sync + 'static) {
        *lock(&self.log) = Some(Box::new(f));
    }

    fn log(&self, session: &str, cmd: String, ms: u64) {
        if let Some(f) = lock(&self.log).as_ref() {
            f(session, cmd, ms);
        }
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<WatchUi>();
        let me = self.clone();
        g.on_set_mode(move |m| me.set_mode(if m == "queries" { "queries" } else { "changes" }));
        let me = self.clone();
        g.on_toggle(move || me.with_shown(|me, s| me.toggle_changes(s)));
        let me = self.clone();
        g.on_clear(move || {
            me.edit(|t| {
                let c = &mut t.changes;
                c.events.clear();
                c.dropped = 0;
                c.selected = None;
            })
        });
        let me = self.clone();
        g.on_toggle_op(move |i| me.edit(|t| toggle(&mut t.changes.ops, CHANGE_OPS[(i.clamp(0, 4)) as usize])));
        let me = self.clone();
        g.on_solo_op(move |i| me.edit(|t| t.changes.ops = solo(&t.changes.ops, &CHANGE_OPS, CHANGE_OPS[(i.clamp(0, 4)) as usize])));
        let me = self.clone();
        g.on_search_changed(move |q| me.edit(|t| t.changes.text = q.to_string()));
        let me = self.clone();
        g.on_select(move |i| {
            let seq = usize::try_from(i).ok().and_then(|i| lock(&me.st).visible.get(i).copied());
            me.edit(|t| t.changes.selected = seq);
        });
        let me = self.clone();
        g.on_set_d_tab(move |t| {
            let tab = match t.as_str() {
                "history" => "history",
                "json" => "json",
                _ => "changes",
            };
            me.edit(|x| x.changes.d_tab = tab);
        });
        let me = self.clone();
        g.on_export(move || me.export(false));
        let me = self.clone();
        g.on_copy_id(move || {
            if let Some((_, _, id, _)) = me.selected_event() {
                me.b.with_ui(|ui| ui.invoke_copy_text(id.into()));
            }
        });
        let me = self.clone();
        g.on_open_doc(move || me.open_current());
        let me = self.clone();
        g.on_q_copy(move || {
            if let Some((_, _, stmt)) = me.selected_statement() {
                me.b.with_ui(|ui| ui.invoke_copy_text(stmt.into()));
            }
        });
        let me = self.clone();
        g.on_q_open(move || {
            if let (Some((s, d, stmt)), Some(f)) = (me.selected_statement(), lock(&me.open_query).as_ref()) {
                f(&s, &d, &stmt);
            }
        });

        let me = self.clone();
        g.on_q_start(move || me.with_shown(|me, s| me.start_queries(s)));
        let me = self.clone();
        g.on_q_toggle(move || {
            me.with_shown(|me, s| {
                let live = lock(&me.st).tabs.get(&s).is_some_and(|t| matches!(t.queries.status, "recording" | "starting"));
                if live {
                    me.pause_queries(&s);
                } else {
                    me.start_queries(s);
                }
            })
        });
        let me = self.clone();
        g.on_q_clear(move || {
            me.edit(|t| {
                t.queries.entries.clear();
                t.queries.dropped = 0;
                t.queries.selected = None;
            })
        });
        let me = self.clone();
        g.on_q_toggle_kind(move |i| me.edit(|t| toggle(&mut t.queries.kinds, QUERY_KINDS[(i.clamp(0, 2)) as usize])));
        let me = self.clone();
        g.on_q_needs_index_changed(move |v| me.edit(|t| t.queries.needs_index = v));
        let me = self.clone();
        g.on_q_solo_kind(move |i| me.edit(|t| t.queries.kinds = solo(&t.queries.kinds, &QUERY_KINDS, QUERY_KINDS[(i.clamp(0, 2)) as usize])));
        let me = self.clone();
        g.on_q_search_changed(move |q| me.edit(|t| t.queries.text = q.to_string()));
        let me = self.clone();
        g.on_q_select(move |i| {
            let seq = usize::try_from(i).ok().and_then(|i| lock(&me.st).q_visible.get(i).copied());
            me.edit(|t| t.queries.selected = seq);
        });
        let me = self.clone();
        g.on_q_set_tab(move |t| me.edit(|x| x.queries.q_tab = if t == "json" { "json" } else { "command" }));
        let me = self.clone();
        g.on_q_export(move || me.export(true));

        PUSH_OWNER.with(|o| *o.borrow_mut() = Arc::downgrade(self));
    }

    /// The redraw timer runs only while a Watch tab is shown. UI thread.
    fn sync_push_timer(&self, shown: bool) {
        PUSH_TIMER.with(|t| {
            if !shown {
                t.stop();
            } else if !t.running() {
                t.start(slint::TimerMode::Repeated, PUSH_EVERY, || {
                    let Some(me) = PUSH_OWNER.with(|o| o.borrow().upgrade()) else { return };
                    let dirty = std::mem::take(&mut lock(&me.st).dirty);
                    if dirty {
                        me.b.with_ui(|ui| me.push(ui));
                    }
                });
            }
        });
    }

    fn with_shown(self: &Arc<Self>, f: impl FnOnce(&Arc<Self>, Scope)) {
        let s = lock(&self.st).shown.clone();
        if let Some(s) = s {
            f(self, s);
        }
    }

    /// Changes the shown tab's state, then redraws it.
    fn edit(self: &Arc<Self>, f: impl FnOnce(&mut Tab)) {
        {
            let mut st = lock(&self.st);
            let Some(s) = st.shown.clone() else { return };
            let Some(t) = st.tabs.get_mut(&s) else { return };
            f(t);
        }
        self.b.with_ui(|ui| self.push(ui));
    }

    /// Opens the tab's state (first time only) in `mode`; the change stream starts the first time its
    /// mode is shown, the profiler only when the user asks (it changes server settings).
    pub fn open(self: &Arc<Self>, s: Scope, mode: &'static str) {
        {
            let mut st = lock(&self.st);
            let has_db = !s.db.is_empty();
            let t = st.tabs.entry(s.clone()).or_insert_with(|| Tab { mode, changes: Changes::default(), queries: Queries::new(has_db) });
            t.mode = mode;
        }
        self.ensure_started(&s);
    }

    fn ensure_started(self: &Arc<Self>, s: &Scope) {
        let start = {
            let mut st = lock(&self.st);
            let Some(t) = st.tabs.get_mut(s) else { return };
            let go = t.mode == "changes" && !t.changes.started;
            if go {
                t.changes.started = true;
            }
            go
        };
        if start {
            self.start_changes(s.clone());
        }
    }

    fn set_mode(self: &Arc<Self>, mode: &'static str) {
        let Some(s) = lock(&self.st).shown.clone() else { return };
        if let Some(t) = lock(&self.st).tabs.get_mut(&s) {
            t.mode = mode;
        }
        self.ensure_started(&s);
        self.b.with_ui(|ui| self.push(ui));
    }

    pub fn show(&self, s: Option<Scope>) {
        let mut st = lock(&self.st);
        if st.shown != s {
            st.forget_shown();
        }
        let shown = s.is_some();
        st.shown = s;
        drop(st);
        self.sync_push_timer(shown);
    }

    /// Stops both recordings and forgets the tab.
    pub fn close(&self, s: &Scope) {
        let t = {
            let mut st = lock(&self.st);
            if st.shown.as_ref() == Some(s) {
                st.shown = None;
            }
            // A tab reopened on the same scope counts its seqs from 1 again.
            st.forget_shown();
            st.tabs.remove(s)
        };
        if let Some(t) = t {
            for id in [t.changes.watch_id, t.queries.watch_id].into_iter().flatten() {
                self.stop(&s.session, id);
            }
        }
    }

    /// Whether the tab's state exists (headless tests).
    #[cfg(test)]
    pub(crate) fn is_open(&self, s: &Scope) -> bool {
        lock(&self.st).tabs.contains_key(s)
    }

    /// Whether either mode of the tab records right now (the strip's live dot).
    pub fn is_live(&self, s: &Scope) -> bool {
        lock(&self.st).tabs.get(s).is_some_and(|t| t.changes.status == "recording" || t.queries.status == "recording")
    }

    fn stop(&self, session: &str, id: String) {
        let (core, session) = (self.b.core.clone(), session.to_string());
        self.b.run(async move { watch_stop(session, id, core.state::<AppState>()).await }, |_, _| {});
    }

    // ---- export ----------------------------------------------------------------------------------

    fn export(self: &Arc<Self>, queries: bool) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let Some(s) = lock(&self.st).shown.clone() else { return };
        let base = if !s.coll.is_empty() { s.coll.clone() } else if !s.db.is_empty() { s.db.clone() } else { "deployment".into() };
        let name = if queries { format!("{}-profile.json", if s.coll.is_empty() && s.db.is_empty() { "queries".into() } else { base }) } else { format!("{base}-changes.json") };
        let me = self.clone();
        self.confirm.ask_path(&ui, msg("watch_export", &[]), super::gridfs::default_download_path(&name), move |ui, path| {
            let (text, count) = {
                let st = lock(&me.st);
                let Some(t) = st.tabs.get(&s) else { return };
                if queries {
                    let body: Vec<String> = t.queries.entries.iter().map(|e| serde_json::to_string(&e.raw).unwrap_or_default()).collect();
                    (format!("[\n{}\n]\n", body.join(",\n")), t.queries.entries.len())
                } else {
                    (export_events(&t.changes.events), t.changes.events.len())
                }
            };
            let _ = ui;
            me.b.run(async move { std::fs::write(&path, text).map(|_| count) }, |ui, res| match res {
                Ok(n) => toasts::push(ui, ToastLevel::Info, msg("watch_exported", &[&n.to_string()])),
                Err(e) => toasts::push(ui, ToastLevel::Error, raw(e.to_string())),
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::push::event_detail;
    use super::*;
    use lumio_domain::change_events::to_change_event;
    use serde_json::json;

    fn ev(seq: u64, raw: serde_json::Value, known: &mut KnownDocs) -> ChangeEvent {
        to_change_event(raw.as_object().unwrap().clone(), seq, 0.0, 10, known)
    }

    #[test]
    fn one_document_seed_is_the_before_of_the_first_update() {
        let s = Scope { session: "s".into(), db: "app".into(), coll: "orders".into(), id: r#"{ "$oid": "65a1b2c3d4e5f6a7b8c9d0e1" }"#.into() };
        let mut known = KnownDocs::default();
        known.set(&seed_key(&s), json!({ "_id": { "$oid": "65a1b2c3d4e5f6a7b8c9d0e1" }, "qty": 1 }).as_object().unwrap().clone());
        let e = ev(
            1,
            json!({ "operationType": "update", "ns": { "db": "app", "coll": "orders" }, "documentKey": { "_id": { "$oid": "65a1b2c3d4e5f6a7b8c9d0e1" } },
                "updateDescription": { "updatedFields": { "qty": 2 }, "removedFields": [] } }),
            &mut known,
        );
        assert_eq!(e.before.as_ref().and_then(|b| b.get("qty")), Some(&json!(1)), "the seeded document is the before image");
    }

    #[test]
    fn scope_labels() {
        let s = |db: &str, coll: &str| Scope { session: "s".into(), db: db.into(), coll: coll.into(), id: String::new() };
        assert_eq!(s("", "").label(), "");
        assert_eq!(s("app", "").label(), "app");
        assert_eq!(s("app", "orders").label(), "app.orders");
        assert_eq!(s("", "orders").coll(), None, "a collection needs its database");
    }

    #[test]
    fn appending_keeps_the_newest_within_the_bounds() {
        let mut v: Vec<u32> = (0..MAX_EVENTS as u32).collect();
        let dropped = append_bounded(&mut v, vec![1, 2, 3], MAX_CHARS, |_| 1);
        assert_eq!(dropped, 3);
        assert_eq!(v.len(), MAX_EVENTS);
        assert_eq!(v.last(), Some(&3));
        let mut big = vec![1u32];
        assert_eq!(append_bounded(&mut big, vec![2], MAX_CHARS, |_| MAX_CHARS), 1, "always keeps the newest");
        assert_eq!(big, [2]);
    }

    #[test]
    fn solo_shows_one_then_all_again() {
        let all: HashSet<ChangeOp> = CHANGE_OPS.into_iter().collect();
        let one = solo(&all, &CHANGE_OPS, ChangeOp::Delete);
        assert_eq!(one, HashSet::from([ChangeOp::Delete]));
        assert_eq!(solo(&one, &CHANGE_OPS, ChangeOp::Delete), all);
        let mut s = all.clone();
        toggle(&mut s, ChangeOp::Insert);
        assert!(!s.contains(&ChangeOp::Insert));
    }

    #[test]
    fn denied_errors_are_recognised() {
        assert!(is_denied("Command failed: Unauthorized: not authorized on app"));
        assert!(is_denied("error (code 13)"));
        assert!(!is_denied("network timeout"));
    }

    #[test]
    fn detail_explains_where_previous_values_come_from() {
        let mut known = KnownDocs::default();
        let ns = json!({ "db": "app", "coll": "o" });
        let ins = ev(1, json!({ "operationType": "insert", "ns": ns, "documentKey": { "_id": 1 }, "fullDocument": { "_id": 1, "a": 1 } }), &mut known);
        let (cap, warn, doc, rows) = event_detail(&ins, true);
        assert_eq!((cap.key.as_str(), warn, rows.len()), ("watch_inserted_doc", false, 0));
        assert!(doc.contains("\"a\""));
        let upd = json!({ "operationType": "update", "ns": ns, "documentKey": { "_id": 1 },
            "updateDescription": { "updatedFields": { "a": 2 }, "removedFields": [], "truncatedArrays": [] } });
        let e = ev(2, upd.clone(), &mut known);
        let (cap, _, _, rows) = event_detail(&e, true);
        assert_eq!(cap.key, "", "previous state seen in this recording");
        assert_eq!(rows, [vec!["a".to_string(), "1".into(), "2".into()]]);
        let e = ev(3, upd, &mut KnownDocs::default());
        let (cap, warn, _, rows) = event_detail(&e, false);
        assert_eq!((cap.key.as_str(), warn), ("watch_before_unknown_preimages", true));
        assert_eq!(rows[0][2], "2");
        let del = ev(4, json!({ "operationType": "delete", "ns": ns, "documentKey": { "_id": 9 } }), &mut KnownDocs::default());
        assert_eq!(event_detail(&del, true).0.key, "watch_deleted_unknown");
    }
}

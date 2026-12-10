//! Open sessions (port of `sessionManager.svelte.ts`, the sidebar of `NamespacePanel.svelte` and the
//! timers of `sessionHealth.svelte.ts`).
//! Several sessions are open at once, each with its own id (`conn:<id>` for a saved connection,
//! `adhoc:<n>` otherwise), colour, environment badge, status and namespace tree. Which one is focused
//! and what it shows lives in `Nav` (row clicks go there). Closing one closes only its own tabs.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use lumio_core::error::AppError;
use lumio_core::services::{connection, query};
use lumio_core::state::AppState;
use lumio_domain::gridfs_bucket::detect_gridfs_bucket;
use lumio_domain::namespaces::{sort_collection_names, CollectionSortMode, DbInfo};
use lumio_domain::nsfilter::filter_namespaces;
use lumio_domain::session::{adhoc_label, adhoc_session_id, alloc_color, saved_session_id};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::collection_tabs::CollectionTabs;
use super::nav::Page;
use super::toasts;
use crate::bridge::{lock, Bridge};
use crate::conn_form::ConnectRequest;
use crate::health::{after_ping, backoff, ping_timer_needed, Status, PING_INTERVAL};
use crate::msg::{error_msg, msg};
use crate::{AppWindow, Msg, NsRow, SessionsUi, ToastLevel};

/// Legacy `SEARCH_DEBOUNCE_MS`.
const FILTER_DEBOUNCE: Duration = Duration::from_millis(250);

pub struct Session {
    pub id: String,
    pub label: String,
    pub color: String,
    pub status: Status,
    pub req: ConnectRequest,
    pub databases: Vec<DbInfo>,
    pub tree_error: Option<Msg>,
    pub collapsed: bool,
    pub expanded: HashSet<String>,
    /// When the session last connected (status bar "Connected: …").
    pub connected_at: Option<Instant>,
}

/// One sidebar row, before it becomes a Slint `NsRow`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Session { index: usize },
    /// "Overview" (the session's Host tab), under the header of a live session.
    Overview { index: usize },
    Db { index: usize, db: String, open: bool },
    Coll { index: usize, db: String, coll: String },
    Error { index: usize },
    Footer { index: usize, dbs: usize, colls: usize },
}

/// Flattens the open sessions into sidebar rows (legacy NamespacePanel + NamespaceTree): a header
/// per session; unless collapsed, its error, then its (filtered) databases, the collections of the
/// open ones, and a count footer. A filter opens every database with a matching collection.
/// Collections follow the View › Sort collections setting (0.6.0 `collectionSort`).
pub fn build_rows(sessions: &[Session], query: &str, sort: CollectionSortMode) -> Vec<Row> {
    let mut rows = Vec::new();
    for (index, s) in sessions.iter().enumerate() {
        rows.push(Row::Session { index });
        if s.collapsed {
            continue;
        }
        if s.status.is_live() {
            rows.push(Row::Overview { index });
        }
        if s.tree_error.is_some() {
            rows.push(Row::Error { index });
        }
        let filtered = filter_namespaces(&s.databases, query);
        let mut colls = 0;
        for d in &filtered.databases {
            colls += d.collections.len();
            let open = (!query.trim().is_empty() && filtered.expand.contains(&d.name)) || s.expanded.contains(&d.name);
            rows.push(Row::Db { index, db: d.name.clone(), open });
            if open {
                for c in sort_collection_names(&d.collections, sort) {
                    rows.push(Row::Coll { index, db: d.name.clone(), coll: c });
                }
            }
        }
        if s.status.is_live() {
            rows.push(Row::Footer { index, dbs: filtered.databases.len(), colls });
        }
    }
    rows
}

/// `#rrggbb` → colour (transparent when unreadable).
pub fn parse_color(hex: &str) -> Option<slint::Color> {
    let h = hex.strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    Some(slint::Color::from_rgb_u8((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

#[derive(Default)]
struct HealthState {
    failures: HashMap<String, u32>,
    in_flight: HashSet<String>,
    reconnecting: HashSet<String>,
    /// Sessions lost after a reconnect attempt: (attempts so far, next retry).
    lost: HashMap<String, (u32, Instant)>,
}

#[derive(Default)]
struct State {
    sessions: Vec<Session>,
    adhoc_seq: u64,
    query: String,
    rows: Vec<Row>,
    pending_close: Option<String>,
    health: HealthState,
    /// View › Sort collections (prefs `collection-sort`) and Show system databases
    /// (`show-system-databases`), set by controllers/settings.rs.
    sort: CollectionSortMode,
    show_system: bool,
    /// Collections opened from the sidebar / palette: `(connection id, db, coll)`; drained by the
    /// recent-collections hook (0.6.0 `recentCollections.touch`).
    on_open: Option<OpenHook>,
    /// `(session, db, <prefix>.files)` checked for the relaxed GridFS rule (0.6.0
    /// `gridfsBucketProbe`): probed once; listed in `gridfs_empty` when the count was 0.
    gridfs_probed: HashSet<(String, String, String)>,
    gridfs_empty: HashSet<(String, String, String)>,
}

/// Called when a collection is opened from the sidebar or the palette: `(saved connection id, db, coll)`.
type OpenHook = Arc<dyn Fn(Option<u32>, &str, &str) + Send + Sync>;

/// Completion of a connect: `(window, succeeded)`.
type Done = Box<dyn FnOnce(&AppWindow, bool) + Send>;
type ConnectedHook = Box<dyn Fn(&AppWindow, u32) + Send + Sync>;

/// What other screens (server / admin tabs) need to know about an open session.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionInfo {
    pub id: String,
    pub label: String,
    pub color: String,
    pub environment: String,
    pub read_only: bool,
    /// Contains credentials: mask before showing.
    pub uri: String,
    pub conn_id: Option<u32>,
    pub live: bool,
}

impl SessionInfo {
    fn of(s: &Session) -> SessionInfo {
        SessionInfo {
            id: s.id.clone(),
            label: s.label.clone(),
            color: s.color.clone(),
            environment: s.req.environment.clone(),
            read_only: s.req.read_only,
            uri: s.req.uri.clone(),
            conn_id: s.req.conn_id,
            live: s.status.is_live(),
        }
    }
}

pub struct Sessions {
    b: Bridge,
    tabs: Arc<CollectionTabs>,
    st: Mutex<State>,
    on_connected: Mutex<Option<ConnectedHook>>,
    nav: OnceLock<Weak<super::nav_ctl::Nav>>,
}

thread_local! {
    static HEALTH_TIMER: slint::Timer = slint::Timer::default();
    static HEALTH_OWNER: std::cell::RefCell<std::sync::Weak<Sessions>> = const { std::cell::RefCell::new(std::sync::Weak::new()) };
}

fn health_timer_needed(st: &State) -> bool {
    ping_timer_needed(st.sessions.iter().filter(|s| s.status.is_live()).count(), st.health.lost.len())
}

/// Records a finished reconnect: success clears the loss, failure schedules the next backoff retry.
fn record_reconnect(st: &mut State, sid: &str, ok: bool, now: Instant) {
    st.health.reconnecting.remove(sid);
    if ok {
        st.health.lost.remove(sid);
        st.health.failures.remove(sid);
    } else if st.sessions.iter().any(|s| s.id == sid) {
        let attempts = st.health.lost.get(sid).map(|(a, _)| *a).unwrap_or(0);
        st.health.lost.insert(sid.to_string(), (attempts + 1, now + backoff(attempts)));
    }
}

/// Starts / stops the 30 s health ping timer. UI thread.
fn sync_health_timer(needed: bool) {
    HEALTH_TIMER.with(|t| {
        if !needed {
            t.stop();
        } else if !t.running() {
            t.start(slint::TimerMode::Repeated, PING_INTERVAL, || {
                if let Some(me) = HEALTH_OWNER.with(|o| o.borrow().upgrade()) {
                    me.check_all();
                }
            });
        }
    });
}

impl Sessions {
    pub fn new(b: Bridge, tabs: Arc<CollectionTabs>) -> Arc<Sessions> {
        Arc::new(Sessions { b, tabs, st: Mutex::new(State::default()), on_connected: Mutex::new(None), nav: OnceLock::new() })
    }

    /// The bridge to the runtime and window (the debug `LUMIO_DEV_OPEN` hook).
    #[cfg(debug_assertions)]
    pub(crate) fn bridge(&self) -> &Bridge {
        &self.b
    }

    /// Called after every successful connect of a saved connection (stamps "last connected").
    pub fn set_on_connected(&self, f: impl Fn(&AppWindow, u32) + Send + Sync + 'static) {
        *lock(&self.on_connected) = Some(Box::new(f));
    }

    pub fn set_nav(&self, nav: Weak<super::nav_ctl::Nav>) {
        let _ = self.nav.set(nav);
    }

    fn nav(&self) -> Option<Arc<super::nav_ctl::Nav>> {
        self.nav.get().and_then(Weak::upgrade)
    }

    fn active_id(&self) -> Option<String> {
        self.nav()?.active_session_id()
    }

    /// The open session `id`.
    pub fn session_info(&self, id: &str) -> Option<SessionInfo> {
        lock(&self.st).sessions.iter().find(|s| s.id == id).map(SessionInfo::of)
    }

    /// Every open session, in sidebar order (MCP's connection list).
    pub fn all_sessions(&self) -> Vec<SessionInfo> {
        lock(&self.st).sessions.iter().map(SessionInfo::of).collect()
    }

    /// The focused session.
    pub fn active_session(&self) -> Option<SessionInfo> {
        let id = self.active_id()?;
        lock(&self.st).sessions.iter().find(|s| s.id == id).map(SessionInfo::of)
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<SessionsUi>();
        let me = self.clone();
        g.on_row_clicked(move |i| me.row_clicked(i.max(0) as usize));
        let me = self.clone();
        g.on_toggle(move |i| me.toggle(i.max(0) as usize));
        let me = self.clone();
        g.on_close_session(move |i| me.ask_close(i.max(0) as usize));
        let me = self.clone();
        g.on_confirm_disconnect(move || me.confirm_close());
        let me = self.clone();
        g.on_menu_action(move |i, action| me.menu_action(i.max(0) as usize, &action));
        super::sidebar_menu::wire(ui, self);
        let weak = ui.as_weak();
        g.on_manage(move || {
            if let Some(ui) = weak.upgrade() {
                ui.global::<crate::ConnUi>().set_manager_open(true);
            }
        });

        // Debounced filter (immediate when cleared). Timers are not Send: they stay on the UI thread.
        let timer = Rc::new(slint::Timer::default());
        let me = self.clone();
        g.on_filter_changed(move |q| {
            let q = q.to_string();
            if q.trim().is_empty() {
                timer.stop();
                me.set_query(String::new());
                return;
            }
            let me = me.clone();
            timer.start(slint::TimerMode::SingleShot, FILTER_DEBOUNCE, move || me.set_query(q.clone()));
        });

        // Health pings run only while a session is live or awaiting a retry (see `sync_health_timer`).
        HEALTH_OWNER.with(|o| *o.borrow_mut() = Arc::downgrade(self));

        self.push(ui);
    }

    fn set_query(&self, q: String) {
        lock(&self.st).query = q;
        self.b.with_ui(|ui| self.push(ui));
    }

    /// Opens a session for `req`, or focuses the one already open for the same saved connection.
    /// `done(ui, ok)` runs once the connect finished (at once for an existing session).
    pub fn focus_or_open(self: &Arc<Self>, req: ConnectRequest, done: impl FnOnce(&AppWindow, bool) + Send + 'static) {
        let opened = {
            let mut st = lock(&self.st);
            let id = match req.conn_id {
                Some(c) => saved_session_id(c),
                None => {
                    st.adhoc_seq += 1;
                    adhoc_session_id(st.adhoc_seq)
                }
            };
            if let Some(s) = st.sessions.iter_mut().find(|s| s.id == id) {
                // The saved connection may have been relabelled (environment / colour) since it was opened.
                let env_changed = req.environment != s.req.environment;
                if env_changed {
                    s.req.environment = req.environment.clone();
                }
                if !req.color.is_empty() && req.color != s.color {
                    s.color = req.color.clone();
                }
                s.req.mcp_access = req.mcp_access.clone();
                let meta = (env_changed && s.status.is_live()).then(|| (s.id.clone(), s.label.clone(), req.environment.clone()));
                Err((id, meta))
            } else {
                let label = if req.conn_id.is_some() { req.label.clone() } else { adhoc_label(st.adhoc_seq) };
                let color = if req.color.is_empty() {
                    let used: Vec<&str> = st.sessions.iter().map(|s| s.color.as_str()).collect();
                    alloc_color(&used).to_string()
                } else {
                    req.color.clone()
                };
                st.sessions.push(Session {
                    id: id.clone(),
                    label,
                    color,
                    status: Status::Connecting,
                    req,
                    databases: Vec::new(),
                    tree_error: None,
                    collapsed: false,
                    expanded: HashSet::new(),
                    connected_at: None,
                });
                Ok(id)
            }
        };
        match opened {
            Ok(id) => {
                if let Some(nav) = self.nav() {
                    nav.session_opened(&id, false);
                }
                self.b.with_ui(|ui| self.push(ui));
                self.perform_connect(id, Box::new(done));
            }
            Err((id, meta)) => {
                if let Some(nav) = self.nav() {
                    nav.session_opened(&id, true);
                }
                if let Some((id, label, env)) = meta {
                    let core = self.b.core.clone();
                    self.b.run(async move { connection::set_session_meta(id, label, env, core.state::<AppState>()).await }, |_, _| {});
                }
                self.b.with_ui(|ui| {
                    self.push(ui);
                    done(ui, true);
                });
            }
        }
    }

    /// Shared connect flow of a new session and a reconnect.
    fn perform_connect(self: &Arc<Self>, id: String, done: Done) {
        let Some(req) = lock(&self.st).sessions.iter().find(|s| s.id == id).map(|s| (s.req.clone(), s.label.clone())) else { return };
        let (req, label) = req;
        self.b.with_ui(|ui| ui.set_status(msg("session_manager_btn_connecting", &[])));
        let core = self.b.core.clone();
        let me = self.clone();
        let sid = id.clone();
        let show_system = lock(&self.st).show_system;
        self.b.run(
            async move {
                let state = core.state::<AppState>();
                connection::connect(
                    core.clone(),
                    sid.clone(),
                    req.uri.clone(),
                    req.read_only,
                    req.ssh.clone(),
                    Some(label),
                    Some(req.environment.clone()),
                    req.proxy.clone(),
                    req.conn_id,
                    state.clone(),
                )
                .await?;
                Ok::<_, AppError>(connection::list_namespaces(sid, show_system, state).await)
            },
            move |ui, res| {
                let conn_id = {
                    let mut st = lock(&me.st);
                    let Some(s) = st.sessions.iter_mut().find(|s| s.id == id) else { return }; // closed meanwhile
                    match res {
                        Ok(tree) => {
                            s.status = Status::Connected;
                            s.connected_at = Some(Instant::now());
                            match tree {
                                Ok(dbs) => {
                                    s.databases = dbs.into_iter().map(|d| DbInfo { name: d.name, collections: d.collections }).collect();
                                    s.tree_error = None;
                                }
                                Err(e) => s.tree_error = Some(error_msg(&e)),
                            }
                            ui.set_status(msg("namespace_panel_status_connected", &[]));
                            Ok(s.req.conn_id)
                        }
                        Err(e) => {
                            s.status = Status::Error;
                            Err(e)
                        }
                    }
                };
                me.push(ui);
                if conn_id.is_ok() {
                    if let Some(nav) = me.nav() {
                        nav.session_connected(&id);
                    }
                }
                match conn_id {
                    Ok(conn_id) => {
                        if let (Some(c), Some(hook)) = (conn_id, lock(&me.on_connected).as_ref()) {
                            hook(ui, c);
                        }
                        done(ui, true);
                    }
                    Err(e) => {
                        // Legacy kept the driver error in the command log (not ported yet): show it.
                        let m = error_msg(&e);
                        ui.set_status(m.clone());
                        toasts::push(ui, ToastLevel::Error, m);
                        done(ui, false);
                    }
                }
            },
        );
    }

    pub fn reconnect(self: &Arc<Self>, id: &str, done: impl FnOnce(&AppWindow, bool) + Send + 'static) {
        {
            let mut st = lock(&self.st);
            let Some(s) = st.sessions.iter_mut().find(|s| s.id == id) else { return };
            s.status = Status::Connecting;
        }
        self.b.with_ui(|ui| self.push(ui));
        self.perform_connect(id.to_string(), Box::new(done));
    }

    fn focus(&self, id: &str) {
        if let Some(nav) = self.nav() {
            nav.focus_session(id);
        }
    }

    fn row_clicked(self: &Arc<Self>, i: usize) {
        let row = lock(&self.st).rows.get(i).cloned();
        let Some(row) = row else { return };
        match row {
            Row::Session { index } => {
                let (id, failed) = {
                    let st = lock(&self.st);
                    let Some(s) = st.sessions.get(index) else { return };
                    (s.id.clone(), s.status == Status::Error)
                };
                if failed {
                    let me = self.clone();
                    let sid = id.clone();
                    self.reconnect(&id, move |_, _| me.forget_lost(&sid));
                } else {
                    self.focus(&id);
                    self.toggle_session(index);
                }
            }
            Row::Overview { index } => {
                let Some(id) = lock(&self.st).sessions.get(index).map(|s| s.id.clone()) else { return };
                if let Some(nav) = self.nav() {
                    nav.select_host(&id);
                }
            }
            // 0.6.0 `selectDb`: the database page, and the database opens / closes in the tree.
            Row::Db { index, db, .. } => {
                let id = {
                    let mut st = lock(&self.st);
                    let Some(s) = st.sessions.get_mut(index) else { return };
                    if !s.expanded.remove(&db) {
                        s.expanded.insert(db.clone());
                    }
                    s.id.clone()
                };
                self.b.with_ui(|ui| self.push(ui));
                if let Some(nav) = self.nav() {
                    nav.select_database(&id, &db);
                }
            }
            Row::Coll { index, db, coll } => {
                let Some(id) = lock(&self.st).sessions.get(index).map(|s| s.id.clone()) else { return };
                self.opened(&id, &db, &coll);
                if let Some(nav) = self.nav() {
                    nav.select_collection(&id, &db, &coll);
                }
            }
            Row::Error { .. } | Row::Footer { .. } => {}
        }
    }

    /// Environment label (`""`/`dev`/`staging`/`prod`), colour and the collections of `db` of session
    /// `id` (collection tabs: delete confirmation policy, reference targets, opening a referenced tab).
    pub fn coll_context(&self, id: &str, db: &str) -> Option<(String, String, Vec<String>)> {
        let st = lock(&self.st);
        let s = st.sessions.iter().find(|s| s.id == id)?;
        let colls = s.databases.iter().find(|d| d.name == db).map(|d| d.collections.clone()).unwrap_or_default();
        Some((s.req.environment.clone(), s.color.clone(), colls))
    }

    /// Every collection of every live session, for the command palette: `(session id, session label, db, coll)`.
    pub fn palette_namespaces(&self) -> Vec<(String, String, String, String)> {
        let st = lock(&self.st);
        let mut out = Vec::new();
        for s in st.sessions.iter().filter(|s| s.status.is_live()) {
            for d in &s.databases {
                for c in &d.collections {
                    out.push((s.id.clone(), s.label.clone(), d.name.clone(), c.clone()));
                }
            }
        }
        out
    }

    /// Shows the collection page of `db.coll` on session `id` (palette, workspace restore).
    pub fn open_collection(self: &Arc<Self>, id: &str, db: String, coll: String) {
        if !lock(&self.st).sessions.iter().any(|s| s.id == id) {
            return;
        }
        self.opened(id, &db, &coll);
        if let Some(nav) = self.nav() {
            nav.select_collection(id, &db, &coll);
        }
    }

    /// The bucket name when `db.coll` is a GridFS bucket's `.files` collection (with its `.chunks`, or
    /// probed empty: 0.6.0 AppShell / `gridfsBucketProbe`).
    pub fn gridfs_bucket(&self, id: &str, db: &str, coll: &str) -> Option<String> {
        let st = lock(&self.st);
        let s = st.sessions.iter().find(|s| s.id == id)?;
        let colls = s.databases.iter().find(|d| d.name == db).map(|d| d.collections.as_slice()).unwrap_or_default();
        let empty = st.gridfs_empty.contains(&(id.to_string(), db.to_string(), coll.to_string()));
        detect_gridfs_bucket(colls, coll, empty)
    }

    /// Redraws the sidebar (the selected row follows `Nav`).
    pub fn refresh_rows(&self) {
        self.b.with_ui(|ui| self.push(ui));
    }

    /// Headless tests: session `id` connected with this tree (no server).
    #[cfg(test)]
    pub(crate) fn set_test_tree(&self, id: &str, dbs: &[(&str, &[&str])]) {
        {
            let mut st = lock(&self.st);
            let Some(s) = st.sessions.iter_mut().find(|s| s.id == id) else { return };
            s.status = Status::Connected;
            s.databases = dbs.iter().map(|(n, c)| DbInfo { name: n.to_string(), collections: c.iter().map(|x| x.to_string()).collect() }).collect();
        }
        self.b.with_ui(|ui| self.push(ui));
    }

    /// What sidebar row `i` points at — `(session id, db, coll)`; `db` is
    /// empty for a session header, `coll` is `None` for a database or session row.
    pub fn row_target(&self, i: usize) -> Option<(String, String, Option<String>)> {
        let st = lock(&self.st);
        let (index, db, coll) = match st.rows.get(i)? {
            Row::Session { index } => (*index, String::new(), None),
            Row::Db { index, db, .. } => (*index, db.clone(), None),
            Row::Coll { index, db, coll } => (*index, db.clone(), Some(coll.clone())),
            _ => return None,
        };
        Some((st.sessions.get(index)?.id.clone(), db, coll))
    }

    /// The current sidebar row of a [`Sessions::row_target`] (rows move as lists arrive).
    pub fn row_of(&self, target: &(String, String, Option<String>)) -> Option<usize> {
        (0..lock(&self.st).rows.len()).find(|&i| self.row_target(i).as_ref() == Some(target))
    }

    /// The database names of session `id`, in sidebar order.
    pub fn databases(&self, id: &str) -> Vec<String> {
        lock(&self.st).sessions.iter().find(|s| s.id == id).map(|s| s.databases.iter().map(|d| d.name.clone()).collect()).unwrap_or_default()
    }

    /// Environment label of session `id` (`""`, `"dev"`, `"staging"`, `"prod"`).
    pub fn session_env(&self, id: &str) -> Option<String> {
        lock(&self.st).sessions.iter().find(|s| s.id == id).map(|s| s.req.environment.clone())
    }

    /// Re-reads session `id`'s databases and collections (after a create / drop / rename).
    #[allow(dead_code)] // used by the Phase 7 collection / database dialogs
    pub fn refresh_session(self: &Arc<Self>, id: &str) {
        let index = lock(&self.st).sessions.iter().position(|s| s.id == id);
        if let Some(index) = index {
            self.refresh(index);
        }
    }

    /// View › Sort collections / Show system databases: re-sorts the sidebar, and re-reads every live
    /// session's tree when the system-database choice changed (0.6.0 refreshed each session's tree).
    pub fn set_view_options(self: &Arc<Self>, sort: CollectionSortMode, show_system: bool) {
        let reload = {
            let mut st = lock(&self.st);
            st.sort = sort;
            let changed = st.show_system != show_system;
            st.show_system = show_system;
            if changed { st.sessions.len() } else { 0 }
        };
        self.b.with_ui(|ui| self.push(ui));
        for i in 0..reload {
            self.refresh(i);
        }
    }

    /// Calls `f` whenever a collection is opened from the sidebar or the palette.
    pub fn set_on_open_collection(&self, f: impl Fn(Option<u32>, &str, &str) + Send + Sync + 'static) {
        lock(&self.st).on_open = Some(Arc::new(f));
    }

    fn opened(&self, id: &str, db: &str, coll: &str) {
        let (hook, conn) = {
            let st = lock(&self.st);
            (st.on_open.clone(), st.sessions.iter().find(|s| s.id == id).and_then(|s| s.req.conn_id))
        };
        if let Some(h) = hook {
            h(conn, db, coll);
        }
    }

    /// File › Refresh: re-reads the focused session's tree.
    pub fn refresh_active(self: &Arc<Self>) {
        let active = self.active_id();
        let index = {
            let st = lock(&self.st);
            active.as_deref().and_then(|a| st.sessions.iter().position(|s| s.id == a))
        };
        if let Some(i) = index {
            self.refresh(i);
        }
    }

    /// Status bar: the focused session's label, its collection count and when it connected (live only).
    pub fn status_info(&self) -> Option<(String, usize, Option<Instant>)> {
        let active = self.active_id()?;
        let active = active.as_str();
        let st = lock(&self.st);
        let s = st.sessions.iter().find(|s| s.id == active && s.status.is_live())?;
        Some((s.label.clone(), s.databases.iter().map(|d| d.collections.len()).sum(), s.connected_at))
    }

    /// Re-reads a live session's databases and collections (context menu "Refresh").
    fn refresh(self: &Arc<Self>, index: usize) {
        let id = {
            let st = lock(&self.st);
            match st.sessions.get(index) {
                Some(s) if s.status.is_live() => s.id.clone(),
                _ => return,
            }
        };
        let (core, me, sid) = (self.b.core.clone(), self.clone(), id.clone());
        let show_system = lock(&self.st).show_system;
        self.b.run_busy("common_running", async move { connection::list_namespaces(sid, show_system, core.state::<AppState>()).await }, move |ui, res| {
            {
                let mut st = lock(&me.st);
                let Some(s) = st.sessions.iter_mut().find(|s| s.id == id) else { return };
                match res {
                    Ok(dbs) => {
                        s.databases = dbs.into_iter().map(|d| DbInfo { name: d.name, collections: d.collections }).collect();
                        s.tree_error = None;
                    }
                    Err(e) => s.tree_error = Some(error_msg(&e)),
                }
            }
            me.push(ui);
            me.probe_gridfs(&id);
        });
    }

    /// A `<prefix>.files` without its `.chunks` is still a GridFS bucket when it is empty (the
    /// driver creates `.chunks` lazily): count each such collection once per session (0.6.0
    /// `gridfsBucketProbe`; a failed count leaves it a plain collection).
    fn probe_gridfs(self: &Arc<Self>, sid: &str) {
        let todo: Vec<(String, String, String)> = {
            let mut st = lock(&self.st);
            let Some(s) = st.sessions.iter().find(|s| s.id == sid) else { return };
            let found: Vec<(String, String, String)> = s
                .databases
                .iter()
                .flat_map(|d| {
                    d.collections
                        .iter()
                        .filter(|c| c.ends_with(".files") && detect_gridfs_bucket(&d.collections, c, false).is_none() && detect_gridfs_bucket(&d.collections, c, true).is_some())
                        .map(|c| (sid.to_string(), d.name.clone(), c.clone()))
                        .collect::<Vec<_>>()
                })
                .collect();
            found.into_iter().filter(|k| st.gridfs_probed.insert(k.clone())).collect()
        };
        for key in todo {
            let (core, me) = (self.b.core.clone(), self.clone());
            let (s, d, c) = key.clone();
            self.b.run(async move { query::count_documents(s, d, c, None, Some(10_000), core.state::<AppState>()).await }, move |ui, res| {
                if matches!(res, Ok(0)) {
                    lock(&me.st).gridfs_empty.insert(key);
                    me.push(ui);
                }
            });
        }
    }

    /// A context-menu choice on sidebar row `i`: "refresh" | "manage" | "disconnect" | "reconnect".
    fn menu_action(self: &Arc<Self>, i: usize, action: &str) {
        let row = lock(&self.st).rows.get(i).cloned();
        let index = match row {
            Some(Row::Session { index } | Row::Overview { index } | Row::Db { index, .. } | Row::Coll { index, .. }) => index,
            _ => return,
        };
        match action {
            "refresh" => self.refresh(index),
            "disconnect" => {
                if let Some(Row::Session { .. }) = row {
                    self.ask_close(i);
                }
            }
            // A bucket's `.files` collection shows the GridFS panel as its Data view.
            "gridfs" => {
                let id = lock(&self.st).sessions.get(index).map(|s| s.id.clone());
                if let (Some(id), Some(Row::Coll { db, coll, .. }), Some(nav)) = (id, &row, self.nav()) {
                    nav.select_collection(&id, db, coll);
                }
            }
            // Work tabs for the row's scope (session = deployment, database, collection).
            "watch" | "watch-queries" | "compare" => {
                let id = lock(&self.st).sessions.get(index).map(|s| s.id.clone());
                let (db, coll) = match &row {
                    Some(Row::Db { db, .. }) => (db.clone(), String::new()),
                    Some(Row::Coll { db, coll, .. }) => (db.clone(), coll.clone()),
                    _ => (String::new(), String::new()),
                };
                if let (Some(id), Some(nav)) = (id, self.nav()) {
                    match action {
                        "compare" => nav.open_compare(Some(&id), &db, &coll),
                        "watch" => nav.open_watch(Some(&id), Some(db), Some(coll), None, "changes"),
                        _ => nav.open_watch(Some(&id), Some(db), Some(coll), None, "queries"),
                    }
                }
            }
            "reconnect" => {
                let id = lock(&self.st).sessions.get(index).map(|s| s.id.clone());
                if let Some(id) = id {
                    self.reconnect(&id, |_, _| {});
                }
            }
            _ => {}
        }
    }

    fn toggle_session(&self, index: usize) {
        {
            let mut st = lock(&self.st);
            let Some(s) = st.sessions.get_mut(index) else { return };
            s.collapsed = !s.collapsed;
        }
        self.b.with_ui(|ui| self.push(ui));
    }

    fn toggle(&self, i: usize) {
        let row = lock(&self.st).rows.get(i).cloned();
        if let Some(Row::Session { index }) = row {
            self.toggle_session(index);
        }
    }

    fn ask_close(&self, i: usize) {
        let target = {
            let mut st = lock(&self.st);
            let Some(Row::Session { index }) = st.rows.get(i).cloned() else { return };
            let Some(s) = st.sessions.get(index) else { return };
            let t = (s.id.clone(), s.label.clone());
            st.pending_close = Some(t.0.clone());
            t
        };
        let pending = self.tabs.pending_count_of(&target.0) as i32;
        self.b.with_ui(|ui| {
            let g = ui.global::<SessionsUi>();
            g.set_confirm_label(target.1.into());
            g.set_confirm_pending(pending);
            g.set_confirm_open(true);
        });
    }

    fn confirm_close(self: &Arc<Self>) {
        self.b.with_ui(|ui| ui.global::<SessionsUi>().set_confirm_open(false));
        let id = lock(&self.st).pending_close.take();
        if let Some(id) = id {
            self.close_session(&id);
        }
    }

    /// Closes session `id`: its work tabs are released (`Nav::session_closed`), then its cached Data view.
    pub fn close_session(self: &Arc<Self>, id: &str) {
        {
            let mut st = lock(&self.st);
            st.sessions.retain(|s| s.id != id);
            st.health.failures.remove(id);
            st.health.lost.remove(id);
        }
        if let Some(nav) = self.nav() {
            nav.session_closed(id);
        }
        self.tabs.evict_session(id);
        self.b.with_ui(|ui| self.push(ui));
        let core = self.b.core.clone();
        let sid = id.to_string();
        self.b.run(async move { connection::disconnect(sid, core.state::<AppState>()).await }, |_, _| {});
    }

    // ---- health -------------------------------------------------------------------------------

    fn forget_lost(&self, id: &str) {
        let mut st = lock(&self.st);
        st.health.lost.remove(id);
        sync_health_timer(health_timer_needed(&st));
    }

    /// Pings every connected or degraded session once, and retries lost ones whose backoff expired.
    fn check_all(self: &Arc<Self>) {
        let (live, due) = {
            let mut st = lock(&self.st);
            let open: HashSet<String> = st.sessions.iter().map(|s| s.id.clone()).collect();
            st.health.failures.retain(|id, _| open.contains(id));
            st.health.lost.retain(|id, _| open.contains(id));
            let now = Instant::now();
            let due: Vec<String> = st.health.lost.iter().filter(|(_, (_, at))| *at <= now).map(|(id, _)| id.clone()).collect();
            let live: Vec<String> =
                st.sessions.iter().filter(|s| s.status.is_live() && !st.health.in_flight.contains(&s.id)).map(|s| s.id.clone()).collect();
            (live, due)
        };
        for id in due {
            self.reconnect_now(id);
        }
        for id in live {
            self.check(id);
        }
    }

    fn check(self: &Arc<Self>, id: String) {
        lock(&self.st).health.in_flight.insert(id.clone());
        let core = self.b.core.clone();
        let me = self.clone();
        let sid = id.clone();
        self.b.run(async move { connection::session_ping(sid, core.state::<AppState>()).await }, move |ui, res| {
            let (verdict, label) = {
                let mut st = lock(&me.st);
                st.health.in_flight.remove(&id);
                let failures = st.health.failures.get(&id).copied().unwrap_or(0);
                let Some(s) = st.sessions.iter_mut().find(|s| s.id == id) else { return };
                let v = after_ping(s.status, failures, res.is_ok());
                if let Some(status) = v.set_status {
                    s.status = status;
                }
                let label = s.label.clone();
                st.health.failures.insert(id.clone(), v.failures);
                (v, label)
            };
            if verdict.set_status.is_some() {
                me.push(ui);
            }
            if verdict.announce {
                let m = match &res {
                    Err(AppError::SshTunnel(endpoint)) => msg("session_degraded_ssh_toast", &[&label, endpoint]),
                    _ => msg("session_degraded_toast", &[&label]),
                };
                toasts::push(ui, ToastLevel::Error, m);
            }
            if verdict.reconnect {
                me.reconnect_now(id);
            }
        });
    }

    /// Reconnects unless a reconnect already runs; a session still down afterwards is retried with backoff.
    fn reconnect_now(self: &Arc<Self>, id: String) {
        {
            let mut st = lock(&self.st);
            let connecting = st.sessions.iter().find(|s| s.id == id).map(|s| s.status == Status::Connecting);
            if connecting != Some(false) || st.health.reconnecting.contains(&id) {
                return;
            }
            st.health.reconnecting.insert(id.clone());
        }
        let me = self.clone();
        let sid = id.clone();
        self.reconnect(&id, move |_, ok| {
            let mut st = lock(&me.st);
            record_reconnect(&mut st, &sid, ok, Instant::now());
            // The reconnect's own push ran before this; the timer must follow `lost`.
            sync_health_timer(health_timer_needed(&st));
        });
    }

    // ---- view ---------------------------------------------------------------------------------

    /// Rebuilds the sidebar rows. UI thread only.
    fn push(&self, ui: &AppWindow) {
        let snap = self.nav().map(|n| n.snapshot());
        let active = snap.as_ref().and_then(|n| n.active().map(String::from));
        // The selected row of the focused session: Overview (host page), its database or collection.
        let sel: Option<(Option<String>, Option<String>)> = snap.as_ref().and_then(|n| {
            let a = n.active()?;
            let nav = n.nav(a)?;
            match nav.page()? {
                Page::Host => Some((None, None)),
                Page::Database => Some((nav.selection().map(|(d, _)| d.to_string()), None)),
                Page::Collection => nav.selection().map(|(d, c)| (Some(d.to_string()), c.map(String::from))),
            }
        });
        let mut st = lock(&self.st);
        sync_health_timer(health_timer_needed(&st));
        let rows = build_rows(&st.sessions, &st.query, st.sort);
        let is_active = |index: usize| active.as_deref() == st.sessions.get(index).map(|s| s.id.as_str());
        let ns: Vec<NsRow> = rows
            .iter()
            .map(|r| {
                let s = |i: usize| &st.sessions[i];
                match r {
                    Row::Session { index } => {
                        let x = s(*index);
                        NsRow {
                            kind: 0,
                            session: *index as i32,
                            text: SharedString::from(x.label.as_str()),
                            env: x.req.environment.as_str().into(),
                            color: parse_color(&x.color).unwrap_or_default(),
                            status: x.status.ui(),
                            expanded: !x.collapsed,
                            active: active.as_deref() == Some(x.id.as_str()),
                            ..Default::default()
                        }
                    }
                    Row::Overview { index } => NsRow { kind: 5, session: *index as i32, active: is_active(*index) && sel == Some((None, None)), ..Default::default() },
                    Row::Db { index, db, open } => {
                        let active = is_active(*index) && sel == Some((Some(db.clone()), None));
                        NsRow { kind: 1, session: *index as i32, db: db.as_str().into(), text: db.as_str().into(), expanded: *open, active, ..Default::default() }
                    }
                    Row::Coll { index, db, coll } => {
                        let colls = s(*index).databases.iter().find(|d| &d.name == db).map(|d| d.collections.as_slice()).unwrap_or_default();
                        let empty = st.gridfs_empty.contains(&(s(*index).id.clone(), db.clone(), coll.clone()));
                        let gridfs = detect_gridfs_bucket(colls, coll, empty).is_some();
                        let active = is_active(*index) && sel == Some((Some(db.clone()), Some(coll.clone())));
                        NsRow { kind: 2, session: *index as i32, db: db.as_str().into(), text: coll.as_str().into(), gridfs, active, ..Default::default() }
                    }
                    Row::Error { index } => {
                        let m = s(*index).tree_error.clone().unwrap_or_default();
                        NsRow { kind: 3, session: *index as i32, msg: m, ..Default::default() }
                    }
                    Row::Footer { index, dbs, colls } => {
                        NsRow { kind: 4, session: *index as i32, n1: *dbs as i32, n2: *colls as i32, ..Default::default() }
                    }
                }
            })
            .collect();
        let count = st.sessions.len() as i32;
        st.rows = rows;
        drop(st);
        let g = ui.global::<SessionsUi>();
        g.set_rows(ModelRc::new(VecModel::from(ns)));
        g.set_session_count(count);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req() -> ConnectRequest {
        ConnectRequest {
            conn_id: None,
            label: "x".into(),
            uri: "mongodb://localhost/".into(),
            read_only: false,
            ssh: None,
            environment: String::new(),
            color: String::new(),
            mcp_access: "read".into(),
            proxy: None,
        }
    }

    fn session(status: Status, dbs: &[(&str, &[&str])]) -> Session {
        Session {
            id: "conn:1".into(),
            label: "L".into(),
            color: "#3b82f6".into(),
            status,
            req: req(),
            databases: dbs.iter().map(|(n, c)| DbInfo { name: n.to_string(), collections: c.iter().map(|x| x.to_string()).collect() }).collect(),
            tree_error: None,
            collapsed: false,
            expanded: HashSet::new(),
            connected_at: None,
        }
    }

    #[test]
    fn a_failed_reconnect_of_the_only_session_keeps_the_health_timer() {
        let mut st = State::default();
        st.sessions.push(session(Status::Connecting, &[]));
        assert!(!health_timer_needed(&st), "nothing live, nothing lost");
        record_reconnect(&mut st, "conn:1", false, Instant::now());
        assert!(health_timer_needed(&st), "a lost session awaits its retry");
        record_reconnect(&mut st, "conn:1", true, Instant::now());
        assert!(!health_timer_needed(&st));
    }

    #[test]
    fn collections_follow_the_sort_setting() {
        let mut s = session(Status::Connected, &[("app", &["users", "Accounts", "orders"])]);
        s.expanded.insert("app".into());
        let colls = |mode| -> Vec<String> {
            build_rows(std::slice::from_ref(&s), "", mode).into_iter().filter_map(|r| if let Row::Coll { coll, .. } = r { Some(coll) } else { None }).collect()
        };
        assert_eq!(colls(CollectionSortMode::Default), ["users", "Accounts", "orders"], "server order");
        assert_eq!(colls(CollectionSortMode::Asc), ["Accounts", "orders", "users"]);
        assert_eq!(colls(CollectionSortMode::Desc), ["users", "orders", "Accounts"]);
    }

    #[test]
    fn databases_start_collapsed_and_open_on_demand() {
        let mut s = session(Status::Connected, &[("app", &["users", "orders"]), ("logs", &["events"])]);
        let rows = build_rows(std::slice::from_ref(&s), "", CollectionSortMode::Default);
        assert_eq!(rows.len(), 5, "{rows:?}"); // header, overview, 2 dbs, footer
        assert_eq!(rows[1], Row::Overview { index: 0 });
        assert_eq!(rows[4], Row::Footer { index: 0, dbs: 2, colls: 3 });
        s.expanded.insert("app".into());
        let rows = build_rows(std::slice::from_ref(&s), "", CollectionSortMode::Default);
        assert_eq!(rows[3], Row::Coll { index: 0, db: "app".into(), coll: "users".into() });
    }

    #[test]
    fn a_filter_opens_matching_databases_and_hides_the_rest() {
        let s = session(Status::Connected, &[("app", &["users", "orders"]), ("logs", &["events"])]);
        let rows = build_rows(&[s], "ord", CollectionSortMode::Default);
        assert_eq!(rows[2], Row::Db { index: 0, db: "app".into(), open: true });
        assert_eq!(rows[3], Row::Coll { index: 0, db: "app".into(), coll: "orders".into() });
        assert_eq!(rows.len(), 5);
    }

    #[test]
    fn a_collapsed_or_failed_session_shows_only_its_header() {
        let mut s = session(Status::Error, &[]);
        assert_eq!(build_rows(std::slice::from_ref(&s), "", CollectionSortMode::Default), vec![Row::Session { index: 0 }]);
        s.status = Status::Connected;
        s.collapsed = true;
        assert_eq!(build_rows(&[s], "", CollectionSortMode::Default), vec![Row::Session { index: 0 }]);
    }

    #[test]
    fn colors_parse_from_hex() {
        assert_eq!(parse_color("#ff0080"), Some(slint::Color::from_rgb_u8(255, 0, 128)));
        assert_eq!(parse_color(""), None);
        assert_eq!(parse_color("#fff"), None);
    }
}

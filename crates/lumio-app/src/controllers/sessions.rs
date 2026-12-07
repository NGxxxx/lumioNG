//! Open sessions (port of `legacy/web/src/lib/stores/sessionManager.svelte.ts`, the sidebar part of
//! `NamespacePanel.svelte` / `namespaceTree.svelte.ts`, and the timers of `sessionHealth.svelte.ts`).
//! Several sessions are open at once, each with its own id (`conn:<id>` for a saved connection,
//! `adhoc:<n>` otherwise), colour, environment badge, status and namespace tree. Reconnecting one
//! keeps every tab open; closing one closes only its own tabs.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumio_core::error::AppError;
use lumio_core::services::connection;
use lumio_core::state::AppState;
use lumio_domain::gridfs_bucket::detect_gridfs_bucket;
use lumio_domain::namespaces::{sort_collection_names, CollectionSortMode, DbInfo};
use lumio_domain::nsfilter::filter_namespaces;
use lumio_domain::session::{adhoc_label, adhoc_session_id, alloc_color, saved_session_id};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::collection_tabs::CollectionTabs;
use super::toasts;
use crate::bridge::{lock, Bridge};
use crate::conn_form::ConnectRequest;
use crate::health::{after_ping, backoff, Status, PING_INTERVAL};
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
pub fn build_rows(sessions: &[Session], query: &str) -> Vec<Row> {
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
                for c in sort_collection_names(&d.collections, CollectionSortMode::Default) {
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
    active: Option<String>,
    adhoc_seq: u64,
    query: String,
    rows: Vec<Row>,
    pending_close: Option<String>,
    health: HealthState,
}

/// Completion of a connect: `(window, succeeded)`.
type Done = Box<dyn FnOnce(&AppWindow, bool) + Send>;
type ConnectedHook = Box<dyn Fn(&AppWindow, u32) + Send + Sync>;
/// `(view, session id, db, collection)`: view "overview" (db / collection empty) or "gridfs" (collection = bucket).
type ServerViewHook = Box<dyn Fn(&str, &str, &str, &str) + Send + Sync>;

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
    on_server_view: Mutex<Option<ServerViewHook>>,
}

impl Sessions {
    pub fn new(b: Bridge, tabs: Arc<CollectionTabs>) -> Arc<Sessions> {
        Arc::new(Sessions { b, tabs, st: Mutex::new(State::default()), on_connected: Mutex::new(None), on_server_view: Mutex::new(None) })
    }

    /// Called after every successful connect of a saved connection (stamps "last connected").
    pub fn set_on_connected(&self, f: impl Fn(&AppWindow, u32) + Send + Sync + 'static) {
        *lock(&self.on_connected) = Some(Box::new(f));
    }

    /// Called when a server / admin view is asked for from the sidebar: the "Overview" row, or
    /// "Browse GridFS files" on a bucket's `.files` collection.
    pub fn set_on_server_view(&self, f: impl Fn(&str, &str, &str, &str) + Send + Sync + 'static) {
        *lock(&self.on_server_view) = Some(Box::new(f));
    }

    /// The open session `id`.
    pub fn session_info(&self, id: &str) -> Option<SessionInfo> {
        lock(&self.st).sessions.iter().find(|s| s.id == id).map(SessionInfo::of)
    }

    /// The focused session.
    pub fn active_session(&self) -> Option<SessionInfo> {
        let st = lock(&self.st);
        let id = st.active.as_deref()?;
        st.sessions.iter().find(|s| s.id == id).map(SessionInfo::of)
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

        // Health pings; kept alive by the closure owning it for the app's lifetime.
        let health = slint::Timer::default();
        let me = self.clone();
        health.start(slint::TimerMode::Repeated, PING_INTERVAL, move || me.check_all());
        std::mem::forget(health);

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
                st.active = Some(id);
                Err(meta)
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
                });
                st.active = Some(id.clone());
                Ok(id)
            }
        };
        match opened {
            Ok(id) => {
                self.b.with_ui(|ui| self.push(ui));
                self.perform_connect(id, Box::new(done));
            }
            Err(meta) => {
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
                Ok::<_, AppError>(connection::list_namespaces(sid, false, state).await)
            },
            move |ui, res| {
                let conn_id = {
                    let mut st = lock(&me.st);
                    let Some(s) = st.sessions.iter_mut().find(|s| s.id == id) else { return }; // closed meanwhile
                    match res {
                        Ok(tree) => {
                            s.status = Status::Connected;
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
        lock(&self.st).active = Some(id.to_string());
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
                let id = {
                    let mut st = lock(&self.st);
                    let Some(id) = st.sessions.get(index).map(|s| s.id.clone()) else { return };
                    st.active = Some(id.clone());
                    id
                };
                self.b.with_ui(|ui| self.push(ui));
                if let Some(hook) = lock(&self.on_server_view).as_ref() {
                    hook("overview", &id, "", "");
                }
            }
            Row::Db { index, db, .. } => {
                {
                    let mut st = lock(&self.st);
                    let Some(s) = st.sessions.get_mut(index) else { return };
                    if !s.expanded.remove(&db) {
                        s.expanded.insert(db);
                    }
                    let id = s.id.clone();
                    st.active = Some(id);
                }
                self.b.with_ui(|ui| self.push(ui));
            }
            Row::Coll { index, db, coll } => {
                let target = {
                    let mut st = lock(&self.st);
                    let s = st.sessions.get(index).map(|s| (s.id.clone(), s.color.clone(), s.label.clone()));
                    if let Some((id, _, _)) = &s {
                        st.active = Some(id.clone());
                    }
                    s
                };
                if let Some((id, color, _label)) = target {
                    self.b.with_ui(|ui| self.push(ui));
                    self.tabs.open(id, parse_color(&color), db, coll);
                }
            }
            Row::Error { .. } | Row::Footer { .. } => {}
        }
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

    /// Opens (or shows) the tab of `db.coll` on session `id`.
    pub fn open_collection(self: &Arc<Self>, id: &str, db: String, coll: String) {
        let color = {
            let mut st = lock(&self.st);
            let Some(color) = st.sessions.iter().find(|s| s.id == id).map(|s| s.color.clone()) else { return };
            st.active = Some(id.to_string());
            color
        };
        self.b.with_ui(|ui| self.push(ui));
        self.tabs.open(id.to_string(), parse_color(&color), db, coll);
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
        self.b.run(async move { connection::list_namespaces(sid, false, core.state::<AppState>()).await }, move |ui, res| {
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
        });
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
            "gridfs" => {
                let target = {
                    let st = lock(&self.st);
                    match (&row, st.sessions.get(index)) {
                        (Some(Row::Coll { db, coll, .. }), Some(s)) => {
                            let colls = s.databases.iter().find(|d| &d.name == db).map(|d| d.collections.clone()).unwrap_or_default();
                            detect_gridfs_bucket(&colls, coll, false).map(|b| (s.id.clone(), db.clone(), b))
                        }
                        _ => None,
                    }
                };
                if let (Some((id, db, bucket)), Some(hook)) = (target, lock(&self.on_server_view).as_ref()) {
                    hook("gridfs", &id, &db, &bucket);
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
        self.b.with_ui(|ui| {
            let g = ui.global::<SessionsUi>();
            g.set_confirm_label(target.1.into());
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

    pub fn close_session(self: &Arc<Self>, id: &str) {
        {
            let mut st = lock(&self.st);
            st.sessions.retain(|s| s.id != id);
            st.health.failures.remove(id);
            st.health.lost.remove(id);
            if st.active.as_deref() == Some(id) {
                st.active = st.sessions.last().map(|s| s.id.clone());
            }
        }
        self.tabs.close_session(id);
        self.b.with_ui(|ui| self.push(ui));
        let core = self.b.core.clone();
        let sid = id.to_string();
        self.b.run(async move { connection::disconnect(sid, core.state::<AppState>()).await }, |_, _| {});
    }

    // ---- health -------------------------------------------------------------------------------

    fn forget_lost(&self, id: &str) {
        lock(&self.st).health.lost.remove(id);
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
            st.health.reconnecting.remove(&sid);
            if ok {
                st.health.lost.remove(&sid);
                st.health.failures.remove(&sid);
            } else if st.sessions.iter().any(|s| s.id == sid) {
                let attempts = st.health.lost.get(&sid).map(|(a, _)| *a).unwrap_or(0);
                st.health.lost.insert(sid, (attempts + 1, Instant::now() + backoff(attempts)));
            }
        });
    }

    // ---- view ---------------------------------------------------------------------------------

    /// Rebuilds the sidebar rows. UI thread only.
    fn push(&self, ui: &AppWindow) {
        let mut st = lock(&self.st);
        let rows = build_rows(&st.sessions, &st.query);
        let active = st.active.clone();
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
                    Row::Overview { index } => NsRow { kind: 5, session: *index as i32, ..Default::default() },
                    Row::Db { index, db, open } => {
                        NsRow { kind: 1, session: *index as i32, db: db.as_str().into(), text: db.as_str().into(), expanded: *open, ..Default::default() }
                    }
                    Row::Coll { index, db, coll } => {
                        let colls = s(*index).databases.iter().find(|d| &d.name == db).map(|d| d.collections.as_slice()).unwrap_or_default();
                        let gridfs = detect_gridfs_bucket(colls, coll, false).is_some();
                        NsRow { kind: 2, session: *index as i32, db: db.as_str().into(), text: coll.as_str().into(), gridfs, ..Default::default() }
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
        }
    }

    #[test]
    fn databases_start_collapsed_and_open_on_demand() {
        let mut s = session(Status::Connected, &[("app", &["users", "orders"]), ("logs", &["events"])]);
        let rows = build_rows(std::slice::from_ref(&s), "");
        assert_eq!(rows.len(), 5, "{rows:?}"); // header, overview, 2 dbs, footer
        assert_eq!(rows[1], Row::Overview { index: 0 });
        assert_eq!(rows[4], Row::Footer { index: 0, dbs: 2, colls: 3 });
        s.expanded.insert("app".into());
        let rows = build_rows(std::slice::from_ref(&s), "");
        assert_eq!(rows[3], Row::Coll { index: 0, db: "app".into(), coll: "users".into() });
    }

    #[test]
    fn a_filter_opens_matching_databases_and_hides_the_rest() {
        let s = session(Status::Connected, &[("app", &["users", "orders"]), ("logs", &["events"])]);
        let rows = build_rows(&[s], "ord");
        assert_eq!(rows[2], Row::Db { index: 0, db: "app".into(), open: true });
        assert_eq!(rows[3], Row::Coll { index: 0, db: "app".into(), coll: "orders".into() });
        assert_eq!(rows.len(), 5);
    }

    #[test]
    fn a_collapsed_or_failed_session_shows_only_its_header() {
        let mut s = session(Status::Error, &[]);
        assert_eq!(build_rows(std::slice::from_ref(&s), ""), vec![Row::Session { index: 0 }]);
        s.status = Status::Connected;
        s.collapsed = true;
        assert_eq!(build_rows(&[s], ""), vec![Row::Session { index: 0 }]);
    }

    #[test]
    fn colors_parse_from_hex() {
        assert_eq!(parse_color("#ff0080"), Some(slint::Color::from_rgb_u8(255, 0, 128)));
        assert_eq!(parse_color(""), None);
        assert_eq!(parse_color("#fff"), None);
    }
}

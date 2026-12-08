//! Server / admin tabs: their own strip next to the collection tabs, one tab per session
//! and kind. Showing a server tab covers the collection / Welcome content; showing a collection tab
//! (strip click, sidebar, palette) hides the server tab again (`ServerUi.deactivate`).
//! A 1-second timer drives the Overview polling and the status-bar host text, and closes the tabs
//! of sessions that were closed.

pub mod atlas;
pub mod audit;
pub mod cmdlog;
pub mod compare;
pub mod confirm;
pub mod csfle;
pub mod gridfs;
pub mod host;
pub mod jobs;
pub mod poller;
pub mod tools;
pub mod users;
pub mod watch;
#[cfg(test)]
pub mod ui_tests;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumio_domain::gridfs_bucket::detect_gridfs_bucket;
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::bridge::{lock, Bridge};
use crate::controllers::sessions::{parse_color, Sessions};
use crate::prefs::Prefs;
use crate::{AppWindow, ConnUi, HostUi, ServerTab, ServerUi};

use atlas::Atlas;
use audit::Audit;
use cmdlog::CommandLog;
use compare::Compare;
use confirm::Confirm;
use csfle::Csfle;
use gridfs::{Bucket, Gridfs};
use host::Host;
use jobs::Jobs;
use tools::Tools;
use watch::{Scope, Watch};

static COMPARE_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Host,
    Gridfs { db: String, bucket: String },
    /// A change-stream / profiler recording; empty `db` = whole deployment, empty `coll` = database.
    /// `id`: one document's `_id` (canonical ExtJSON), "" = the whole scope.
    Watch { db: String, coll: String, id: String },
    /// A Compare / sync tab (several may be open).
    Compare { id: u64 },
    /// Data keys and explicit encryption of a session.
    Csfle,
    // App-wide tabs (session ""):
    CommandLog,
    Audit,
    Atlas,
}

impl Kind {
    fn key(&self) -> &'static str {
        match self {
            Kind::Host => "host",
            Kind::Gridfs { .. } => "gridfs",
            Kind::Watch { .. } => "watch",
            Kind::Compare { .. } => "compare",
            Kind::Csfle => "csfle",
            Kind::CommandLog => "cmdlog",
            Kind::Audit => "audit",
            Kind::Atlas => "atlas",
        }
    }

    /// Not tied to a session (never closed with one).
    fn app_wide(&self) -> bool {
        matches!(self, Kind::CommandLog | Kind::Audit | Kind::Atlas)
    }
}

fn bucket_of(t: &Tab) -> Option<Bucket> {
    match &t.kind {
        Kind::Gridfs { db, bucket } => Some(Bucket { session: t.session.clone(), db: db.clone(), bucket: bucket.clone() }),
        _ => None,
    }
}

fn scope_of(t: &Tab) -> Option<Scope> {
    match &t.kind {
        Kind::Watch { db, coll, id } => Some(Scope { session: t.session.clone(), db: db.clone(), coll: coll.clone(), id: id.clone() }),
        _ => None,
    }
}

fn compare_of(t: &Tab) -> Option<u64> {
    match t.kind {
        Kind::Compare { id } => Some(id),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tab {
    kind: Kind,
    session: String,
}

#[derive(Default)]
struct State {
    tabs: Vec<Tab>,
    /// Index into `tabs` of the shown server tab.
    active: Option<usize>,
}

/// The shown tab after closing `closed` while `active` was shown (`remaining` tabs left): like the
/// collection strip, the right neighbour, else the left one, else none (back to the collection tabs).
pub fn active_after_close(active: Option<usize>, closed: usize, remaining: usize) -> Option<usize> {
    use std::cmp::Ordering::*;
    let a = active?;
    match closed.cmp(&a) {
        Less => Some(a - 1),
        Greater => Some(a),
        Equal if remaining == 0 => None,
        Equal => Some(closed.min(remaining - 1)),
    }
}

/// The first GridFS bucket among `colls` (`<bucket>.files` with its `.chunks`).
pub fn first_bucket(colls: &[String]) -> Option<String> {
    colls.iter().find_map(|c| detect_gridfs_bucket(colls, c, false))
}

pub struct ServerTabs {
    b: Bridge,
    sessions: Arc<Sessions>,
    pub host: Arc<Host>,
    pub gridfs: Arc<Gridfs>,
    pub watch: Arc<Watch>,
    pub compare: Arc<Compare>,
    pub confirm: Arc<Confirm>,
    pub jobs: Arc<Jobs>,
    pub cmdlog: Arc<CommandLog>,
    pub tools: Arc<Tools>,
    pub audit: Arc<Audit>,
    pub atlas: Arc<Atlas>,
    pub csfle: Arc<Csfle>,
    st: Mutex<State>,
}

impl ServerTabs {
    pub fn new(b: Bridge, sessions: Arc<Sessions>, prefs: Arc<Prefs>) -> Arc<ServerTabs> {
        let confirm = Confirm::new();
        let jobs = Jobs::new(b.clone());
        let cmdlog = CommandLog::new(b.clone(), sessions.clone(), prefs.clone(), confirm.clone());
        let host = Host::new(b.clone(), sessions.clone(), prefs.clone(), confirm.clone());
        let gridfs = Gridfs::new(b.clone(), jobs.clone());
        let watch = Watch::new(b.clone(), confirm.clone());
        let compare = Compare::new(b.clone(), sessions.clone(), confirm.clone(), jobs.clone());
        let tools = Tools::new(b.clone(), sessions.clone(), prefs.clone(), confirm.clone());
        let audit = Audit::new(b.clone(), prefs.clone(), confirm.clone());
        let atlas = Atlas::new(b.clone(), prefs);
        let csfle = Csfle::new(b.clone(), sessions.clone(), confirm.clone());
        // The command log records what these screens run.
        let log = cmdlog.clone();
        watch.set_log(move |s, cmd, ms| log.record(s, cmd, ms));
        let log = cmdlog.clone();
        host.users.set_log(move |s, cmd, ms| log.record(s, cmd, ms));
        Arc::new(ServerTabs { b, sessions, host, gridfs, watch, compare, confirm, jobs, cmdlog, tools, audit, atlas, csfle, st: Mutex::new(State::default()) })
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        self.confirm.wire(ui);
        self.host.wire(ui);
        self.gridfs.wire(ui);
        self.watch.wire(ui);
        self.compare.wire(ui);
        self.jobs.wire(ui);
        self.cmdlog.wire(ui);
        self.tools.wire(ui);
        self.audit.wire(ui);
        self.atlas.wire(ui);
        self.csfle.wire(ui);
        let g = ui.global::<ServerUi>();
        let me = self.clone();
        g.on_select(move |i| me.select(i.max(0) as usize));
        let me = self.clone();
        g.on_close(move |i| me.close(i.max(0) as usize));
        let me = self.clone();
        g.on_deactivate(move || me.deactivate());
        let me = self.clone();
        g.on_command(move |c| me.command(c.as_str()));
        let me = self.clone();
        self.sessions.set_on_server_view(move |view, id, db, coll| match view {
            "gridfs" => me.open(Kind::Gridfs { db: db.to_string(), bucket: coll.to_string() }, id),
            "watch" => me.open_watch(id, db, coll, "changes"),
            "watch-queries" => me.open_watch(id, db, coll, "queries"),
            "compare" => me.open_compare(id, db, coll),
            _ => me.open(Kind::Host, id),
        });

        let timer = slint::Timer::default();
        let me = self.clone();
        timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || me.tick());
        std::mem::forget(timer); // lives as long as the app
        self.push(ui);
    }

    /// Shows the `kind` tab of `session`, opening it if needed. UI thread only.
    pub fn open(self: &Arc<Self>, kind: Kind, session: &str) {
        {
            let mut st = lock(&self.st);
            let i = match st.tabs.iter().position(|t| t.kind == kind && t.session == session) {
                Some(i) => i,
                None => {
                    st.tabs.push(Tab { kind: kind.clone(), session: session.to_string() });
                    st.tabs.len() - 1
                }
            };
            st.active = Some(i);
        }
        let tab = Tab { kind, session: session.to_string() };
        match &tab.kind {
            Kind::Host => self.host.open(session),
            Kind::Gridfs { .. } => self.gridfs.open(bucket_of(&tab).expect("gridfs tab")),
            Kind::Watch { .. } => {} // opened by `open_watch` with its mode
            Kind::Csfle => self.csfle.open(session),
            Kind::Compare { .. } | Kind::CommandLog | Kind::Audit | Kind::Atlas => {}
        }
        self.refresh();
    }

    /// Shows the Watch tab of `db.coll` (either may be empty) in `mode` ("changes" | "queries").
    pub fn open_watch(self: &Arc<Self>, session: &str, db: &str, coll: &str, mode: &'static str) {
        self.open_watch_doc(session, db, coll, "", mode);
    }

    /// Shows the Watch tab of one document (`id`: its `_id` as canonical ExtJSON; "" = the whole
    /// collection) — the grid row menu's "Watch changes to this document".
    pub fn open_watch_doc(self: &Arc<Self>, session: &str, db: &str, coll: &str, id: &str, mode: &'static str) {
        let coll = if db.is_empty() { "" } else { coll };
        let id = if coll.is_empty() { "" } else { id };
        self.watch.open(Scope { session: session.into(), db: db.into(), coll: coll.into(), id: id.into() }, mode);
        self.open(Kind::Watch { db: db.into(), coll: coll.into(), id: id.into() }, session);
    }

    /// Opens a new Compare tab with `db.coll` of `session` as the source.
    pub fn open_compare(self: &Arc<Self>, session: &str, db: &str, coll: &str) {
        let id = COMPARE_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
        self.compare.open(id, compare::Side { session: session.into(), db: db.into(), coll: coll.into() });
        self.open(Kind::Compare { id }, session);
    }

    /// A menu-bar / palette entry: the screen for the focused session.
    pub fn command(self: &Arc<Self>, cmd: &str) {
        // App-wide screens first: they need no session.
        match cmd {
            "cmdlog" => return self.open(Kind::CommandLog, ""),
            "audit" => return self.open(Kind::Audit, ""),
            "atlas" => return self.open(Kind::Atlas, ""),
            "mcp" => return self.tools.open_mcp(),
            "toggle-mcp" => return self.tools.toggle_mcp(),
            "diagnostics" => return self.tools.export_diagnostics(),
            _ => {}
        }
        let Some(s) = self.sessions.active_session() else {
            // Nothing to show it for: offer to connect.
            self.b.with_ui(|ui| ui.global::<ConnUi>().set_manager_open(true));
            return;
        };
        match cmd {
            "host" | "users" | "roles" | "ops" | "topology" => {
                self.open(Kind::Host, &s.id);
                if cmd != "host" {
                    self.b.with_ui(|ui| ui.global::<HostUi>().invoke_set_section(cmd.into()));
                }
            }
            "gridfs" => {
                let ns = self.sessions.palette_namespaces();
                let mut dbs: Vec<(String, Vec<String>)> = Vec::new();
                for (sid, _, db, coll) in ns.into_iter().filter(|n| n.0 == s.id) {
                    let _ = sid;
                    match dbs.iter_mut().find(|(d, _)| *d == db) {
                        Some((_, c)) => c.push(coll),
                        None => dbs.push((db, vec![coll])),
                    }
                }
                match dbs.iter().find_map(|(db, colls)| first_bucket(colls).map(|b| (db.clone(), b))) {
                    Some((db, bucket)) => self.open(Kind::Gridfs { db, bucket }, &s.id),
                    None => self.b.with_ui(|ui| crate::controllers::toasts::push(ui, crate::ToastLevel::Info, crate::msg::msg("gridfs_none_found", &[]))),
                }
            }
            "watch" => self.open_watch(&s.id, "", "", "changes"),
            "compare" => self.open_compare(&s.id, "", ""),
            "csfle" => self.open(Kind::Csfle, &s.id),
            _ => {}
        }
    }

    fn select(self: &Arc<Self>, i: usize) {
        {
            let mut st = lock(&self.st);
            if i >= st.tabs.len() {
                return;
            }
            st.active = Some(i);
        }
        self.refresh();
    }

    fn close(self: &Arc<Self>, i: usize) {
        let closed = {
            let mut st = lock(&self.st);
            if i >= st.tabs.len() {
                return;
            }
            let t = st.tabs.remove(i);
            st.active = active_after_close(st.active, i, st.tabs.len());
            t
        };
        match &closed.kind {
            Kind::Host => self.host.close(&closed.session),
            Kind::Gridfs { .. } => self.gridfs.close(&bucket_of(&closed).expect("gridfs tab")),
            Kind::Watch { .. } => self.watch.close(&scope_of(&closed).expect("watch tab")),
            Kind::Compare { id } => self.compare.close(*id),
            Kind::Csfle => self.csfle.close(&closed.session),
            Kind::CommandLog | Kind::Audit | Kind::Atlas => {}
        }
        self.refresh();
    }

    fn deactivate(self: &Arc<Self>) {
        let changed = lock(&self.st).active.take().is_some();
        if changed {
            self.refresh();
        }
    }

    /// Tells the kind controllers what is on screen, then pushes the window.
    fn refresh(self: &Arc<Self>) {
        let shown = {
            let st = lock(&self.st);
            st.active.and_then(|i| st.tabs.get(i)).cloned()
        };
        self.gridfs.show(shown.as_ref().and_then(bucket_of));
        self.watch.show(shown.as_ref().and_then(scope_of));
        self.compare.show(shown.as_ref().and_then(compare_of));
        self.csfle.show(shown.as_ref().filter(|t| t.kind == Kind::Csfle).map(|t| t.session.clone()));
        let kind = shown.as_ref().map(|t| t.kind.clone());
        self.cmdlog.show(kind == Some(Kind::CommandLog));
        match kind {
            Some(Kind::Audit) => self.audit.show(),
            Some(Kind::Atlas) => self.atlas.show(),
            _ => {}
        }
        self.host.show(shown.filter(|t| t.kind == Kind::Host).map(|t| t.session));
        self.b.with_ui(|ui| self.push(ui));
    }

    fn tick(self: &Arc<Self>) {
        // Tabs of closed sessions go away with their session.
        let gone: Vec<usize> = {
            let st = lock(&self.st);
            st.tabs
                .iter()
                .enumerate()
                .filter(|(_, t)| !t.kind.app_wide() && self.sessions.session_info(&t.session).is_none())
                .map(|(i, _)| i)
                .collect()
        };
        if !gone.is_empty() {
            for i in gone.into_iter().rev() {
                self.close(i);
            }
        }
        let now = Instant::now();
        self.host.tick(now);
        self.jobs.tick(now);
        self.tools.tick(now);
    }

    fn title(&self, t: &Tab) -> String {
        let label = self.sessions.session_info(&t.session).map(|i| i.label).unwrap_or_default();
        match &t.kind {
            Kind::Host | Kind::Csfle | Kind::CommandLog | Kind::Audit | Kind::Atlas => label,
            Kind::Gridfs { db, bucket } => format!("{label} · {db}.{bucket}"),
            Kind::Watch { db, coll, id } => {
                let live = if self.watch.is_live(&scope_of(t).expect("watch tab")) { "● " } else { "" };
                match (db.as_str(), coll.as_str(), id.as_str()) {
                    ("", _, _) => format!("{live}{label}"),
                    (db, "", _) => format!("{live}{label} · {db}"),
                    (db, coll, "") => format!("{live}{label} · {db}.{coll}"),
                    (db, coll, id) => format!("{live}{label} · {db}.{coll} · _id {id}"),
                }
            }
            Kind::Compare { id } => {
                let coll = self.compare.coll_of(*id);
                if coll.is_empty() {
                    label
                } else {
                    format!("{label} · {coll}")
                }
            }
        }
    }

    fn push(&self, ui: &AppWindow) {
        let (tabs, active) = {
            let st = lock(&self.st);
            (st.tabs.clone(), st.active)
        };
        let items: Vec<ServerTab> = tabs
            .iter()
            .map(|t| ServerTab {
                kind: t.kind.key().into(),
                title: self.title(t).into(),
                color: self.sessions.session_info(&t.session).and_then(|i| parse_color(&i.color)).unwrap_or_default(),
            })
            .collect();
        let g = ui.global::<ServerUi>();
        g.set_tabs(ModelRc::new(VecModel::from(items)));
        g.set_active(active.map_or(-1, |i| i as i32));
        let kind = active.and_then(|i| tabs.get(i)).map(|t| t.kind.key()).unwrap_or("");
        g.set_kind(kind.into());
        match kind {
            "host" => self.host.push(ui),
            "gridfs" => self.gridfs.push(ui),
            "watch" => self.watch.push(ui),
            "compare" => self.compare.push(ui),
            "csfle" => self.csfle.push(ui),
            "cmdlog" => self.cmdlog.push(ui),
            "audit" => self.audit.push(ui),
            "atlas" => self.atlas.push(ui),
            _ => {}
        }
        self.tools.push(ui);
        self.jobs.push(ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_the_shown_tab_shows_a_neighbour_or_none() {
        assert_eq!(active_after_close(Some(1), 1, 2), Some(1), "right neighbour moved into its place");
        assert_eq!(active_after_close(Some(2), 2, 2), Some(1), "was last: left neighbour");
        assert_eq!(active_after_close(Some(0), 0, 0), None, "none left: the collection tabs show");
        assert_eq!(active_after_close(Some(2), 0, 2), Some(1));
        assert_eq!(active_after_close(Some(0), 1, 1), Some(0));
        assert_eq!(active_after_close(None, 0, 1), None);
    }

    #[test]
    fn the_first_gridfs_bucket_needs_its_chunks() {
        let c = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(first_bucket(&c(&["a", "fs.files", "fs.chunks"])), Some("fs".into()));
        assert_eq!(first_bucket(&c(&["fs.files"])), None);
    }
}

//! Navigation controller: owns [`NavState`] (0.6.0 `sessionManager` zone + work tabs, per-session
//! `navigation`) and, after every transition, tells each controller what is on screen (`apply`) and
//! pushes the strip (`NavUi`). Controllers reach it through a weak link set by [`Nav::set_links`].

use std::sync::{Arc, Mutex, OnceLock};

use slint::{ComponentHandle, ModelRc, VecModel};

use super::collection_tabs::{CollectionTabs, DataTarget};
use super::docs::{Ddl, Docs};
use super::nav::{destination_label, work_title, CollectionView, DocMode, HostSection, NavState, Page, WorkId, WorkKind, WorkTab, Zone};
use super::query::QueryTabs;
use super::server::gridfs::Bucket;
use super::server::watch::Scope;
use super::server::ServerTabs;
use super::sessions::{parse_color, Sessions};
use crate::bridge::{lock, Bridge};
use crate::{AppWindow, NavUi, Theme, WorkTabItem};

pub type NavSnapshot = NavState;

pub struct NavLinks {
    pub tabs: Arc<CollectionTabs>,
    pub query: Arc<QueryTabs>,
    pub server: Arc<ServerTabs>,
    pub docs: Arc<Docs>,
}

pub struct Nav {
    b: Bridge,
    sessions: Arc<Sessions>,
    st: Mutex<NavState>,
    links: OnceLock<NavLinks>,
}

/// The Watch scope of a work tab (empty strings for "all", as `Watch` keys its tabs).
pub fn watch_scope(t: &WorkTab) -> Option<Scope> {
    match &t.kind {
        WorkKind::Watch { db, coll, id_text } => {
            let db = db.clone().unwrap_or_default();
            let coll = if db.is_empty() { String::new() } else { coll.clone().unwrap_or_default() };
            let id = if coll.is_empty() { String::new() } else { id_text.clone().unwrap_or_default() };
            Some(Scope { session: t.session.clone(), db, coll, id })
        }
        _ => None,
    }
}

/// `Host` keys its sections as the old Host tab did.
pub fn host_key(s: HostSection) -> &'static str {
    match s {
        HostSection::Info => "overview",
        HostSection::CurrentOps => "ops",
        HostSection::Topology => "topology",
        HostSection::Users => "users",
        HostSection::Roles => "roles",
    }
}

fn kind_key(k: &WorkKind) -> &'static str {
    match k {
        WorkKind::Query { .. } => "query",
        WorkKind::Document { .. } => "document",
        WorkKind::Watch { .. } => "watch",
        WorkKind::Compare { .. } => "compare",
    }
}

fn page_key(p: Option<Page>) -> &'static str {
    match p {
        None => "",
        Some(Page::Host) => "host",
        Some(Page::Database) => "database",
        Some(Page::Collection) => "collection",
    }
}

impl Nav {
    /// The collection tabs, for the debug dev hook's grid steps.
    #[cfg(debug_assertions)]
    pub(crate) fn dev_tabs(&self) -> Option<Arc<CollectionTabs>> {
        self.links.get().map(|l| l.tabs.clone())
    }

    pub fn new(b: Bridge, sessions: Arc<Sessions>) -> Arc<Nav> {
        Arc::new(Nav { b, sessions, st: Mutex::new(NavState::default()), links: OnceLock::new() })
    }

    pub fn set_links(self: &Arc<Self>, l: NavLinks) {
        let me = Arc::downgrade(self);
        l.tabs.set_nav(me.clone());
        l.query.set_nav(me.clone());
        l.server.set_nav(me.clone());
        l.docs.set_nav(me.clone());
        self.sessions.set_nav(me);
        let _ = self.links.set(l);
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<NavUi>();
        let me = self.clone();
        g.on_show_destination(move || me.show_destination());
        let me = self.clone();
        g.on_activate_work(move |id| me.activate_work(id.max(0) as WorkId));
        let me = self.clone();
        g.on_close_work(move |id| me.close_work(id.max(0) as WorkId));
        let me = self.clone();
        g.on_new_query(move || me.new_query());
        let me = self.clone();
        g.on_set_collection_view(move |v| {
            if let Some(v) = CollectionView::parse(&v) {
                me.show_collection_view(v);
            }
        });
        let me = self.clone();
        g.on_set_host_section(move |s| {
            if let Some(s) = HostSection::parse(&s) {
                me.set_host_section(s);
            }
        });
        let snap = lock(&self.st).clone();
        self.push(ui, &snap);
    }

    // ── sessions ──────────────────────────────────────────────────────────────────────────────

    pub fn session_opened(self: &Arc<Self>, id: &str, existing: bool) {
        {
            let mut st = lock(&self.st);
            if existing {
                st.focus_existing(id);
            } else {
                st.add_session(id);
            }
        }
        self.apply();
    }

    pub fn session_connected(self: &Arc<Self>, id: &str) {
        lock(&self.st).connected(id);
        self.apply();
    }

    /// The session's work tabs are released (query editors, watch streams, compare state).
    pub fn session_closed(self: &Arc<Self>, id: &str) {
        let removed = lock(&self.st).close_session(id);
        self.dispose(removed);
        if let Some(l) = self.links.get() {
            l.server.forget_session(id);
        }
        self.apply();
    }

    pub fn active_session_id(&self) -> Option<String> {
        lock(&self.st).active().map(String::from)
    }

    /// The session the strip shows for work tab `id`; a shown Query tab follows the focused session.
    pub fn work_session(&self, id: WorkId) -> Option<String> {
        lock(&self.st).work().iter().find(|t| t.id == id).map(|t| t.session.clone())
    }

    /// 0.6.0 `dbForSession(tab.sessionId)`: the selected database of the session work tab `id` shows.
    pub fn work_db(&self, id: WorkId) -> Option<String> {
        let st = lock(&self.st);
        let t = st.work().iter().find(|t| t.id == id)?;
        st.db_for_session(&t.session)
    }

    pub fn focus_session(self: &Arc<Self>, id: &str) {
        lock(&self.st).focus_session(id);
        self.apply();
    }

    // ── destination ───────────────────────────────────────────────────────────────────────────

    fn with_session(self: &Arc<Self>, s: &str, f: impl FnOnce(&mut NavState)) {
        {
            let mut st = lock(&self.st);
            if st.nav(s).is_none() {
                return;
            }
            st.focus_session(s);
            f(&mut st);
            st.show_destination();
        }
        self.apply();
    }

    pub fn select_host(self: &Arc<Self>, s: &str) {
        self.with_session(s, |st| {
            if let Some(n) = st.nav_mut(s) {
                n.select_host();
            }
        });
    }

    pub fn select_database(self: &Arc<Self>, s: &str, db: &str) {
        self.with_session(s, |st| {
            if let Some(n) = st.nav_mut(s) {
                n.select_database(db);
            }
        });
    }

    /// Focus + select + show the destination (NamespacePanel `onselect`).
    pub fn select_collection(self: &Arc<Self>, s: &str, db: &str, coll: &str) {
        self.with_session(s, |st| {
            if let Some(n) = st.nav_mut(s) {
                n.select_collection(db, coll);
            }
        });
    }

    /// Workspace restore (0.6.0 `s.nav.selectCollection` / `selectDatabase`): selects on `s` without
    /// focusing it or changing what is shown.
    pub fn restore_selection(self: &Arc<Self>, s: &str, db: &str, coll: Option<&str>) {
        {
            let mut st = lock(&self.st);
            let Some(n) = st.nav_mut(s) else { return };
            match coll {
                Some(c) => n.select_collection(db, c),
                None => n.select_database(db),
            }
        }
        self.apply();
    }

    /// Workspace restore: shows `s`'s destination. The destination shows first so focusing cannot
    /// re-bind a shown Query tab of another session.
    pub fn focus_destination(self: &Arc<Self>, s: &str) {
        {
            let mut st = lock(&self.st);
            if st.nav(s).is_none() {
                return;
            }
            st.show_destination();
            st.focus_session(s);
        }
        self.apply();
    }

    /// Selects `db.coll` straight into view `v` in one transition (the Data view never mounts on the way).
    pub fn select_collection_view(self: &Arc<Self>, s: &str, db: &str, coll: &str, v: CollectionView) {
        self.with_session(s, |st| {
            if let Some(n) = st.nav_mut(s) {
                n.select_collection(db, coll);
                n.set_collection_view(v);
            }
        });
    }

    /// 0.6.0 `pendingFilter`: the filter is taken when the Data view of `db.coll` shows.
    pub fn open_filter(self: &Arc<Self>, s: &str, db: &str, coll: &str, filter: String) {
        if let Some(l) = self.links.get() {
            l.tabs.set_pending_filter(s, db, coll, filter);
        }
        self.select_collection(s, db, coll);
    }

    pub fn show_collection_view(self: &Arc<Self>, v: CollectionView) {
        {
            let mut st = lock(&self.st);
            let Some(a) = st.active().map(String::from) else { return };
            if let Some(n) = st.nav_mut(&a) {
                n.set_collection_view(v);
            }
            st.show_destination();
        }
        self.apply();
    }

    pub fn set_host_section(self: &Arc<Self>, sec: HostSection) {
        {
            let mut st = lock(&self.st);
            let Some(a) = st.active().map(String::from) else { return };
            if let Some(n) = st.nav_mut(&a) {
                n.set_host_section(sec);
            }
        }
        self.apply();
    }

    pub fn show_destination(self: &Arc<Self>) {
        {
            let mut st = lock(&self.st);
            if st.active().is_none() {
                return;
            }
            st.show_destination();
        }
        self.apply();
    }

    /// File › Refresh (0.6.0 `doRefresh`): the selected collection's next view is a fresh one (typed
    /// filter, page, drawer reset).
    pub fn bump_shown_collection(self: &Arc<Self>) {
        {
            let mut st = lock(&self.st);
            let Some(a) = st.active().map(String::from) else { return };
            if let Some(n) = st.nav_mut(&a) {
                if let Some((db, Some(coll))) = n.selection().map(|(d, c)| (d.to_string(), c.map(String::from))) {
                    n.bump_collection(&db, &coll);
                }
            }
        }
        self.apply();
    }

    /// A document of `db.coll` was saved: its next view is a fresh one (0.6.0 `bumpCollection`).
    pub fn bump_collection(self: &Arc<Self>, s: &str, db: &str, coll: &str) {
        if let Some(n) = lock(&self.st).nav_mut(s) {
            n.bump_collection(db, coll);
        }
        self.apply();
    }

    // ── work tabs ─────────────────────────────────────────────────────────────────────────────

    /// "+" / File › New aggregate query: an empty aggregate on the focused session.
    pub fn new_query(self: &Arc<Self>) {
        if self.active_session_id().is_none() {
            self.b.with_ui(|ui| ui.global::<crate::ConnUi>().set_manager_open(true));
            return;
        }
        self.open_query(None, None, &lumio_domain::query_statement::aggregate_template(""), None);
    }

    /// A Query tab on `s` (else the focused session). Its database: `db`, else the session's selected
    /// database, else its first user database.
    pub fn open_query(self: &Arc<Self>, s: Option<&str>, db: Option<&str>, statement: &str, saved_id: Option<u32>) -> Option<WorkId> {
        let l = self.links.get()?;
        let (id, seq, session, sel_db) = {
            let mut st = lock(&self.st);
            let id = st.open_query(s, saved_id)?;
            let t = st.work().iter().find(|t| t.id == id)?.clone();
            let WorkKind::Query { seq, .. } = t.kind else { return None };
            let sel_db = st.db_for_session(&t.session);
            (id, seq, t.session, sel_db)
        };
        let db = db.filter(|d| !d.is_empty()).map(String::from).or(sel_db).unwrap_or_else(|| l.query.default_db(&session));
        l.query.open(id, seq, &session, &db, statement, saved_id);
        self.apply();
        Some(id)
    }

    /// The query tab `id` was saved as library entry `saved_id`.
    pub fn associate_query(self: &Arc<Self>, id: WorkId, saved_id: u32) {
        lock(&self.st).associate_query(id, saved_id);
        self.refresh_strip();
    }

    /// A document tab on `s` (else the focused session): Insert with `None` = a new document, Insert
    /// with a document = its duplicate, Edit = that document (an open Edit of the same `_id` on the
    /// session is shown instead, 0.6.0 `openDocument`).
    pub fn open_document(self: &Arc<Self>, s: Option<&str>, db: &str, coll: &str, mode: DocMode, doc: Option<lumio_domain::doc::Doc>) -> Option<WorkId> {
        let l = self.links.get()?;
        let id_text = match (mode, &doc) {
            (DocMode::Edit, Some(d)) => lumio_domain::docid::id_json(d),
            (DocMode::Edit, None) => return None,
            _ => None,
        };
        let (id, created, session) = {
            let mut st = lock(&self.st);
            let (id, created) = st.open_document(s, db, coll, mode, id_text)?;
            let session = st.work().iter().find(|t| t.id == id)?.session.clone();
            (id, created, session)
        };
        if created {
            match doc {
                Some(d) if mode == DocMode::Edit => l.docs.open_edit(id, &session, db, coll, d),
                Some(d) => l.docs.open_duplicate(id, &session, db, coll, &d),
                None => l.docs.open_insert(id, &session, db, coll),
            }
        }
        self.apply();
        Some(id)
    }

    pub fn open_watch(self: &Arc<Self>, s: Option<&str>, db: Option<String>, coll: Option<String>, id_text: Option<String>, mode: &'static str) {
        let Some(l) = self.links.get() else { return };
        let norm = |v: Option<String>| v.filter(|x| !x.is_empty());
        let (db, coll, id_text) = (norm(db), norm(coll), norm(id_text));
        let (db, coll, id_text) = match (db, coll) {
            (None, _) => (None, None, None),
            (Some(d), None) => (Some(d), None, None),
            (Some(d), Some(c)) => (Some(d), Some(c), id_text),
        };
        let scope = {
            let mut st = lock(&self.st);
            let Some((id, _)) = st.open_watch(s, db, coll, id_text) else { return };
            st.work().iter().find(|t| t.id == id).and_then(watch_scope)
        };
        if let Some(scope) = scope {
            l.server.watch.open(scope, mode);
        }
        self.apply();
    }

    pub fn open_compare(self: &Arc<Self>, s: Option<&str>, db: &str, coll: &str) {
        let Some(l) = self.links.get() else { return };
        let opened = {
            let mut st = lock(&self.st);
            st.open_compare(s, db, coll).and_then(|id| st.work().iter().find(|t| t.id == id).map(|t| (id, t.session.clone())))
        };
        let Some((id, session)) = opened else { return };
        l.server.compare.open(id, super::server::compare::Side { session, db: db.into(), coll: coll.into() });
        self.apply();
    }

    pub fn activate_work(self: &Arc<Self>, id: WorkId) {
        lock(&self.st).activate_work(id);
        self.apply();
    }

    pub fn close_work(self: &Arc<Self>, id: WorkId) {
        let removed = lock(&self.st).close_work(id);
        self.dispose(removed.into_iter().collect());
        self.apply();
    }

    pub fn cycle_work(self: &Arc<Self>, dir: i32) {
        lock(&self.st).cycle_work(dir);
        self.apply();
    }

    /// A drop / rename finished: tabs and selections that pointed at it follow.
    pub fn ddl(self: &Arc<Self>, e: Ddl) {
        let removed = {
            let mut st = lock(&self.st);
            match &e {
                Ddl::DroppedCollection { session, db, coll } => st.close_for_collection(session, db, coll),
                Ddl::DroppedDatabase { session, db } => st.close_for_database(session, db),
                Ddl::Renamed { session, db, old, new } => {
                    st.rename_collection(session, db, old, new);
                    Vec::new()
                }
            }
        };
        // Open forms on a renamed collection save to its new name.
        if let (Ddl::Renamed { session, db, old, new }, Some(l)) = (&e, self.links.get()) {
            l.docs.rename_forms(session, db, old, new);
        }
        self.dispose(removed);
        self.apply();
    }

    /// A clone for commands, workspace and the status bar.
    pub fn snapshot(&self) -> NavSnapshot {
        lock(&self.st).clone()
    }

    fn dispose(&self, removed: Vec<WorkTab>) {
        let Some(l) = self.links.get() else { return };
        for t in removed {
            match &t.kind {
                WorkKind::Query { .. } => l.query.close_id(t.id),
                WorkKind::Watch { .. } => {
                    if let Some(s) = watch_scope(&t) {
                        l.server.watch.close(&s);
                    }
                }
                WorkKind::Compare { .. } => l.server.compare.close(t.id),
                WorkKind::Document { .. } => l.docs.close_form(t.id),
            }
        }
    }

    /// The GridFS bucket the data view of `db.coll` shows instead of documents (AppShell rule).
    fn gridfs_of(&self, s: &str, db: &str, coll: &str) -> Option<Bucket> {
        let bucket = self.sessions.gridfs_bucket(s, db, coll)?;
        Some(Bucket { session: s.into(), db: db.into(), bucket })
    }

    /// What is on screen → each controller, then the strip.
    fn apply(self: &Arc<Self>) {
        let snap = lock(&self.st).clone();
        if let Some(l) = self.links.get() {
            let active = snap.active().map(String::from);
            let sel = active.as_deref().and_then(|a| snap.nav(a)).and_then(|n| n.selection().map(|(d, c)| (d.to_string(), c.map(String::from))));
            let on_dest = snap.on_destination();
            let page = if on_dest { snap.page() } else { None };
            let view = active.as_deref().and_then(|a| snap.nav(a)).map(|n| n.collection_view()).unwrap_or(CollectionView::Data);
            let coll_target = match (&active, &sel, page) {
                (Some(a), Some((db, Some(coll))), Some(Page::Collection)) => Some((a.clone(), db.clone(), coll.clone())),
                _ => None,
            };
            let gridfs = coll_target.as_ref().filter(|_| view == CollectionView::Data).and_then(|(s, d, c)| self.gridfs_of(s, d, c));
            let data = coll_target.as_ref().filter(|_| view == CollectionView::Data && gridfs.is_none()).map(|(s, db, coll)| DataTarget {
                session: s.clone(),
                db: db.clone(),
                coll: coll.clone(),
                version: snap.nav(s).map_or(0, |n| n.collection_version(db, coll)),
            });
            let shown = snap.shown_work().cloned();
            let query = shown.as_ref().filter(|t| matches!(t.kind, WorkKind::Query { .. })).map(|t| t.id);
            let watch = shown.as_ref().and_then(watch_scope);
            let compare = shown.as_ref().filter(|t| matches!(t.kind, WorkKind::Compare { .. })).map(|t| t.id);
            let document = shown.as_ref().filter(|t| matches!(t.kind, WorkKind::Document { .. })).map(|t| t.id);
            let host = match (&active, page) {
                (Some(a), Some(Page::Host)) => Some((a.clone(), host_key(snap.nav(a).map_or(HostSection::Info, |n| n.host_section())))),
                _ => None,
            };
            let admin = coll_target.as_ref().filter(|_| view != CollectionView::Data).map(|(s, d, c)| (s.clone(), d.clone(), c.clone(), view.key()));
            let database = match (&active, &sel, page) {
                (Some(a), Some((db, _)), Some(Page::Database)) => Some((a.clone(), db.clone())),
                _ => None,
            };
            l.tabs.show(data);
            l.query.show(query);
            l.server.show(host, gridfs.clone(), watch, compare);
            l.docs.show_admin(admin);
            l.docs.show_database(database);
            l.docs.show_form(document);
            self.b.with_ui(|ui| ui.global::<NavUi>().set_gridfs(gridfs.is_some()));
        }
        self.b.with_ui(|ui| self.push(ui, &snap));
        self.sessions.refresh_rows();
    }

    /// Re-pushes the strip (titles, recording dots) without changing what is shown.
    pub fn refresh_strip(&self) {
        let snap = lock(&self.st).clone();
        self.b.with_ui(|ui| self.push(ui, &snap));
    }

    fn push(&self, ui: &AppWindow, snap: &NavState) {
        let g = ui.global::<NavUi>();
        let active = snap.active();
        let info = active.and_then(|a| self.sessions.session_info(a));
        let label = info.as_ref().map(|i| i.label.clone()).unwrap_or_default();
        let page = snap.page();
        let nav = active.and_then(|a| snap.nav(a));
        g.set_page(page_key(page).into());
        g.set_dest_label(page.map(|p| destination_label(p, nav.and_then(|n| n.selection()), &label)).unwrap_or_default().into());
        g.set_on_destination(snap.on_destination() && page.is_some());
        g.set_collection_view(nav.map_or(CollectionView::Data, |n| n.collection_view()).key().into());
        g.set_host_section(nav.map_or(HostSection::Info, |n| n.host_section()).key().into());
        g.set_prod(info.as_ref().is_some_and(|i| i.environment == "prod"));
        g.set_has_sessions(active.is_some());
        let theme = ui.global::<Theme>();
        let links = self.links.get();
        let items: Vec<WorkTabItem> = snap
            .work()
            .iter()
            .map(|t| {
                let s = self.sessions.session_info(&t.session);
                let saved = match t.kind {
                    WorkKind::Query { saved_id: Some(id), .. } => links.and_then(|l| l.query.saved_name(id)),
                    _ => None,
                };
                let dot = match &s {
                    Some(i) if i.environment == "prod" => theme.get_error(),
                    Some(i) => parse_color(&i.color).unwrap_or_else(|| theme.get_muted()),
                    None => theme.get_muted(),
                };
                let recording = links.zip(watch_scope(t)).is_some_and(|(l, sc)| l.server.watch.is_live(&sc));
                WorkTabItem {
                    id: t.id.min(i32::MAX as u64) as i32,
                    kind: kind_key(&t.kind).into(),
                    title: work_title(t, saved.as_deref()),
                    session_label: s.map(|i| i.label).unwrap_or_default().into(),
                    dot,
                    recording,
                }
            })
            .collect();
        g.set_work_tabs(ModelRc::new(VecModel::from(items)));
        let shown = snap.shown_work();
        g.set_active_work(match snap.zone() {
            Some(Zone::Work(w)) => snap.work().iter().position(|t| t.id == w).map_or(-1, |i| i as i32),
            _ => -1,
        });
        g.set_work_kind(shown.map_or("", |t| kind_key(&t.kind)).into());
    }
}

//! Workspace restore (port of `workspaceRestore.svelte.ts`): the open collection tabs are remembered in prefs `workspace-snapshot` (0.6.0 JSON
//! shape, `lumio_domain::workspace_snapshot`) and offered back at the next start. "Restore"
//! reconnects DEV / STAGING connections at once and asks once more about the others (PROD and
//! unlabeled); each reconnected connection gets its tabs back with the filter text typed but not run.
//!
//! Nothing is written until the offer is settled, so an unanswered or declined offer cannot overwrite
//! the old snapshot before the user chose. While running, the snapshot is rewritten (when it
//! changed) every few seconds, so a crash loses at most the last moments; the quit path writes once
//! more just before the prefs flush.
//!
//! One destination per session (its selected database / collection, 0.6.0 `captureTabs`) and the query
//! tabs are captured (collections first, then queries) and reselected / reopened; a query tab comes
//! back with its script typed, not run, on the session's selected database.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use lumio_core::registry::SavedConnection;
use lumio_core::services::connection;
use lumio_domain::environment::Environment;
use lumio_domain::session::saved_session_id;
use lumio_domain::workspace_snapshot::{parse_snapshot, restore_plan, snapshot, snapshot_to_json, KnownConnection, LiveTab, PlannedConnection, RestorePlan, SnapshotKind, SnapshotTab};
use slint::ComponentHandle;

use super::collection_tabs::CollectionTabs;
use super::nav_ctl::Nav;
use super::query::{OpenQueryTab, QueryTabVersion, QueryTabs};
use super::sessions::Sessions;
use super::toasts;
use super::vault::Vault;
use crate::bridge::{lock, Bridge};
use crate::conn_form;
use crate::msg::msg;
use crate::prefs::Prefs;
use crate::{AppWindow, ToastLevel, WorkspaceUi};

pub const SNAPSHOT_KEY: &str = "workspace-snapshot";
/// How often the running app rewrites a changed snapshot (0.6.0 debounced 1.5 s after a change).
const SAVE_EVERY: Duration = Duration::from_secs(3);

#[derive(Default)]
struct State {
    /// The offer is settled: snapshots may be written.
    ready: bool,
    /// The open offer: stage ("restore" | "prod") and its plan.
    prompt: Option<(&'static str, Arc<RestorePlan>)>,
    saved: Vec<SavedConnection>,
    connected: HashSet<i64>,
    unlock_cancelled: bool,
    /// What the last written snapshot was built from: an unchanged one is not rebuilt.
    last: Option<SaveKey>,
}

/// The inputs of a snapshot, without the query texts (their versions stand in): destinations, the
/// active one, query tabs `(id, session, db, text version)`, the shown query tab, and the saved
/// connection of every session involved.
#[derive(Debug, Clone, PartialEq)]
struct SaveKey {
    dests: Vec<SessionDest>,
    dest_active: Option<usize>,
    queries: Vec<QueryTabVersion>,
    query_active: Option<usize>,
    conns: Vec<Option<i64>>,
}

pub struct Workspace {
    b: Bridge,
    prefs: Arc<Prefs>,
    tabs: Arc<CollectionTabs>,
    sessions: Arc<Sessions>,
    vault: Arc<Vault>,
    nav: Arc<Nav>,
    /// Query tabs (set once by `set_query`; without it only collection tabs are kept).
    query: OnceLock<Arc<QueryTabs>>,
    st: Mutex<State>,
}

/// One session's destination (the collection / database page it shows).
#[derive(Debug, Clone, PartialEq)]
pub struct SessionDest {
    pub session: String,
    pub db: Option<String>,
    pub coll: Option<String>,
    pub filter: String,
}

/// 0.6.0 `captureTabs`: one Collection entry per session with a saved connection and a selection
/// (`coll` None = database page), then the query tabs. `dest_active` is the destination on screen
/// (index into `dests`); a shown query tab (`query_active`) wins over it.
pub fn capture(
    dests: &[SessionDest],
    dest_active: Option<usize>,
    queries: &[OpenQueryTab],
    query_active: Option<usize>,
    conn_of: impl Fn(&str) -> Option<i64>,
) -> (Vec<LiveTab>, Option<usize>) {
    let mut live = Vec::new();
    let mut active = None;
    for (i, d) in dests.iter().enumerate() {
        let Some(db) = d.db.as_ref() else { continue };
        let Some(conn_id) = conn_of(&d.session) else { continue };
        if dest_active == Some(i) {
            active = Some(live.len());
        }
        live.push(LiveTab {
            kind: SnapshotKind::Collection,
            conn_id: Some(conn_id),
            db: Some(db.clone()),
            coll: d.coll.clone(),
            filter_text: if d.coll.is_some() { d.filter.clone() } else { String::new() },
            script_text: String::new(),
        });
    }
    if let Some(q) = query_active.filter(|q| *q < queries.len()) {
        active = Some(live.len() + q);
    }
    live.extend(queries.iter().map(|(session, db, script)| LiveTab {
        kind: SnapshotKind::Query,
        conn_id: conn_of(session),
        db: (!db.is_empty()).then(|| db.clone()),
        coll: None,
        filter_text: String::new(),
        script_text: script.clone(),
    }));
    (live, active)
}

/// Old Slint snapshots hold several collection tabs per connection; 0.6.0 has one destination per
/// session. Keeps the active entry of a connection, else its last; re-maps the active index.
pub fn collapse_collections(tabs: Vec<SnapshotTab>, active: Option<usize>) -> (Vec<SnapshotTab>, Option<usize>) {
    let is_coll = |t: &SnapshotTab| t.kind == SnapshotKind::Collection;
    let keep: Vec<bool> = tabs
        .iter()
        .enumerate()
        .map(|(i, t)| {
            if !is_coll(t) {
                return true;
            }
            let same = |j: &usize| is_coll(&tabs[*j]) && tabs[*j].conn_id == t.conn_id;
            match active.filter(|a| *a < tabs.len() && same(a)) {
                Some(a) => a == i,
                None => (i + 1..tabs.len()).all(|j| !same(&j)),
            }
        })
        .collect();
    let new_active = active.filter(|a| keep.get(*a).copied().unwrap_or(false)).map(|a| keep[..a].iter().filter(|k| **k).count());
    (tabs.into_iter().zip(keep).filter_map(|(t, k)| k.then_some(t)).collect(), new_active)
}

/// The plan with one destination per connection (see [`collapse_collections`]).
pub(crate) fn collapsed(mut plan: RestorePlan) -> RestorePlan {
    let (tabs, active) = collapse_collections(std::mem::take(&mut plan.tabs), plan.active_tab);
    plan.tab_count = tabs.len();
    plan.tabs = tabs;
    plan.active_tab = active;
    plan
}

/// The tabs of `conn_id` this app can reopen: collection and database pages (a database is
/// enough) and query tabs.
pub fn reopenable(plan: &RestorePlan, conn_id: i64) -> Vec<SnapshotTab> {
    plan.tabs
        .iter()
        .filter(|t| t.conn_id == conn_id && (t.kind == SnapshotKind::Query || t.db.is_some()))
        .cloned()
        .collect()
}

/// 0.6.0 PROD-stage detail: "label (PROD), other".
pub fn prod_list(conns: &[PlannedConnection]) -> String {
    conns
        .iter()
        .map(|c| if c.environment == Environment::Unset { c.label.clone() } else { format!("{} ({})", c.label, c.environment.as_str().to_uppercase()) })
        .collect::<Vec<_>>()
        .join(", ")
}

type Then = Box<dyn FnOnce(&Arc<Workspace>) + Send>;

impl Workspace {
    pub fn new(b: Bridge, prefs: Arc<Prefs>, tabs: Arc<CollectionTabs>, sessions: Arc<Sessions>, vault: Arc<Vault>, nav: Arc<Nav>) -> Arc<Workspace> {
        Arc::new(Workspace { b, prefs, tabs, sessions, vault, nav, query: OnceLock::new(), st: Mutex::new(State::default()) })
    }

    /// Query tabs are captured and reopened too once this is set.
    pub fn set_query(&self, query: Arc<QueryTabs>) {
        let _ = self.query.set(query);
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<WorkspaceUi>();
        let me = self.clone();
        g.on_accept(move || me.accept());
        let me = self.clone();
        g.on_decline(move || me.decline());
        let timer = slint::Timer::default();
        let me = self.clone();
        timer.start(slint::TimerMode::Repeated, SAVE_EVERY, move || me.save_now());
        std::mem::forget(timer); // lives as long as the app
    }

    /// Reads the last snapshot and offers it; settles at once when there is nothing to restore.
    pub fn init(self: &Arc<Self>) {
        let Some(snap) = parse_snapshot(self.prefs.get(SNAPSHOT_KEY).as_deref()).filter(|s| !s.tabs.is_empty()) else {
            return self.settle();
        };
        let (core, me) = (self.b.core.clone(), self.clone());
        self.b.run(async move { connection::list_connections(core).await }, move |_, res| match res {
            Ok(saved) => me.offer(&snap, saved),
            Err(_) => me.settle(),
        });
    }

    /// Opens the offer for `snap` against the saved connections (settles when nothing is left).
    pub(crate) fn offer(self: &Arc<Self>, snap: &lumio_domain::workspace_snapshot::WorkspaceSnapshot, saved: Vec<SavedConnection>) {
        let known: Vec<KnownConnection> =
            saved.iter().map(|c| KnownConnection { id: i64::from(c.id), label: c.label.clone(), environment: Environment::parse(&c.environment).unwrap_or_default() }).collect();
        let plan = collapsed(restore_plan(snap, &known));
        if plan.tab_count == 0 {
            return self.settle();
        }
        {
            let mut st = lock(&self.st);
            st.saved = saved;
            st.prompt = Some(("restore", Arc::new(plan)));
        }
        self.b.with_ui(|ui| self.push(ui));
    }

    /// "Restore" (stage restore: reconnect DEV / STAGING, then ask about the rest) or "Reconnect"
    /// (stage prod).
    fn accept(self: &Arc<Self>) {
        let Some((stage, plan)) = lock(&self.st).prompt.take() else { return };
        self.b.with_ui(|ui| self.push(ui));
        if stage == "restore" {
            let conns = plan.auto.clone();
            let p2 = plan.clone();
            self.restore_connections(plan, conns, Box::new(move |me| {
                let ask = !p2.confirm.is_empty() && !lock(&me.st).unlock_cancelled;
                if ask {
                    lock(&me.st).prompt = Some(("prod", p2));
                    me.b.with_ui(|ui| me.push(ui));
                } else {
                    me.focus_target(&p2);
                    me.settle();
                }
            }));
        } else {
            let conns = plan.confirm.clone();
            let p2 = plan.clone();
            self.restore_connections(plan, conns, Box::new(move |me| {
                me.focus_target(&p2);
                me.settle();
            }));
        }
    }

    /// "Start fresh" (stage restore) or "Skip these" (stage prod: the DEV / STAGING tabs stay).
    fn decline(self: &Arc<Self>) {
        let Some((stage, plan)) = lock(&self.st).prompt.take() else { return };
        if stage == "prod" {
            self.focus_target(&plan);
        }
        self.settle();
    }

    /// Reconnects `conns` one after another, reopening each one's tabs; then `then`.
    fn restore_connections(self: &Arc<Self>, plan: Arc<RestorePlan>, mut conns: Vec<PlannedConnection>, then: Then) {
        if conns.is_empty() || lock(&self.st).unlock_cancelled {
            return then(self);
        }
        let c = conns.remove(0);
        let tabs = reopenable(&plan, c.conn_id);
        let next: Then = Box::new(move |me| me.restore_connections(plan, conns, then));
        let Some(ui) = self.b.ui.upgrade() else { return };
        if self.vault.is_locked() {
            // A sealed vault must be opened first; cancelling it leaves the remaining connections out.
            let me = self.clone();
            self.vault.ensure(&ui, false, move |_, ok| {
                if ok {
                    me.connect_one(c, tabs, next);
                } else {
                    lock(&me.st).unlock_cancelled = true;
                    next(&me);
                }
            });
        } else {
            self.connect_one(c, tabs, next);
        }
    }

    /// Opens saved connection `c` through the normal connect path, then its `tabs`.
    pub(crate) fn connect_one(self: &Arc<Self>, c: PlannedConnection, tabs: Vec<SnapshotTab>, next: Then) {
        let saved = lock(&self.st).saved.iter().find(|s| i64::from(s.id) == c.conn_id).cloned();
        let Some(req) = saved.and_then(|s| conn_form::saved_request(&s).ok()) else {
            self.connect_failed(&c.label);
            return next(self);
        };
        let me = self.clone();
        self.sessions.focus_or_open(req, move |_, ok| {
            if ok {
                me.open_tabs(c.conn_id, tabs);
            } else {
                me.connect_failed(&c.label);
            }
            next(&me);
        });
    }

    /// Reselects `conn_id`'s destination and reopens its query tabs (0.6.0 `s.nav.selectCollection`:
    /// no focus; the filter is typed, never run).
    pub(crate) fn open_tabs(&self, conn_id: i64, tabs: Vec<SnapshotTab>) {
        let Ok(id) = u32::try_from(conn_id) else { return };
        let session = saved_session_id(id);
        lock(&self.st).connected.insert(conn_id);
        for t in tabs {
            match (t.kind, t.db, t.coll) {
                (SnapshotKind::Query, ..) => {
                    self.nav.open_query(Some(&session), None, &t.script_text, None);
                }
                (SnapshotKind::Collection, Some(db), Some(coll)) => {
                    self.tabs.seed_filter_text(&session, &db, &coll, t.filter_text);
                    self.nav.restore_selection(&session, &db, Some(&coll));
                }
                (SnapshotKind::Collection, Some(db), None) => self.nav.restore_selection(&session, &db, None),
                _ => {}
            }
        }
    }

    /// Shows the snapshot's active entry: the query tab it reopened, else its session's destination.
    pub(crate) fn focus_target(&self, plan: &RestorePlan) {
        let Some(t) = plan.active_tab.and_then(|i| plan.tabs.get(i)) else { return };
        if !lock(&self.st).connected.contains(&t.conn_id) {
            return;
        }
        let Ok(id) = u32::try_from(t.conn_id) else { return };
        let session = saved_session_id(id);
        if t.kind == SnapshotKind::Query {
            if let Some(w) = self.query.get().and_then(|q| q.find_by_script(&session, &t.script_text)) {
                self.nav.activate_work(w);
            }
        } else {
            self.nav.focus_destination(&session);
        }
    }

    fn connect_failed(&self, label: &str) {
        let label = label.to_string();
        self.b.with_ui(|ui| toasts::push(ui, ToastLevel::Error, msg("workspace_restore_connect_failed", &[&label])));
    }

    fn settle(self: &Arc<Self>) {
        let (cancelled, restored) = {
            let mut st = lock(&self.st);
            st.prompt = None;
            let restored = st.connected.len();
            st.connected.clear();
            st.saved.clear();
            st.ready = true;
            (std::mem::take(&mut st.unlock_cancelled), restored)
        };
        self.b.with_ui(|ui| {
            self.push(ui);
            // 0.6.0 `onSettled`: nothing brought back (and nothing open) → the session manager opens.
            if restored == 0 && ui.global::<crate::SessionsUi>().get_session_count() == 0 {
                ui.global::<crate::ConnUi>().set_manager_open(true);
            }
            if cancelled {
                toasts::push(ui, ToastLevel::Error, msg("workspace_restore_unlock_cancelled", &[]));
            }
        });
        self.save_now();
    }

    /// Writes the current tabs now when the offer is settled and they changed (also on quit).
    pub fn save_now(&self) {
        if !lock(&self.st).ready {
            return;
        }
        let snap = self.nav.snapshot();
        let dests: Vec<SessionDest> = snap
            .sessions()
            .iter()
            .filter_map(|s| {
                let (db, coll) = snap.nav(s)?.selection()?;
                let filter = coll.map(|c| self.tabs.peek_filter_text(s, db, c)).unwrap_or_default();
                Some(SessionDest { session: s.clone(), db: Some(db.into()), coll: coll.map(String::from), filter })
            })
            .collect();
        let dest_active = snap.active().and_then(|a| dests.iter().position(|d| d.session == a));
        let conn_of = |session: &str| self.sessions.session_info(session).and_then(|i| i.conn_id).map(i64::from);
        // Copying and escaping every query text is skipped while nothing changed (the timer's usual case).
        let (versions, query_active) = self.query.get().map(|q| q.open_tab_versions()).unwrap_or_default();
        let conns = dests.iter().map(|d| d.session.as_str()).chain(versions.iter().map(|v| v.1.as_str())).map(conn_of).collect();
        let key = SaveKey { dests, dest_active, queries: versions, query_active, conns };
        if lock(&self.st).last.as_ref() == Some(&key) {
            return;
        }
        let (queries, query_active) = self.query.get().map(|q| q.open_tabs()).unwrap_or_default();
        let (live, active) = capture(&key.dests, key.dest_active, &queries, query_active, conn_of);
        let text = snapshot_to_json(&snapshot(&live, active)).to_string();
        lock(&self.st).last = Some(key);
        self.prefs.set(SNAPSHOT_KEY, &text);
    }

    fn push(&self, ui: &AppWindow) {
        let st = lock(&self.st);
        let g = ui.global::<WorkspaceUi>();
        match &st.prompt {
            None => g.set_stage("".into()),
            Some((stage, plan)) => {
                g.set_stage((*stage).into());
                g.set_tab_count(plan.tab_count.min(i32::MAX as usize) as i32);
                g.set_dropped(plan.dropped.min(i32::MAX as usize) as i32);
                g.set_prod_list(prod_list(&plan.confirm).into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(conn_id: i64, kind: SnapshotKind, coll: Option<&str>) -> SnapshotTab {
        SnapshotTab { kind, conn_id, db: Some("shop".into()), coll: coll.map(String::from), filter_text: String::new(), script_text: String::new() }
    }

    #[test]
    fn collection_tabs_database_pages_and_query_tabs_are_reopened() {
        let plan = RestorePlan {
            tabs: vec![tab(1, SnapshotKind::Collection, Some("a")), tab(1, SnapshotKind::Query, None), tab(1, SnapshotKind::Collection, None), tab(2, SnapshotKind::Collection, Some("b"))],
            active_tab: None,
            dropped: 0,
            tab_count: 4,
            auto: Vec::new(),
            confirm: Vec::new(),
        };
        let r = reopenable(&plan, 1);
        assert_eq!(r.len(), 3, "the database page is reopened");
        assert_eq!(r[0].coll.as_deref(), Some("a"));
        assert_eq!(r[1].kind, SnapshotKind::Query);
        assert_eq!(r[2].coll, None);
    }

    fn dest(session: &str, db: Option<&str>, coll: Option<&str>, filter: &str) -> SessionDest {
        SessionDest { session: session.into(), db: db.map(Into::into), coll: coll.map(Into::into), filter: filter.into() }
    }

    fn conn(s: &str) -> Option<i64> {
        s.strip_prefix("saved-").and_then(|n| n.parse().ok())
    }

    #[test]
    fn capture_keeps_one_destination_per_session_then_query_tabs() {
        let dests = vec![
            dest("saved-1", Some("shop"), Some("orders"), "{a: 1}"),
            dest("adhoc-1", Some("x"), Some("y"), ""),
            dest("saved-2", None, None, ""),
            dest("saved-3", Some("log"), Some("events"), ""),
        ];
        let queries = vec![("saved-1".to_string(), "shop".to_string(), "db.orders.find()".to_string()), ("saved-3".to_string(), String::new(), "1".to_string())];
        // Destination on screen: ad-hoc and selection-less sessions are left out, the active index re-maps.
        let (live, active) = capture(&dests, Some(3), &queries, None, conn);
        assert_eq!(live.len(), 4);
        assert_eq!((live[0].kind, live[0].conn_id, live[0].filter_text.as_str()), (SnapshotKind::Collection, Some(1), "{a: 1}"));
        assert_eq!((live[1].conn_id, live[1].coll.as_deref()), (Some(3), Some("events")));
        assert_eq!((live[2].kind, live[2].script_text.as_str(), live[2].db.as_deref()), (SnapshotKind::Query, "db.orders.find()", Some("shop")));
        assert_eq!(live[3].db, None);
        assert_eq!(active, Some(1));
        // A shown query tab wins.
        assert_eq!(capture(&dests, Some(0), &queries, Some(1), conn).1, Some(3));
        // Nothing on a dropped destination.
        assert_eq!(capture(&dests, Some(1), &queries, None, conn).1, None);
        assert_eq!(capture(&dests, None, &queries, Some(9), conn).1, None, "stale query index");
        let json = snapshot_to_json(&snapshot(&live, active));
        assert_eq!(json["tabs"][0]["kind"], "collection");
        assert_eq!(json["activeTab"], 1);
    }

    #[test]
    fn database_pages_are_captured_and_reopened() {
        let dests = vec![dest("saved-1", Some("shop"), None, "ignored")];
        let (live, active) = capture(&dests, Some(0), &[], None, conn);
        assert_eq!((live[0].db.as_deref(), live[0].coll.as_deref(), live[0].filter_text.as_str()), (Some("shop"), None, ""));
        assert_eq!(active, Some(0));
        let snap = snapshot(&live, active);
        let back = parse_snapshot(Some(&snapshot_to_json(&snap).to_string())).unwrap();
        assert_eq!(back.tabs[0].coll, None);
        let plan = RestorePlan { tabs: back.tabs, active_tab: back.active_tab, dropped: 0, tab_count: 1, auto: Vec::new(), confirm: Vec::new() };
        let r = reopenable(&plan, 1);
        assert_eq!((r.len(), r[0].db.as_deref(), r[0].coll.as_deref()), (1, Some("shop"), None));
    }

    #[test]
    fn old_slint_snapshot_keeps_one_collection_per_connection_active_or_last() {
        let coll = |conn, c: &str| tab(conn, SnapshotKind::Collection, Some(c));
        let tabs = vec![coll(1, "a"), coll(1, "b"), coll(2, "x"), coll(1, "c"), coll(2, "y"), tab(1, SnapshotKind::Query, None)];
        // Active = 1 (conn 1's "b"): that one is kept for conn 1; conn 2 has no active entry: its last.
        let (kept, active) = collapse_collections(tabs.clone(), Some(1));
        let names: Vec<_> = kept.iter().map(|t| (t.conn_id, t.coll.as_deref())).collect();
        assert_eq!(names, [(1, Some("b")), (2, Some("y")), (1, None)]);
        assert_eq!(active, Some(0));
        // Active on conn 2's last entry.
        let (kept, active) = collapse_collections(tabs.clone(), Some(4));
        assert_eq!(kept.iter().map(|t| t.coll.as_deref()).collect::<Vec<_>>(), [Some("c"), Some("y"), None]);
        assert_eq!(active, Some(1));
        // Active query tab: both connections keep their last collection; the query stays active.
        let (kept, active) = collapse_collections(tabs.clone(), Some(5));
        assert_eq!(kept.len(), 3);
        assert_eq!(active, Some(2));
        // No active at all.
        let (kept, active) = collapse_collections(tabs, None);
        assert_eq!((kept.len(), active), (3, None));
        assert_eq!(collapse_collections(Vec::new(), Some(0)), (Vec::new(), None));
    }

    #[test]
    fn the_plan_keeps_one_destination_per_connection() {
        let coll = |conn, c: &str| tab(conn, SnapshotKind::Collection, Some(c));
        let plan = RestorePlan {
            tabs: vec![coll(1, "a"), coll(1, "b"), tab(1, SnapshotKind::Query, None), coll(2, "x")],
            active_tab: Some(1),
            dropped: 2,
            tab_count: 4,
            auto: Vec::new(),
            confirm: Vec::new(),
        };
        let p = collapsed(plan);
        assert_eq!((p.tab_count, p.dropped, p.active_tab), (3, 2, Some(0)));
        let kept: Vec<_> = reopenable(&p, 1).iter().map(|t| (t.kind, t.coll.clone())).collect();
        assert_eq!(kept, [(SnapshotKind::Collection, Some("b".to_string())), (SnapshotKind::Query, None)]);
    }

    #[test]
    fn prod_list_names_the_environment_like_0_6_0() {
        let c = |label: &str, environment| PlannedConnection { conn_id: 1, label: label.into(), environment };
        assert_eq!(prod_list(&[c("Main", Environment::Prod), c("Lab", Environment::Unset)]), "Main (PROD), Lab");
    }
}

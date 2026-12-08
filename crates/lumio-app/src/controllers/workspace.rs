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
//! Collection tabs and query tabs are captured (0.6.0 order: collection tabs, then query tabs) and
//! reopened; a query tab comes back on its database with its script typed, not run.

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
use super::query::{OpenQueryTab, QueryTabs};
use super::sessions::{parse_color, Sessions};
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
    /// The last value written (skip identical rewrites).
    last: Option<String>,
}

pub struct Workspace {
    b: Bridge,
    prefs: Arc<Prefs>,
    tabs: Arc<CollectionTabs>,
    sessions: Arc<Sessions>,
    vault: Arc<Vault>,
    /// Query tabs (set once by `set_query`; without it only collection tabs are kept).
    query: OnceLock<Arc<QueryTabs>>,
    st: Mutex<State>,
}

/// The open tabs as snapshot entries: collection tabs, then query tabs (0.6.0 `captureTabs`).
/// `query_active` (a shown query tab) wins over `active` (the collection strip's tab), as a shown
/// query tab covers the collection content. `conn_of` maps a session id to its saved connection id
/// (`None` = ad-hoc: never saved).
pub fn capture(
    tabs: &[super::collection_tabs::OpenTab],
    active: Option<usize>,
    queries: &[OpenQueryTab],
    query_active: Option<usize>,
    conn_of: impl Fn(&str) -> Option<i64>,
) -> (Vec<LiveTab>, Option<usize>) {
    let mut live: Vec<LiveTab> = tabs
        .iter()
        .map(|(session, db, coll, filter)| LiveTab {
            kind: SnapshotKind::Collection,
            conn_id: conn_of(session),
            db: Some(db.clone()),
            coll: Some(coll.clone()),
            filter_text: filter.clone(),
            script_text: String::new(),
        })
        .collect();
    let active = match query_active {
        Some(q) if q < queries.len() => Some(live.len() + q),
        _ => active,
    };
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

/// The tabs of `conn_id` this app can reopen: collection tabs with a database and a collection
/// (database pages are not a tab here), and query tabs.
pub fn reopenable(plan: &RestorePlan, conn_id: i64) -> Vec<SnapshotTab> {
    plan.tabs
        .iter()
        .filter(|t| t.conn_id == conn_id && (t.kind == SnapshotKind::Query || (t.db.is_some() && t.coll.is_some())))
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
    pub fn new(b: Bridge, prefs: Arc<Prefs>, tabs: Arc<CollectionTabs>, sessions: Arc<Sessions>, vault: Arc<Vault>) -> Arc<Workspace> {
        Arc::new(Workspace { b, prefs, tabs, sessions, vault, query: OnceLock::new(), st: Mutex::new(State::default()) })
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
        let plan = restore_plan(snap, &known);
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
    fn connect_one(self: &Arc<Self>, c: PlannedConnection, tabs: Vec<SnapshotTab>, next: Then) {
        let saved = lock(&self.st).saved.iter().find(|s| i64::from(s.id) == c.conn_id).cloned();
        let Some(req) = saved.and_then(|s| conn_form::saved_request(&s).ok()) else {
            self.connect_failed(&c.label);
            return next(self);
        };
        let me = self.clone();
        self.sessions.focus_or_open(req, move |_, ok| {
            if ok {
                lock(&me.st).connected.insert(c.conn_id);
                me.open_tabs(c.conn_id, tabs);
            } else {
                me.connect_failed(&c.label);
            }
            next(&me);
        });
    }

    fn open_tabs(&self, conn_id: i64, tabs: Vec<SnapshotTab>) {
        let Ok(id) = u32::try_from(conn_id) else { return };
        let session = saved_session_id(id);
        let color = self.sessions.session_info(&session).and_then(|i| parse_color(&i.color));
        for t in tabs {
            match t.kind {
                SnapshotKind::Query => {
                    if let Some(q) = self.query.get() {
                        q.restore(&session, t.db.as_deref(), &t.script_text);
                    }
                }
                SnapshotKind::Collection => {
                    if let (Some(db), Some(coll)) = (t.db, t.coll) {
                        self.tabs.open_with_draft(session.clone(), color, db, coll, t.filter_text);
                    }
                }
            }
        }
    }

    fn focus_target(&self, plan: &RestorePlan) {
        let Some(t) = plan.active_tab.and_then(|i| plan.tabs.get(i)) else { return };
        if !lock(&self.st).connected.contains(&t.conn_id) {
            return;
        }
        let Ok(id) = u32::try_from(t.conn_id) else { return };
        if t.kind == SnapshotKind::Query {
            if let Some(q) = self.query.get() {
                q.show_restored(&saved_session_id(id), &t.script_text);
            }
        } else if let (Some(db), Some(coll)) = (t.db.as_deref(), t.coll.as_deref()) {
            self.tabs.show_tab(&saved_session_id(id), db, coll);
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
        let (tabs, active) = self.tabs.open_tabs();
        let (queries, query_active) = self.query.get().map(|q| q.open_tabs()).unwrap_or_default();
        let conn_of = |session: &str| self.sessions.session_info(session).and_then(|i| i.conn_id).map(i64::from);
        let (live, active) = capture(&tabs, active, &queries, query_active, conn_of);
        let text = snapshot_to_json(&snapshot(&live, active)).to_string();
        let mut st = lock(&self.st);
        if st.last.as_deref() == Some(text.as_str()) {
            return;
        }
        st.last = Some(text.clone());
        drop(st);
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
    fn capture_keeps_saved_sessions_and_the_typed_filter() {
        let tabs = vec![
            ("saved-3".to_string(), "shop".to_string(), "orders".to_string(), "{a: 1}".to_string()),
            ("adhoc-1".to_string(), "x".to_string(), "y".to_string(), String::new()),
        ];
        let (live, active) = capture(&tabs, Some(1), &[], None, |s| (s == "saved-3").then_some(3));
        assert_eq!(live[0].conn_id, Some(3));
        assert_eq!(live[0].filter_text, "{a: 1}");
        assert_eq!(live[1].conn_id, None);
        // The ad-hoc tab is left out of the snapshot (and so is the focus that was on it).
        let snap = snapshot(&live, active);
        assert_eq!(snap.tabs.len(), 1);
        assert_eq!(snap.active_tab, None);
        let json = snapshot_to_json(&snap);
        assert_eq!(json["tabs"][0]["kind"], "collection");
        assert_eq!(json["tabs"][0]["connId"], 3);
        assert_eq!(json["version"], 1);
    }

    #[test]
    fn capture_adds_query_tabs_after_the_collection_tabs_with_their_script() {
        let tabs = vec![("saved-3".to_string(), "shop".to_string(), "orders".to_string(), String::new())];
        let queries = vec![("saved-3".to_string(), "shop".to_string(), "db.orders.find()".to_string()), ("saved-4".to_string(), String::new(), "1".to_string())];
        let conn_of = |s: &str| s.strip_prefix("saved-").and_then(|n| n.parse().ok());
        // A shown query tab is the focused one.
        let (live, active) = capture(&tabs, Some(0), &queries, Some(1), conn_of);
        assert_eq!(active, Some(2));
        let snap = snapshot(&live, active);
        let json = snapshot_to_json(&snap);
        assert_eq!(json["tabs"][1]["kind"], "query");
        assert_eq!(json["tabs"][1]["db"], "shop");
        assert_eq!(json["tabs"][1]["coll"], serde_json::Value::Null);
        assert_eq!(json["tabs"][1]["scriptText"], "db.orders.find()");
        assert_eq!(json["tabs"][2]["db"], serde_json::Value::Null, "no database picked");
        assert_eq!(json["activeTab"], 2);
        // No query tab shown: the collection strip's tab keeps the focus.
        assert_eq!(capture(&tabs, Some(0), &queries, None, conn_of).1, Some(0));
        // The 0.6.0 reader takes the shape back.
        let back = parse_snapshot(Some(&json.to_string())).unwrap();
        assert_eq!((back.tabs[1].kind, back.tabs[1].script_text.as_str()), (SnapshotKind::Query, "db.orders.find()"));
    }

    #[test]
    fn collection_tabs_with_a_collection_and_query_tabs_are_reopened() {
        let plan = RestorePlan {
            tabs: vec![tab(1, SnapshotKind::Collection, Some("a")), tab(1, SnapshotKind::Query, None), tab(1, SnapshotKind::Collection, None), tab(2, SnapshotKind::Collection, Some("b"))],
            active_tab: None,
            dropped: 0,
            tab_count: 4,
            auto: Vec::new(),
            confirm: Vec::new(),
        };
        let r = reopenable(&plan, 1);
        assert_eq!(r.len(), 2, "the database page is skipped");
        assert_eq!(r[0].coll.as_deref(), Some("a"));
        assert_eq!(r[1].kind, SnapshotKind::Query);
    }

    #[test]
    fn prod_list_names_the_environment_like_0_6_0() {
        let c = |label: &str, environment| PlannedConnection { conn_id: 1, label: label.into(), environment };
        assert_eq!(prod_list(&[c("Main", Environment::Prod), c("Lab", Environment::Unset)]), "Main (PROD), Lab");
    }
}

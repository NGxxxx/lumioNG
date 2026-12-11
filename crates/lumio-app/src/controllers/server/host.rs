//! Host tab of a session (port of `HostTab.svelte`, `OverviewDashboard.svelte`, `hostStatus`,
//! `currentOps`, `topology` stores): the Overview dashboard polled while shown, Current Operations
//! with Kill, Topology; plus the status-bar host text of the focused session.
//! One state per session; the window shows the host page on screen (`shown`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use lumio_core::error::AppError;
use lumio_core::services::server;
use lumio_core::state::AppState;
use lumio_domain::confirm_policy::DestructiveOp;
use lumio_domain::host::{format_uptime, parse_current_ops, parse_host_info, HostInfo, OpInfo, OWN_APP_NAME};
use lumio_domain::server_health::Tone;
use lumio_domain::server_metrics::{parse_profile_entry, parse_sample, OpId};
use lumio_domain::stats::{format_bytes, format_count};
use lumio_domain::topology::{detect_topology_kind, parse_balancer_status, parse_repl_set_status, parse_shard_list, BalancerInfo, ReplMember, ShardInfo, TopologyKind};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::confirm::{Ask, Confirm};
use super::users::Users;
use super::poller::{remembered_interval, sparkline_path, with_interval, Poller, Profiler, CONNS, INTERVAL_PREF_KEY, MEM, NET, OPS, PROFILER_PER_DB, PROFILER_SHOWN};
use crate::bridge::{lock, Bridge};
use crate::controllers::sessions::Sessions;
use crate::controllers::toasts;
use crate::msg::{error_msg, msg, raw, raw_error_text};
use crate::prefs::Prefs;
use crate::{AppWindow, HostUi, KeyValue, Msg, ProfRow, ServerUi, SlowRow, TableRow, ToastLevel};

/// The status bar re-reads the focused server this often.
const STATUS_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

pub enum Topo {
    Standalone,
    Replica(String, Vec<ReplMember>),
    Mongos(Vec<ShardInfo>, Option<BalancerInfo>),
}

pub struct HostTab {
    section: String,
    poller: Poller,
    info: Option<HostInfo>,
    info_error: Option<Msg>,
    info_loading: bool,
    ops: Vec<OpInfo>,
    ops_loading: bool,
    ops_loaded: bool,
    ops_error: Option<Msg>,
    killing: Option<f64>,
    topo: Option<Topo>,
    topo_loading: bool,
    topo_error: Option<Msg>,
}

#[derive(Default)]
struct StatusBar {
    session: Option<String>,
    version: String,
    uptime: Option<(f64, Instant)>,
    /// The server's clock (`localTime`, epoch ms) when it was read.
    clock: Option<(i64, Instant)>,
    at: Option<Instant>,
    busy: bool,
}

#[derive(Default)]
struct State {
    tabs: HashMap<String, HostTab>,
    shown: Option<String>,
    status: StatusBar,
}

/// The error is a missing-privilege error.
pub fn is_permission_error(e: &AppError) -> bool {
    let t = raw_error_text(e).to_lowercase();
    ["unauthorized", "unauthorised", "not authorized", "requires authentication"].iter().any(|k| t.contains(k))
}

fn epoch_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as f64).unwrap_or(0.0)
}

/// A JS-like number text (`3`, `0.5`).
pub fn num_text(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

pub fn opt_num(n: Option<f64>) -> String {
    n.map_or_else(|| "—".into(), num_text)
}

/// The health sentence as a message (plural form picked here: no plural support in `@tr`).
pub fn health_msg(h: &lumio_domain::server_health::Health) -> Msg {
    let p = |name: &str| h.params.iter().find(|(k, _)| *k == name).map(|(_, v)| v.clone()).unwrap_or_default();
    match h.key {
        "health_slow_ops" if p("count") == "1" => msg("health_slow_ops_one", &[&p("secs")]),
        "health_slow_ops" => msg("health_slow_ops", &[&p("count"), &p("secs")]),
        "health_stable" => {
            let ops = p("ops");
            let ops = ops.parse::<f64>().map(|n| format_count(Some(n))).unwrap_or(ops);
            msg("health_stable", &[&ops, &p("conns")])
        }
        "health_conn_high" => msg("health_conn_high", &[&p("pct")]),
        "health_lost" => msg("health_lost", &[&p("secs")]),
        _ => msg("health_not_permitted", &[]),
    }
}

/// Detail rows of the Overview "Details".
pub fn detail_rows(h: &HostInfo) -> Vec<(String, String)> {
    let s = |v: &Option<String>| v.clone().unwrap_or_else(|| "—".into());
    let mb = |v: Option<f64>| format!("{} MB", opt_num(v));
    vec![
        ("version".into(), s(&h.version)),
        ("storageEngine".into(), s(&h.storage_engine)),
        ("hostname".into(), s(&h.hostname)),
        ("os".into(), s(&h.os)),
        ("uptime".into(), format_uptime(h.uptime_seconds)),
        ("connections.current".into(), format_count(h.connections_current)),
        ("connections.available".into(), format_count(h.connections_available)),
        ("mem.resident".into(), mb(h.mem_resident_mb)),
        ("mem.virtual".into(), mb(h.mem_virtual_mb)),
        ("network.numRequests".into(), format_count(h.network.num_requests)),
    ]
}

fn to_core_opid(o: &OpId) -> server::OpId {
    match o {
        OpId::Num(n) => server::OpId::Num(*n as i64),
        OpId::Str(s) => server::OpId::Str(s.clone()),
    }
}

fn opid_text(o: &OpId) -> String {
    match o {
        OpId::Num(n) => num_text(*n),
        OpId::Str(s) => s.clone(),
    }
}

pub fn kv(rows: Vec<(String, String)>) -> ModelRc<KeyValue> {
    ModelRc::new(VecModel::from(rows.into_iter().map(|(k, v)| KeyValue { k: k.into(), v: v.into() }).collect::<Vec<_>>()))
}

pub fn row(cells: Vec<String>, highlight: bool, badge: bool, can_act: bool) -> TableRow {
    let cells: Vec<SharedString> = cells.into_iter().map(SharedString::from).collect();
    TableRow { cells: ModelRc::new(VecModel::from(cells)), highlight, badge, can_act, locked: false }
}

pub struct Host {
    b: Bridge,
    sessions: Arc<Sessions>,
    prefs: Arc<Prefs>,
    confirm: Arc<Confirm>,
    pub users: Arc<Users>,
    st: Mutex<State>,
}

impl Host {
    pub fn new(b: Bridge, sessions: Arc<Sessions>, prefs: Arc<Prefs>, confirm: Arc<Confirm>) -> Arc<Host> {
        let users = Users::new(b.clone(), sessions.clone(), confirm.clone());
        Arc::new(Host { b, sessions, prefs, confirm, users, st: Mutex::new(State::default()) })
    }

    /// Tells the Users / Roles controller whether its sections are on screen.
    fn sync_users(self: &Arc<Self>) {
        let shown = {
            let st = lock(&self.st);
            st.shown.clone().filter(|id| st.tabs.get(id).is_some_and(|t| t.section == "users" || t.section == "roles"))
        };
        self.users.show(shown);
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        self.users.wire(ui);
        let g = ui.global::<HostUi>();
        // HostUi.set-section goes through Nav (controllers/nav_ctl.rs), which calls `show_section`.
        let me = self.clone();
        g.on_set_interval(move |ms| me.set_interval(ms));
        let me = self.clone();
        g.on_set_threshold(move |t| me.set_threshold(t));
        let me = self.clone();
        g.on_kill_slow(move |i| me.kill_slow(i.max(0) as usize));
        let me = self.clone();
        g.on_kill_op(move |i| me.kill_op(i.max(0) as usize));
        let me = self.clone();
        g.on_refresh_ops(move || me.with_shown(|s| me.load_ops(s)));
        let me = self.clone();
        g.on_refresh_topology(move || me.with_shown(|s| me.load_topology(s)));
        let me = self.clone();
        g.on_refresh_details(move || me.with_shown(|s| me.load_details(s)));
    }

    fn with_shown(&self, f: impl FnOnce(String)) {
        let shown = lock(&self.st).shown.clone();
        if let Some(s) = shown {
            f(s);
        }
    }

    /// Creates the Host tab state of `session` (first open loads the details).
    pub fn open(self: &Arc<Self>, session: &str) {
        let created = {
            let mut st = lock(&self.st);
            if st.tabs.contains_key(session) {
                false
            } else {
                let info = self.sessions.session_info(session);
                let conn_id = info.as_ref().and_then(|i| i.conn_id);
                let prod = info.as_ref().is_some_and(|i| i.environment == "prod");
                let remembered = remembered_interval(self.prefs.get(INTERVAL_PREF_KEY).as_deref(), conn_id);
                st.tabs.insert(
                    session.to_string(),
                    HostTab {
                        section: "overview".into(),
                        poller: Poller::new(remembered, prod),
                        info: None,
                        info_error: None,
                        info_loading: false,
                        ops: Vec::new(),
                        ops_loading: false,
                        ops_loaded: false,
                        ops_error: None,
                        killing: None,
                        topo: None,
                        topo_loading: false,
                        topo_error: None,
                    },
                );
                true
            }
        };
        if created {
            self.load_details(session.to_string());
        }
    }

    pub fn close(&self, session: &str) {
        self.users.close(session);
        let mut st = lock(&self.st);
        st.tabs.remove(session);
        if st.shown.as_deref() == Some(session) {
            st.shown = None;
        }
    }

    /// The Overview section is on screen (its poller needs the tick).
    pub fn overview_shown(&self) -> bool {
        let st = lock(&self.st);
        st.shown.as_ref().and_then(|id| st.tabs.get(id)).is_some_and(|t| t.section == "overview")
    }

    /// The host page on screen with its section (`None`: not shown). Starts / stops the polling.
    pub fn show_section(self: &Arc<Self>, shown: Option<(String, &str)>) {
        match shown {
            Some((session, section)) => {
                lock(&self.st).shown = Some(session);
                self.set_section(section);
            }
            None => {
                lock(&self.st).shown = None;
                self.sync_users();
                self.tick(Instant::now());
            }
        }
    }

    fn set_section(self: &Arc<Self>, section: &str) {
        let load = {
            let mut st = lock(&self.st);
            let Some(id) = st.shown.clone() else { return };
            let Some(t) = st.tabs.get_mut(&id) else { return };
            t.section = section.to_string();
            match section {
                "ops" if !t.ops_loaded && !t.ops_loading => Some(("ops", id)),
                "topology" if t.topo.is_none() && !t.topo_loading => Some(("topology", id)),
                _ => None,
            }
        };
        match load {
            Some(("ops", id)) => self.load_ops(id),
            Some((_, id)) => self.load_topology(id),
            None => {}
        }
        self.sync_users();
        self.tick(Instant::now());
        self.b.with_ui(|ui| self.push(ui));
    }

    fn set_interval(self: &Arc<Self>, ms: i32) {
        let ms = (ms > 0).then_some(ms as u64);
        let conn_id = {
            let mut st = lock(&self.st);
            let Some(id) = st.shown.clone() else { return };
            let Some(t) = st.tabs.get_mut(&id) else { return };
            t.poller.set_interval(ms, Instant::now());
            self.sessions.session_info(&id).and_then(|i| i.conn_id)
        };
        if let Some(c) = conn_id {
            let v = with_interval(self.prefs.get(INTERVAL_PREF_KEY).as_deref(), c, ms);
            self.prefs.set(INTERVAL_PREF_KEY, &v);
        }
        self.tick(Instant::now());
        self.b.with_ui(|ui| self.push(ui));
    }

    fn set_threshold(&self, t: i32) {
        {
            let mut st = lock(&self.st);
            let Some(id) = st.shown.clone() else { return };
            let Some(tab) = st.tabs.get_mut(&id) else { return };
            tab.poller.set_threshold(t.clamp(1, 30) as u32);
        }
        self.b.with_ui(|ui| self.push(ui));
    }

    /// Runs every second: starts / stops polling for what is on screen, runs a due tick, keeps the
    /// status bar current.
    pub fn tick(self: &Arc<Self>, now: Instant) {
        let start = {
            let mut st = lock(&self.st);
            let shown = st.shown.clone();
            let mut start = None;
            for (id, t) in st.tabs.iter_mut() {
                let run = shown.as_deref() == Some(id.as_str()) && t.section == "overview";
                if run && !t.poller.running() {
                    t.poller.start(now);
                } else if !run && t.poller.running() {
                    t.poller.stop();
                }
                if run && t.poller.due(now) {
                    let generation = t.poller.begin();
                    let profiler = t.poller.profiler_due(now);
                    start = Some((id.clone(), generation, profiler, t.poller.threshold));
                }
            }
            start
        };
        if let Some((id, generation, profiler, threshold)) = start {
            self.poll(id.clone(), generation, threshold);
            if profiler {
                self.load_profiler(id, generation);
            }
        }
        self.status_tick(now);
    }

    fn poll(self: &Arc<Self>, id: String, generation: u64, threshold: u32) {
        let (core, me, sid) = (self.b.core.clone(), self.clone(), id.clone());
        self.b.run(
            async move {
                let t0 = Instant::now();
                let state = core.state::<AppState>();
                // The sample is stamped when serverStatus answers, not when currentOp does.
                let metrics = async {
                    let r = server::server_metrics(sid.clone(), state.clone()).await;
                    (r, epoch_ms())
                };
                let ((m, at), s) = tokio::join!(metrics, server::slow_ops(sid.clone(), threshold as i64, state.clone()));
                let metrics = match m {
                    Ok(text) => Ok((text, at)),
                    Err(e) => Err(is_permission_error(&e)),
                };
                (metrics, s.ok(), t0.elapsed().as_millis() as f64)
            },
            move |ui, (metrics, slow, took)| {
                {
                    let mut st = lock(&me.st);
                    let Some(t) = st.tabs.get_mut(&id) else { return };
                    t.poller.finish(generation, metrics, slow, took, Instant::now());
                }
                me.push(ui);
            },
        );
    }

    fn load_profiler(self: &Arc<Self>, id: String, generation: u64) {
        let (core, me, sid) = (self.b.core.clone(), self.clone(), id.clone());
        self.b.run(
            async move {
                let state = core.state::<AppState>();
                let text = server::profiler_status(sid.clone(), state.clone()).await.ok()?;
                let rows: Vec<serde_json::Value> = serde_json::from_str(&text).ok()?;
                let enabled: Vec<String> = rows
                    .iter()
                    .filter(|r| r.get("level").and_then(lumio_domain::extjson::num_from_ext).unwrap_or(0.0) >= 1.0)
                    .filter_map(|r| r.get("db").and_then(|d| d.as_str()).map(String::from))
                    .collect();
                let mut entries = Vec::new();
                for db in &enabled {
                    if let Ok(texts) = server::recent_slow_queries(sid.clone(), db.clone(), PROFILER_PER_DB, state.clone()).await {
                        entries.extend(texts.iter().filter_map(|t| parse_profile_entry(t)));
                    }
                }
                entries.sort_by(|a, b| b.ts.partial_cmp(&a.ts).unwrap_or(std::cmp::Ordering::Equal));
                entries.truncate(PROFILER_SHOWN);
                Some(Profiler { enabled: !enabled.is_empty(), entries })
            },
            move |ui, profiler| {
                {
                    let mut st = lock(&me.st);
                    let Some(t) = st.tabs.get_mut(&id) else { return };
                    t.poller.profiler_done(generation, profiler);
                }
                me.push(ui);
            },
        );
    }

    fn load_details(self: &Arc<Self>, id: String) {
        {
            let mut st = lock(&self.st);
            let Some(t) = st.tabs.get_mut(&id) else { return };
            t.info_loading = true;
        }
        let (core, me, sid) = (self.b.core.clone(), self.clone(), id.clone());
        self.b.run(
            async move {
                let state = core.state::<AppState>();
                // serverStatus / hostInfo may need privileges the user lacks: absent, not an error.
                let (bi, ss, hi) = tokio::join!(
                    server::build_info(sid.clone(), state.clone()),
                    server::server_status(sid.clone(), state.clone()),
                    server::host_info(sid.clone(), state.clone()),
                );
                let bi = bi.map_err(|e| error_msg(&e))?;
                parse_host_info(ss.ok().as_deref(), &bi, hi.ok().as_deref()).map_err(|e| raw(e.to_string()))
            },
            move |ui, res| {
                {
                    let mut st = lock(&me.st);
                    let Some(t) = st.tabs.get_mut(&id) else { return };
                    t.info_loading = false;
                    match res {
                        Ok(info) => {
                            t.info = Some(info);
                            t.info_error = None;
                        }
                        Err(m) => t.info_error = Some(m),
                    }
                }
                me.push(ui);
            },
        );
    }

    fn load_ops(self: &Arc<Self>, id: String) {
        {
            let mut st = lock(&self.st);
            let Some(t) = st.tabs.get_mut(&id) else { return };
            t.ops_loading = true;
        }
        self.b.with_ui(|ui| self.push(ui));
        let (core, me, sid) = (self.b.core.clone(), self.clone(), id.clone());
        self.b.run(
            async move {
                let text = server::current_ops(sid, core.state::<AppState>()).await.map_err(|e| error_msg(&e))?;
                parse_current_ops(&text).map_err(|e| raw(e.to_string()))
            },
            move |ui, res| {
                {
                    let mut st = lock(&me.st);
                    let Some(t) = st.tabs.get_mut(&id) else { return };
                    t.ops_loading = false;
                    t.ops_loaded = true;
                    match res {
                        Ok(ops) => {
                            t.ops = ops;
                            t.ops_error = None;
                        }
                        Err(m) => t.ops_error = Some(m),
                    }
                }
                me.push(ui);
            },
        );
    }

    fn load_topology(self: &Arc<Self>, id: String) {
        {
            let mut st = lock(&self.st);
            let Some(t) = st.tabs.get_mut(&id) else { return };
            t.topo_loading = true;
        }
        self.b.with_ui(|ui| self.push(ui));
        let (core, me, sid) = (self.b.core.clone(), self.clone(), id.clone());
        self.b.run(
            async move {
                let state = core.state::<AppState>();
                let bad = |e: serde_json::Error| raw(e.to_string());
                let hello = server::is_master(sid.clone(), state.clone()).await.map_err(|e| error_msg(&e))?;
                match detect_topology_kind(&hello).map_err(bad)? {
                    TopologyKind::Standalone => Ok(Topo::Standalone),
                    TopologyKind::ReplicaSet => {
                        let text = server::repl_set_status(sid, state).await.map_err(|e| error_msg(&e))?;
                        let (name, members) = parse_repl_set_status(&text).map_err(bad)?;
                        Ok(Topo::Replica(name, members))
                    }
                    TopologyKind::Mongos => {
                        let (shards, balancer) = tokio::join!(server::list_shards(sid.clone(), state.clone()), server::balancer_status(sid, state.clone()));
                        // Shards are the point of this view: their failure is an error; the balancer is optional.
                        let shards = parse_shard_list(&shards.map_err(|e| error_msg(&e))?).map_err(bad)?;
                        let balancer = balancer.ok().and_then(|b| parse_balancer_status(&b).ok());
                        Ok(Topo::Mongos(shards, balancer))
                    }
                }
            },
            move |ui, res: Result<Topo, Msg>| {
                {
                    let mut st = lock(&me.st);
                    let Some(t) = st.tabs.get_mut(&id) else { return };
                    t.topo_loading = false;
                    match res {
                        Ok(topo) => {
                            t.topo = Some(topo);
                            t.topo_error = None;
                        }
                        Err(m) => {
                            t.topo = None;
                            t.topo_error = Some(m);
                        }
                    }
                }
                me.push(ui);
            },
        );
    }

    /// Kill of a slow op from the Overview: through the destructive gate (typed opid on PROD).
    fn kill_slow(self: &Arc<Self>, i: usize) {
        let target = {
            let st = lock(&self.st);
            let id = st.shown.clone();
            id.and_then(|id| st.tabs.get(&id).and_then(|t| t.poller.slow.get(i).cloned()).map(|o| (id, o)))
        };
        let Some((id, op)) = target else { return };
        let Some(info) = self.sessions.session_info(&id) else { return };
        if info.read_only {
            return;
        }
        let opid = opid_text(&op.opid);
        let (mut ask, _) = Ask::policy(
            DestructiveOp::KillOp,
            &info.environment,
            &opid,
            msg("destructive_title_killOp", &[]),
            msg("destructive_irreversible", &[]),
            msg("destructive_action_killOp", &[]),
        );
        let who = if op.app_name.is_empty() { op.client.clone() } else { op.app_name.clone() };
        ask.detail = [format!("opid {opid}"), op.op.clone(), op.ns.clone(), who].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
        let me = self.clone();
        self.b.with_ui(|ui| {
            self.confirm.ask(ui, ask, move |_| {
                let (core, sid, oid) = (me.b.core.clone(), id.clone(), op.opid.clone());
                let me2 = me.clone();
                me.b.run(async move { server::kill_op(sid, to_core_opid(&oid), core.state::<AppState>()).await }, move |ui, res| {
                    match res {
                        Ok(()) => {
                            if let Some(t) = lock(&me2.st).tabs.get_mut(&id) {
                                t.poller.forget_slow(&op.opid);
                            }
                            me2.push(ui);
                        }
                        Err(e) => toasts::push(ui, ToastLevel::Error, error_msg(&e)),
                    }
                });
            })
        });
    }

    /// Kill from Current Operations (plain confirm), then reload the list.
    fn kill_op(self: &Arc<Self>, i: usize) {
        let target = {
            let st = lock(&self.st);
            let id = st.shown.clone();
            id.and_then(|id| st.tabs.get(&id).and_then(|t| t.ops.get(i).map(|o| o.opid)).map(|o| (id, o)))
        };
        let Some((id, opid)) = target else { return };
        if self.sessions.session_info(&id).is_none_or(|s| s.read_only) {
            return;
        }
        let text = num_text(opid);
        let ask = Ask {
            title: msg("current_ops_kill_title", &[]),
            message: msg("current_ops_kill_message", &[&text]),
            detail: String::new(),
            action: msg("current_ops_kill", &[]),
            expect: String::new(),
            prod: false,
        };
        let me = self.clone();
        self.b.with_ui(|ui| {
            self.confirm.ask(ui, ask, move |ui| {
                if let Some(t) = lock(&me.st).tabs.get_mut(&id) {
                    t.killing = Some(opid);
                }
                me.push(ui);
                let (core, sid, me2) = (me.b.core.clone(), id.clone(), me.clone());
                me.b.run(async move { server::kill_op(sid, server::OpId::Num(opid as i64), core.state::<AppState>()).await }, move |ui, res| {
                    if let Some(t) = lock(&me2.st).tabs.get_mut(&id) {
                        t.killing = None;
                        if let Err(e) = &res {
                            t.ops_error = Some(error_msg(e));
                        }
                    }
                    me2.push(ui);
                    if res.is_ok() {
                        me2.load_ops(id);
                    }
                });
            })
        });
    }

    /// Status bar: version + uptime of the focused live session, re-read every minute.
    fn status_tick(self: &Arc<Self>, now: Instant) {
        let active = self.sessions.active_session().filter(|s| s.live).map(|s| s.id);
        let fetch = {
            let mut st = lock(&self.st);
            let sb = &mut st.status;
            if sb.session != active {
                *sb = StatusBar { session: active.clone(), ..Default::default() };
            }
            let due = sb.at.is_none_or(|at| now.duration_since(at) >= STATUS_EVERY);
            match &active {
                Some(id) if due && !sb.busy => {
                    sb.busy = true;
                    sb.at = Some(now);
                    Some(id.clone())
                }
                _ => None,
            }
        };
        if let Some(id) = fetch {
            let (core, me, sid) = (self.b.core.clone(), self.clone(), id.clone());
            self.b.run(async move { server::server_metrics(sid, core.state::<AppState>()).await }, move |ui, res| {
                {
                    let mut st = lock(&me.st);
                    if st.status.session.as_deref() != Some(id.as_str()) {
                        return;
                    }
                    st.status.busy = false;
                    if let Ok(t) = &res {
                        st.status.clock = lumio_domain::local_time::server_local_time_ms(t).map(|ms| (ms, Instant::now()));
                    }
                    if let Some(s) = res.ok().and_then(|t| parse_sample(&t, epoch_ms())) {
                        st.status.version = s.version.unwrap_or_default();
                        st.status.uptime = Some((s.uptime, Instant::now()));
                    }
                }
                me.push_status(ui);
            });
        }
        self.b.with_ui(|ui| self.push_status(ui));
    }

    fn push_status(&self, ui: &AppWindow) {
        let st = lock(&self.st);
        let g = ui.global::<ServerUi>();
        g.set_status_version(st.status.version.as_str().into());
        let uptime = st.status.uptime.map(|(u, at)| format_uptime(Some(u + at.elapsed().as_secs_f64()))).unwrap_or_default();
        g.set_status_uptime(uptime.into());
        // Server time, advanced locally between reads, in the OS time zone.
        let clock = st.status.clock.map(|(ms, at)| {
            let now = ms + at.elapsed().as_millis() as i64;
            lumio_domain::local_time::format_local_clock(now, &crate::local_time::utc_offset_minutes)
        });
        g.set_status_time(clock.unwrap_or_default().into());
    }

    /// Pushes the shown Host tab to the window. UI thread only.
    pub fn push(&self, ui: &AppWindow) {
        let st = lock(&self.st);
        let Some(id) = st.shown.as_deref() else { return };
        let Some(t) = st.tabs.get(id) else { return };
        let info = self.sessions.session_info(id);
        let read_only = info.as_ref().is_some_and(|i| i.read_only);
        let g = ui.global::<HostUi>();
        g.set_section(t.section.as_str().into());
        if t.section == "users" || t.section == "roles" {
            self.users.push(ui);
        }
        g.set_title(info.as_ref().map_or_else(|| "—".into(), |i| i.label.clone()).into());
        g.set_uri(info.as_ref().map_or_else(|| "—".into(), |i| lumio_domain::uri::mask_uri(&i.uri)).into());
        g.set_read_only(read_only);

        // ---- overview ----
        let p = &t.poller;
        let health = p.health();
        g.set_health(health_msg(&health));
        g.set_tone(match health.tone {
            Tone::Ok => 0,
            Tone::Warn => 1,
            Tone::Error => 2,
        });
        g.set_interval(p.interval.map_or(0, |ms| ms as i32));
        let s = p.latest.as_ref();
        let facts: Vec<String> = [
            s.and_then(|s| s.version.clone()).or_else(|| t.info.as_ref().and_then(|i| i.version.clone())),
            t.info.as_ref().and_then(|i| i.storage_engine.clone()),
            s.and_then(|s| s.host.clone()).or_else(|| t.info.as_ref().and_then(|i| i.hostname.clone())),
        ]
        .into_iter()
        .flatten()
        .filter(|x| !x.is_empty())
        .collect();
        g.set_facts(facts.join(" · ").into());
        g.set_uptime(s.map(|s| format_uptime(Some(s.uptime))).unwrap_or_default().into());
        g.set_denied(!p.permitted);
        g.set_stale(p.stale);
        g.set_samples(p.series[CONNS].len() as i32);
        let r = p.rates.as_ref();
        let rate = |v: f64| format_count(Some(v.round()));
        g.set_ops_value(r.map_or_else(|| "—".into(), |r| rate(r.ops)).into());
        g.set_ops_path(sparkline_path(&p.series[OPS]).into());
        g.set_conns_value(s.map_or_else(|| "—".into(), |s| format_count(Some(s.conn_current))).into());
        let limit = s.map_or(0.0, |s| s.conn_current + s.conn_available);
        match s.filter(|_| limit > 0.0) {
            Some(s) => {
                let share = s.conn_current / limit;
                g.set_conns_limit(format_count(Some(limit)).into());
                g.set_conns_pct(format!("{}", (share * 100.0).round() as i64).into());
                g.set_conns_meter(share as f32);
            }
            None => {
                g.set_conns_limit("".into());
                g.set_conns_pct("".into());
                g.set_conns_meter(-1.0);
            }
        }
        g.set_conns_path(sparkline_path(&p.series[CONNS]).into());
        let bytes = |v: f64| format_bytes(Some(v.round()));
        g.set_net_value(r.map_or_else(|| "—".into(), |r| format!("{}/s", bytes(r.net_in_per_sec + r.net_out_per_sec))).into());
        g.set_net_in(r.map_or_else(String::new, |r| bytes(r.net_in_per_sec)).into());
        g.set_net_out(r.map_or_else(String::new, |r| bytes(r.net_out_per_sec)).into());
        g.set_net_path(sparkline_path(&p.series[NET]).into());
        g.set_mem_value(s.and_then(|s| s.mem_resident_mb).map_or_else(|| "—".into(), |mb| bytes(mb * 1024.0 * 1024.0)).into());
        g.set_mem_path(sparkline_path(&p.series[MEM]).into());
        g.set_threshold(p.threshold as i32);
        let slow: Vec<SlowRow> = p
            .slow
            .iter()
            .map(|o| SlowRow {
                opid: opid_text(&o.opid).into(),
                secs: num_text(o.secs).into(),
                op: o.op.as_str().into(),
                ns: o.ns.as_str().into(),
                who: if o.app_name.is_empty() { o.client.as_str().into() } else { o.app_name.as_str().into() },
            })
            .collect();
        g.set_slow(ModelRc::new(VecModel::from(slow)));
        g.set_profiler_shown(p.profiler.is_some());
        g.set_profiler_off(p.profiler.as_ref().is_some_and(|x| !x.enabled));
        let prof: Vec<ProfRow> = p
            .profiler
            .iter()
            .flat_map(|x| x.entries.iter())
            .map(|e| ProfRow {
                ms: num_text(e.millis).into(),
                op: e.op.as_str().into(),
                ns: e.ns.as_str().into(),
                plan: e.plan.as_str().into(),
                at: local_clock(e.ts).into(),
            })
            .collect();
        g.set_profiler(ModelRc::new(VecModel::from(prof)));

        // ---- details ----
        g.set_details(kv(t.info.as_ref().map(detail_rows).unwrap_or_default()));
        g.set_opcounters(kv(t.info.as_ref().map(|i| i.opcounters.iter().map(|(k, v)| (k.clone(), format_count(*v))).collect()).unwrap_or_default()));
        g.set_details_error(t.info_error.clone().unwrap_or_default());
        g.set_details_loading(t.info_loading);

        // ---- current ops ----
        let ops: Vec<TableRow> = t
            .ops
            .iter()
            .map(|o| {
                let own = o.app_name.as_deref() == Some(OWN_APP_NAME);
                let s = |v: &Option<String>| v.clone().unwrap_or_else(|| "—".into());
                row(
                    vec![num_text(o.opid), opt_num(o.secs_running), s(&o.op), s(&o.ns), s(&o.client), if own { String::new() } else { s(&o.app_name) }],
                    own,
                    own,
                    !read_only && t.killing != Some(o.opid),
                )
            })
            .collect();
        g.set_ops(ModelRc::new(VecModel::from(ops)));
        g.set_ops_loading(t.ops_loading);
        g.set_ops_loaded(t.ops_loaded);
        g.set_ops_error(t.ops_error.clone().unwrap_or_default());

        // ---- topology ----
        let (kind, name, balancer, rows) = match &t.topo {
            None => ("", String::new(), String::new(), Vec::new()),
            Some(Topo::Standalone) => ("standalone", String::new(), String::new(), Vec::new()),
            Some(Topo::Replica(name, members)) => {
                let rows = members
                    .iter()
                    .map(|m| {
                        let st = if m.state_str.is_empty() { "—".to_string() } else { m.state_str.clone() };
                        row(
                            vec![m.name.clone(), st, opt_num(m.health), opt_num(m.uptime), m.optime_date.clone().unwrap_or_else(|| "—".into()), opt_num(m.ping_ms)],
                            m.state_str == "PRIMARY",
                            m.is_self,
                            false,
                        )
                    })
                    .collect();
                ("replicaSet", name.clone(), String::new(), rows)
            }
            Some(Topo::Mongos(shards, bal)) => {
                let rows = shards.iter().map(|s| row(vec![s.id.clone(), s.host.clone(), if s.draining { "●".into() } else { "—".into() }], false, false, false)).collect();
                let mode = bal.as_ref().map(|b| b.mode.clone().unwrap_or_else(|| "—".into())).unwrap_or_default();
                ("mongos", String::new(), mode, rows)
            }
        };
        g.set_topo_kind(kind.into());
        g.set_topo_name(name.into());
        g.set_topo_balancer(balancer.into());
        g.set_topo_rows(ModelRc::new(VecModel::from(rows)));
        g.set_topo_loading(t.topo_loading);
        g.set_topo_error(t.topo_error.clone().unwrap_or_default());
    }
}

/// `HH:MM:SS` in the OS time zone ("—" for 0).
fn local_clock(ts_ms: f64) -> String {
    use chrono::TimeZone;
    if ts_ms <= 0.0 {
        return "—".into();
    }
    match chrono::Local.timestamp_millis_opt(ts_ms as i64) {
        chrono::LocalResult::Single(d) | chrono::LocalResult::Ambiguous(d, _) => d.format("%H:%M:%S").to_string(),
        chrono::LocalResult::None => "—".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumio_domain::server_health::Health;

    fn h(key: &'static str, params: &[(&'static str, &str)]) -> Health {
        Health { tone: Tone::Warn, key, params: params.iter().map(|(k, v)| (*k, v.to_string())).collect() }
    }

    #[test]
    fn health_messages_pick_the_singular_form_and_format_counts() {
        let m = health_msg(&h("health_slow_ops", &[("count", "1"), ("secs", "5")]));
        assert_eq!((m.key.as_str(), m.arg.as_str()), ("health_slow_ops_one", "5"));
        let m = health_msg(&h("health_slow_ops", &[("count", "3"), ("secs", "5")]));
        assert_eq!((m.key.as_str(), m.arg.as_str(), m.arg2.as_str()), ("health_slow_ops", "3", "5"));
        let m = health_msg(&h("health_stable", &[("ops", "12345"), ("conns", "7")]));
        assert_eq!((m.arg.as_str(), m.arg2.as_str()), ("12,345", "7"));
        let m = health_msg(&h("health_stable", &[("ops", "—"), ("conns", "—")]));
        assert_eq!(m.arg, "—");
    }

    #[test]
    fn permission_errors_are_recognized() {
        assert!(is_permission_error(&AppError::Query("not authorized on admin to execute command".into())));
        assert!(is_permission_error(&AppError::Query("Command failed: Unauthorized".into())));
        assert!(!is_permission_error(&AppError::Connection("timeout".into())));
    }

    #[test]
    fn numbers_print_like_js() {
        assert_eq!(num_text(3.0), "3");
        assert_eq!(num_text(0.5), "0.5");
        assert_eq!(opt_num(None), "—");
    }

    #[test]
    fn detail_rows_follow_the_legacy_table() {
        let info = parse_host_info(Some(r#"{"version":"8.0.4","uptime":3700,"mem":{"resident":12}}"#), r#"{"version":"8.0.4"}"#, None).unwrap();
        let rows = detail_rows(&info);
        assert_eq!(rows[0], ("version".to_string(), "8.0.4".to_string()));
        assert_eq!(rows[4].1, "1h 1m");
        assert_eq!(rows[7].1, "12 MB");
        assert_eq!(rows[8].1, "— MB");
    }
}

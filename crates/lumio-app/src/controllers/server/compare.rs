//! Compare / sync tab (port of `compareView.svelte.ts` + `CompareTab.svelte`): two collections on any
//! open sessions, a streamed comparison in the core (progress through a `Sink`), the differences paged
//! with a field diff, then a dry run and a real sync behind the destructive confirm. The core re-checks
//! every safety rule (read-only, PROD confirm, dry run of the exact plan within 10 minutes).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use lumio_core::compare::{DiffKind, DiffSummary, SyncCounts, SyncReport};
use lumio_core::services::compare::{compare_cancel, compare_dispose, compare_page, compare_start, sync_apply, CompareProgress, Direction, DiffRow, NsRef, SyncPlan};
use lumio_core::state::AppState;
use lumio_core::Sink;
use lumio_domain::compare::{parse_field_list, row_changes, Direction as DomainDirection};
use lumio_domain::confirm_policy::DestructiveOp;
use lumio_domain::doc::Doc;
use lumio_domain::doc_diff::ChangeKind;
use lumio_domain::stats::format_count;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::confirm::{Ask, Confirm};
use super::host::row;
use crate::bridge::{lock, Bridge};
use crate::controllers::sessions::Sessions;
use crate::msg::{error_msg, msg, raw};
use crate::{AppWindow, CompareUi, Msg, TableRow};

pub const PAGE_SIZE: u64 = 50;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Side {
    pub session: String,
    pub db: String,
    pub coll: String,
}

impl Side {
    fn ns(&self) -> NsRef {
        NsRef { session_id: self.session.clone(), db: self.db.clone(), coll: self.coll.clone() }
    }
    fn complete(&self) -> bool {
        !self.session.is_empty() && !self.db.trim().is_empty() && !self.coll.trim().is_empty()
    }
}

/// The open sessions with their databases and collections, in sidebar order.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    /// `(session id, label)`
    pub sessions: Vec<(String, String)>,
    /// session id → [(db, [coll])]
    pub tree: HashMap<String, Vec<(String, Vec<String>)>>,
}

impl Catalog {
    pub fn from_namespaces(list: Vec<(String, String, String, String)>) -> Catalog {
        let mut c = Catalog::default();
        for (sid, label, db, coll) in list {
            if !c.sessions.iter().any(|(s, _)| *s == sid) {
                c.sessions.push((sid.clone(), label));
            }
            let dbs = c.tree.entry(sid).or_default();
            match dbs.iter_mut().find(|(d, _)| *d == db) {
                Some((_, colls)) => colls.push(coll),
                None => dbs.push((db, vec![coll])),
            }
        }
        c
    }
    fn dbs(&self, sid: &str) -> Vec<String> {
        self.tree.get(sid).map(|d| d.iter().map(|(n, _)| n.clone()).collect()).unwrap_or_default()
    }
    fn colls(&self, sid: &str, db: &str) -> Vec<String> {
        self.tree.get(sid).and_then(|d| d.iter().find(|(n, _)| n == db)).map(|(_, c)| c.clone()).unwrap_or_default()
    }
}

/// Why the two sides cannot be compared, as a message key.
pub fn sides_error(src: &Side, dst: &Side, open: impl Fn(&str) -> bool) -> Option<&'static str> {
    if !src.complete() || !dst.complete() || !open(&src.session) || !open(&dst.session) {
        return Some("compare_err_pick_sides");
    }
    if src == dst {
        return Some("compare_err_same");
    }
    None
}

struct Tab {
    src: Side,
    dst: Side,
    key: String,
    filter: String,
    ignore: String,
    insert: bool,
    replace: bool,
    delete: bool,
    direction: Direction,
    comparing: bool,
    read: u64,
    error: Option<Msg>,
    summary: Option<DiffSummary>,
    kind: DiffKind,
    page: u64,
    rows: Vec<DiffRow>,
    total: u64,
    selected: Option<usize>,
    loading_page: bool,
    page_gen: u64,
    /// `(plan hash, planned writes)` of the last dry run.
    dry: Option<(String, SyncCounts)>,
    syncing: &'static str,
    written: u64,
    report: Option<SyncReport>,
    sync_error: Option<Msg>,
}

impl Tab {
    fn new(src: Side) -> Tab {
        Tab {
            dst: Side { session: src.session.clone(), db: src.db.clone(), coll: String::new() },
            src,
            key: "_id".into(),
            filter: String::new(),
            ignore: String::new(),
            insert: true,
            replace: true,
            delete: false,
            direction: Direction::SrcToDst,
            comparing: false,
            read: 0,
            error: None,
            summary: None,
            kind: DiffKind::Different,
            page: 0,
            rows: Vec::new(),
            total: 0,
            selected: None,
            loading_page: false,
            page_gen: 0,
            dry: None,
            syncing: "",
            written: 0,
            report: None,
            sync_error: None,
        }
    }

    pub fn plan(&self) -> SyncPlan {
        let key = self.key.trim();
        SyncPlan {
            src: self.src.ns(),
            dst: self.dst.ns(),
            key: if key.is_empty() { "_id".into() } else { key.into() },
            filter: (!self.filter.trim().is_empty()).then(|| self.filter.clone()),
            ignore_fields: parse_field_list(&self.ignore),
            insert_missing: self.insert,
            replace_different: self.replace,
            delete_extra: self.delete,
            direction: self.direction,
        }
    }

    fn target(&self) -> &Side {
        match self.direction {
            Direction::SrcToDst => &self.dst,
            Direction::DstToSrc => &self.src,
        }
    }

    fn source(&self) -> &Side {
        match self.direction {
            Direction::SrcToDst => &self.src,
            Direction::DstToSrc => &self.dst,
        }
    }

    /// The last dry run counts for the current plan.
    fn dry_planned(&self) -> Option<&SyncCounts> {
        let hash = self.plan().hash();
        self.dry.as_ref().filter(|(h, _)| *h == hash).map(|(_, c)| c)
    }
}

fn compare_id(id: u64) -> String {
    format!("compare-{id}")
}

fn pretty_json(text: &str) -> String {
    serde_json::from_str::<serde_json::Value>(text).and_then(|v| serde_json::to_string_pretty(&v)).unwrap_or_else(|_| text.to_string())
}

fn value_text(v: Option<&serde_json::Value>) -> String {
    v.map(|v| serde_json::to_string(v).unwrap_or_default()).unwrap_or_default()
}

fn key_text(key: &str) -> String {
    serde_json::from_str::<serde_json::Value>(key).map(|v| lumio_domain::compare::format_key(&v)).unwrap_or_else(|_| key.to_string())
}

/// `(field-change rows, whole document, note)` of a difference row in `direction`.
pub fn row_detail(r: &DiffRow, direction: Direction) -> (Vec<Vec<String>>, String, Msg) {
    let parse = |t: &Option<String>| t.as_deref().and_then(|t| serde_json::from_str::<Doc>(t).ok());
    match r.kind {
        DiffKind::OnlySrc => match &r.src {
            Some(d) => (vec![], pretty_json(d), Msg::default()),
            None => (vec![], String::new(), msg("compare_gone", &[])),
        },
        DiffKind::OnlyDst => match &r.dst {
            Some(d) => (vec![], pretty_json(d), Msg::default()),
            None => (vec![], String::new(), msg("compare_gone", &[])),
        },
        _ => {
            let (Some(s), Some(d)) = (parse(&r.src), parse(&r.dst)) else {
                return (vec![], String::new(), msg("compare_gone", &[]));
            };
            let dir = match direction {
                Direction::SrcToDst => DomainDirection::SrcToDst,
                Direction::DstToSrc => DomainDirection::DstToSrc,
            };
            let rows: Vec<Vec<String>> = row_changes(Some(&s), Some(&d), dir)
                .into_iter()
                .map(|c| {
                    let after = if c.kind == ChangeKind::Removed { "∅".to_string() } else { value_text(c.after.as_ref()) };
                    vec![c.path, value_text(c.before.as_ref()), after]
                })
                .collect();
            let note = if rows.is_empty() { msg("compare_no_field_changes", &[]) } else { Msg::default() };
            (rows, String::new(), note)
        }
    }
}

#[derive(Default)]
struct State {
    tabs: HashMap<u64, Tab>,
    shown: Option<u64>,
    catalog: Catalog,
}

pub struct Compare {
    b: Bridge,
    sessions: Arc<Sessions>,
    confirm: Arc<Confirm>,
    jobs: Arc<super::jobs::Jobs>,
    st: Mutex<State>,
}

const KINDS: [DiffKind; 3] = [DiffKind::Different, DiffKind::OnlySrc, DiffKind::OnlyDst];

impl Compare {
    pub fn new(b: Bridge, sessions: Arc<Sessions>, confirm: Arc<Confirm>, jobs: Arc<super::jobs::Jobs>) -> Arc<Compare> {
        Arc::new(Compare { b, sessions, confirm, jobs, st: Mutex::new(State::default()) })
    }

    /// Lists a running compare / sync of tab `id` in the status bar, cancellable from there.
    fn register_job(self: &Arc<Self>, id: u64, label: String) -> u64 {
        let core = self.b.core.clone();
        let rt = self.b.clone();
        self.jobs.register(
            label,
            Some(Box::new(move || {
                let core = core.clone();
                rt.run(async move { compare_cancel(compare_id(id), core.state::<AppState>()).await }, |_, _| {});
            })),
        )
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<CompareUi>();
        let me = self.clone();
        g.on_pick(move |side, level, index| me.pick(side.as_str(), level, index));
        let me = self.clone();
        g.on_options_changed(move || {
            me.read_inputs();
            me.b.with_ui(|ui| me.push(ui));
        });
        let me = self.clone();
        g.on_run(move || me.run());
        let me = self.clone();
        g.on_cancel(move || me.cancel());
        let me = self.clone();
        g.on_show_kind(move |i| {
            me.edit(|t| {
                t.kind = KINDS[i.clamp(0, 2) as usize];
                t.page = 0;
            });
            me.load_page();
        });
        let me = self.clone();
        g.on_prev_page(move || me.go(-1));
        let me = self.clone();
        g.on_next_page(move || me.go(1));
        let me = self.clone();
        g.on_select(move |i| me.edit(|t| t.selected = usize::try_from(i).ok()));
        let me = self.clone();
        g.on_reverse(move || {
            me.read_inputs();
            me.edit(|t| {
                t.direction = match t.direction {
                    Direction::SrcToDst => Direction::DstToSrc,
                    Direction::DstToSrc => Direction::SrcToDst,
                }
            })
        });
        let me = self.clone();
        g.on_dry_run(move || me.sync(true));
        let me = self.clone();
        g.on_apply(move || me.ask_apply());
    }

    /// A new Compare tab with `src` prefilled; returns its id.
    pub fn open(&self, id: u64, src: Side) {
        lock(&self.st).tabs.entry(id).or_insert_with(|| Tab::new(src));
    }

    pub fn show(&self, id: Option<u64>) {
        let catalog = Catalog::from_namespaces(self.sessions.palette_namespaces());
        let mut st = lock(&self.st);
        st.shown = id;
        st.catalog = catalog;
    }

    pub fn close(&self, id: u64) {
        let mut st = lock(&self.st);
        if st.shown == Some(id) {
            st.shown = None;
        }
        if st.tabs.remove(&id).is_some() {
            let core = self.b.core.clone();
            self.b.run(async move { compare_dispose(compare_id(id), core.state::<AppState>()).await }, |_, _| {});
        }
    }

    /// The title detail of tab `id` ("Compare orders").
    pub fn coll_of(&self, id: u64) -> String {
        lock(&self.st).tabs.get(&id).map(|t| t.src.coll.clone()).unwrap_or_default()
    }

    fn edit(self: &Arc<Self>, f: impl FnOnce(&mut Tab)) {
        {
            let mut st = lock(&self.st);
            let Some(id) = st.shown else { return };
            let Some(t) = st.tabs.get_mut(&id) else { return };
            f(t);
        }
        self.b.with_ui(|ui| self.push(ui));
    }

    /// Copies the typed fields of the window into the shown tab.
    fn read_inputs(&self) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<CompareUi>();
        let mut st = lock(&self.st);
        let Some(id) = st.shown else { return };
        let Some(t) = st.tabs.get_mut(&id) else { return };
        t.key = g.get_key().to_string();
        t.filter = g.get_filter().to_string();
        t.ignore = g.get_ignore().to_string();
        t.insert = g.get_insert_missing();
        t.replace = g.get_replace_different();
        t.delete = g.get_delete_extra();
    }

    fn pick(self: &Arc<Self>, side: &str, level: i32, index: i32) {
        let Ok(index) = usize::try_from(index) else { return };
        {
            let mut st = lock(&self.st);
            let Some(id) = st.shown else { return };
            let catalog = st.catalog.clone();
            let Some(t) = st.tabs.get_mut(&id) else { return };
            let s = if side == "dst" { &mut t.dst } else { &mut t.src };
            match level {
                0 => {
                    let Some((sid, _)) = catalog.sessions.get(index) else { return };
                    *s = Side { session: sid.clone(), ..Default::default() };
                }
                1 => {
                    let Some(db) = catalog.dbs(&s.session).get(index).cloned() else { return };
                    s.db = db;
                    s.coll.clear();
                }
                _ => {
                    let Some(c) = catalog.colls(&s.session, &s.db).get(index).cloned() else { return };
                    s.coll = c;
                }
            }
        }
        self.read_inputs();
        self.b.with_ui(|ui| self.push(ui));
    }

    fn open_session(&self, id: &str) -> bool {
        self.sessions.session_info(id).is_some_and(|i| i.live)
    }

    fn run(self: &Arc<Self>) {
        self.read_inputs();
        let (id, plan) = {
            let mut st = lock(&self.st);
            let Some(id) = st.shown else { return };
            let Some(t) = st.tabs.get_mut(&id) else { return };
            let bad = sides_error(&t.src, &t.dst, |s| self.open_session(s));
            t.error = bad.map(|k| msg(k, &[]));
            if bad.is_some() || t.comparing {
                drop(st);
                self.b.with_ui(|ui| self.push(ui));
                return;
            }
            t.comparing = true;
            t.read = 0;
            t.summary = None;
            t.rows.clear();
            t.total = 0;
            t.selected = None;
            (id, t.plan())
        };
        self.b.with_ui(|ui| self.push(ui));
        let job = self.register_job(id, format!("{} ⇄ {}.{}", plan.src.coll, plan.dst.db, plan.dst.coll));
        let me = self.clone();
        let progress = Sink::new(move |p: CompareProgress| {
            let me = me.clone();
            let _ = me.b.ui.clone().upgrade_in_event_loop(move |ui| {
                if let Some(t) = lock(&me.st).tabs.get_mut(&id) {
                    t.read = p.read;
                }
                me.jobs.progress(job, format_count(Some(p.read as f64)));
                me.push_if_shown(&ui, id);
            });
        });
        let (core, me) = (self.b.core.clone(), self.clone());
        self.b.run(
            async move {
                compare_start(compare_id(id), plan.src, plan.dst, Some(plan.key), plan.filter, plan.ignore_fields, progress, core.state::<AppState>()).await
            },
            move |ui, res| {
                let cancelled = matches!(&res, Err(e) if e.to_string().contains("cancelled"));
                me.jobs.finish(job, if res.is_ok() { "done" } else if cancelled { "cancelled" } else { "failed" }, true);
                let load = {
                    let mut st = lock(&me.st);
                    let Some(t) = st.tabs.get_mut(&id) else { return };
                    t.comparing = false;
                    match res {
                        Ok(s) => {
                            t.kind = if s.different > 0 {
                                DiffKind::Different
                            } else if s.only_src > 0 {
                                DiffKind::OnlySrc
                            } else if s.only_dst > 0 {
                                DiffKind::OnlyDst
                            } else {
                                DiffKind::Different
                            };
                            t.page = 0;
                            t.summary = Some(s);
                            true
                        }
                        Err(e) => {
                            t.error = Some(error_msg(&e));
                            false
                        }
                    }
                };
                me.push_if_shown(ui, id);
                if load {
                    me.load_page_of(id);
                }
            },
        );
    }

    fn go(self: &Arc<Self>, delta: i64) {
        let ok = {
            let mut st = lock(&self.st);
            let Some(id) = st.shown else { return };
            let Some(t) = st.tabs.get_mut(&id) else { return };
            let next = t.page as i64 + delta;
            if next < 0 || next as u64 * PAGE_SIZE >= t.total {
                false
            } else {
                t.page = next as u64;
                true
            }
        };
        if ok {
            self.load_page();
        }
    }

    fn load_page(self: &Arc<Self>) {
        if let Some(id) = lock(&self.st).shown {
            self.load_page_of(id);
        }
    }

    fn load_page_of(self: &Arc<Self>, id: u64) {
        let (kind, skip, generation) = {
            let mut st = lock(&self.st);
            let Some(t) = st.tabs.get_mut(&id) else { return };
            if t.summary.is_none() {
                return;
            }
            t.loading_page = true;
            t.page_gen += 1;
            (t.kind, t.page * PAGE_SIZE, t.page_gen)
        };
        self.b.with_ui(|ui| self.push_if_shown(ui, id));
        let (core, me) = (self.b.core.clone(), self.clone());
        self.b.run(async move { compare_page(compare_id(id), kind, skip, PAGE_SIZE, core.state::<AppState>()).await }, move |ui, res| {
            {
                let mut st = lock(&me.st);
                let Some(t) = st.tabs.get_mut(&id) else { return };
                if t.page_gen != generation {
                    return;
                }
                t.loading_page = false;
                match res {
                    Ok(p) => {
                        t.rows = p.rows;
                        t.total = p.total;
                        t.selected = (!t.rows.is_empty()).then_some(0);
                    }
                    Err(e) => t.error = Some(error_msg(&e)),
                }
            }
            me.push_if_shown(ui, id);
        });
    }

    fn cancel(&self) {
        let Some(id) = lock(&self.st).shown else { return };
        let core = self.b.core.clone();
        self.b.run(async move { compare_cancel(compare_id(id), core.state::<AppState>()).await }, |_, _| {});
    }

    /// Dry run (`dry`) or the confirmed real sync of the current plan.
    fn sync(self: &Arc<Self>, dry: bool) {
        self.read_inputs();
        let Some(id) = lock(&self.st).shown else { return };
        self.sync_tab(id, dry, None);
    }

    fn sync_tab(self: &Arc<Self>, id: u64, dry: bool, expect_hash: Option<String>) {
        let plan = {
            let mut st = lock(&self.st);
            let Some(t) = st.tabs.get_mut(&id) else { return };
            let read_only = self.sessions.session_info(&t.target().session).is_some_and(|i| i.read_only);
            let plan = t.plan();
            let bad = sides_error(&t.src, &t.dst, |s| self.open_session(s))
                .or(read_only.then_some("compare_err_read_only"))
                .or(expect_hash.as_ref().filter(|h| **h != plan.hash()).map(|_| "compare_err_plan_changed"));
            t.sync_error = bad.map(|k| msg(k, &[]));
            if bad.is_some() || !t.syncing.is_empty() {
                drop(st);
                self.b.with_ui(|ui| self.push_if_shown(ui, id));
                return;
            }
            t.syncing = if dry { "dry" } else { "apply" };
            t.written = 0;
            if !dry {
                t.report = None;
            }
            plan
        };
        self.b.with_ui(|ui| self.push_if_shown(ui, id));
        let (to_db, to_coll) = { let (_, to) = plan.ends(); (to.db.clone(), to.coll.clone()) };
        let job = self.register_job(id, format!("{} → {to_db}.{to_coll}", if dry { "dry run" } else { "sync" }));
        let me = self.clone();
        let progress = Sink::new(move |p: CompareProgress| {
            let me = me.clone();
            let _ = me.b.ui.clone().upgrade_in_event_loop(move |ui| {
                if let Some(t) = lock(&me.st).tabs.get_mut(&id) {
                    t.written = p.written;
                }
                me.jobs.progress(job, format_count(Some(p.written as f64)));
                me.push_if_shown(&ui, id);
            });
        });
        let hash = plan.hash();
        let (core, me) = (self.b.core.clone(), self.clone());
        self.b.run(async move { sync_apply(compare_id(id), plan, dry, !dry, progress, core.state::<AppState>()).await }, move |ui, res| {
            let state = match &res {
                Ok(r) if r.cancelled => "cancelled",
                Ok(_) => "done",
                Err(_) => "failed",
            };
            me.jobs.finish(job, state, true);
            {
                let mut st = lock(&me.st);
                let Some(t) = st.tabs.get_mut(&id) else { return };
                t.syncing = "";
                match res {
                    Ok(r) if dry => {
                        t.dry = (!r.cancelled).then(|| (hash, r.planned.clone()));
                    }
                    Ok(r) => {
                        t.dry = None;
                        t.report = Some(r);
                    }
                    Err(e) => {
                        t.sync_error = Some(error_msg(&e));
                        if !dry {
                            t.dry = None; // the core consumed (or rejected) it: a new dry run is needed
                        }
                    }
                }
            }
            me.push_if_shown(ui, id);
        });
    }

    fn ask_apply(self: &Arc<Self>) {
        self.read_inputs();
        let Some(ui) = self.b.ui.upgrade() else { return };
        let (id, hash, env, to, detail) = {
            let st = lock(&self.st);
            let Some(id) = st.shown else { return };
            let Some(t) = st.tabs.get(&id) else { return };
            let Some(planned) = t.dry_planned() else { return };
            let total = planned.insert + planned.replace + planned.delete;
            let to_info = self.sessions.session_info(&t.target().session);
            if total == 0 || to_info.as_ref().is_some_and(|i| i.read_only) || !t.syncing.is_empty() || t.comparing {
                return;
            }
            let label = |s: &Side| self.sessions.session_info(&s.session).map(|i| i.label).unwrap_or_else(|| s.session.clone());
            let side = |s: &Side| format!("{} {}.{}", label(s), s.db, s.coll);
            let detail = format!("{} → {} · +{} ~{} −{}", side(t.source()), side(t.target()), planned.insert, planned.replace, planned.delete);
            (id, t.plan().hash(), to_info.map(|i| i.environment).unwrap_or_default(), t.target().coll.clone(), detail)
        };
        let (mut ask, _) = Ask::policy(
            DestructiveOp::Sync,
            &env,
            &to,
            msg("destructive_title_sync", &[]),
            msg("destructive_irreversible", &[]),
            msg("destructive_action_sync", &[]),
        );
        ask.detail = detail;
        let me = self.clone();
        self.confirm.ask(&ui, ask, move |_| me.sync_tab(id, false, Some(hash)));
    }

    fn push_if_shown(&self, ui: &AppWindow, id: u64) {
        if lock(&self.st).shown == Some(id) {
            self.push(ui);
        }
    }

    /// Pushes the shown tab. UI thread only.
    pub fn push(&self, ui: &AppWindow) {
        let g = ui.global::<CompareUi>();
        let st = lock(&self.st);
        let Some(id) = st.shown else { return };
        let Some(t) = st.tabs.get(&id) else { return };
        let c = &st.catalog;
        let strings = |v: Vec<String>| ModelRc::new(VecModel::from(v.into_iter().map(SharedString::from).collect::<Vec<_>>()));
        let pos = |v: &[String], x: &str| v.iter().position(|s| s == x).map_or(-1, |i| i as i32);
        g.set_sessions(strings(c.sessions.iter().map(|(_, l)| l.clone()).collect()));
        let sids: Vec<String> = c.sessions.iter().map(|(s, _)| s.clone()).collect();
        for (side, s) in [("src", &t.src), ("dst", &t.dst)] {
            let dbs = c.dbs(&s.session);
            let colls = c.colls(&s.session, &s.db);
            let (si, di, ci) = (pos(&sids, &s.session), pos(&dbs, &s.db), pos(&colls, &s.coll));
            if side == "src" {
                g.set_src_dbs(strings(dbs));
                g.set_src_colls(strings(colls));
                g.set_src_session(si);
                g.set_src_db(di);
                g.set_src_coll(ci);
            } else {
                g.set_dst_dbs(strings(dbs));
                g.set_dst_colls(strings(colls));
                g.set_dst_session(si);
                g.set_dst_db(di);
                g.set_dst_coll(ci);
            }
        }
        g.set_key(t.key.as_str().into());
        g.set_filter(t.filter.as_str().into());
        g.set_ignore(t.ignore.as_str().into());
        g.set_insert_missing(t.insert);
        g.set_replace_different(t.replace);
        g.set_delete_extra(t.delete);
        g.set_comparing(t.comparing);
        g.set_read_count(format_count(Some(t.read as f64)).into());
        g.set_error(t.error.clone().unwrap_or_default());
        let s = t.summary.clone().unwrap_or_default();
        let n = |v: u64| v.min(i32::MAX as u64) as i32;
        g.set_has_summary(t.summary.is_some());
        g.set_only_src(n(s.only_src));
        g.set_only_dst(n(s.only_dst));
        g.set_different(n(s.different));
        g.set_same(n(s.same));
        g.set_truncated(s.truncated);
        g.set_kind(KINDS.iter().position(|k| *k == t.kind).unwrap_or(0) as i32);
        let rows: Vec<TableRow> = t.rows.iter().map(|r| row(vec![key_text(&r.key)], false, false, false)).collect();
        g.set_rows(ModelRc::new(VecModel::from(rows)));
        g.set_page(t.page as i32 + 1);
        g.set_pages(((t.total.div_ceil(PAGE_SIZE)).max(1)) as i32);
        g.set_loading_page(t.loading_page);
        g.set_selected(t.selected.map_or(-1, |i| i as i32));
        match t.selected.and_then(|i| t.rows.get(i)) {
            Some(r) => {
                let (changes, doc, note) = row_detail(r, t.direction);
                g.set_has_detail(true);
                g.set_changes(ModelRc::new(VecModel::from(changes.into_iter().map(|c| row(c, false, false, false)).collect::<Vec<_>>())));
                g.set_detail_doc(doc.into());
                g.set_detail_note(note);
            }
            None => {
                g.set_has_detail(false);
                g.set_changes(ModelRc::default());
                g.set_detail_doc("".into());
                g.set_detail_note(Msg::default());
            }
        }

        let to = t.target();
        let info = self.sessions.session_info(&to.session);
        g.set_reversed(t.direction == Direction::DstToSrc);
        g.set_writes_into(if to.complete() {
            format!("{} {}.{}", info.as_ref().map(|i| i.label.as_str()).unwrap_or_default(), to.db, to.coll).into()
        } else {
            "—".into()
        });
        g.set_target_prod(info.as_ref().is_some_and(|i| i.environment == "prod"));
        let read_only = info.as_ref().is_some_and(|i| i.read_only);
        g.set_target_read_only(read_only);
        let planned = t.dry_planned().cloned();
        g.set_has_dry(planned.is_some());
        let p = planned.clone().unwrap_or_default();
        g.set_dry_insert(n(p.insert));
        g.set_dry_replace(n(p.replace));
        g.set_dry_delete(n(p.delete));
        g.set_can_apply(planned.is_some_and(|p| p.insert + p.replace + p.delete > 0) && !read_only && t.syncing.is_empty() && !t.comparing);
        g.set_syncing(t.syncing.into());
        g.set_sync_written(format_count(Some(t.written as f64)).into());
        g.set_has_report(t.report.is_some());
        let r = t.report.clone().unwrap_or_default();
        g.set_rep_insert(n(r.applied.insert));
        g.set_rep_replace(n(r.applied.replace));
        g.set_rep_delete(n(r.applied.delete));
        g.set_rep_failed(n(r.failed));
        g.set_rep_skipped(n(r.skipped));
        g.set_rep_conflicts(n(r.type_conflicts));
        g.set_rep_cancelled(r.cancelled);
        g.set_sync_error(t.sync_error.clone().unwrap_or_else(|| r.errors.first().map(|e| raw(e.as_str())).unwrap_or_default()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn side(s: &str, db: &str, coll: &str) -> Side {
        Side { session: s.into(), db: db.into(), coll: coll.into() }
    }

    #[test]
    fn sides_must_be_complete_open_and_different() {
        let open = |s: &str| s != "gone";
        assert_eq!(sides_error(&side("a", "shop", "o"), &side("a", "shop", ""), open), Some("compare_err_pick_sides"));
        assert_eq!(sides_error(&side("gone", "shop", "o"), &side("a", "shop", "p"), open), Some("compare_err_pick_sides"));
        assert_eq!(sides_error(&side("a", "shop", "o"), &side("a", "shop", "o"), open), Some("compare_err_same"));
        assert_eq!(sides_error(&side("a", "shop", "o"), &side("b", "shop", "o"), open), None);
    }

    #[test]
    fn catalog_groups_namespaces_by_session_and_database() {
        let c = Catalog::from_namespaces(vec![
            ("s1".into(), "Local".into(), "shop".into(), "orders".into()),
            ("s1".into(), "Local".into(), "shop".into(), "users".into()),
            ("s1".into(), "Local".into(), "logs".into(), "x".into()),
            ("s2".into(), "Prod".into(), "shop".into(), "orders".into()),
        ]);
        assert_eq!(c.sessions, [("s1".to_string(), "Local".to_string()), ("s2".into(), "Prod".into())]);
        assert_eq!(c.dbs("s1"), ["shop", "logs"]);
        assert_eq!(c.colls("s1", "shop"), ["orders", "users"]);
        assert!(c.colls("s3", "shop").is_empty());
    }

    #[test]
    fn a_dry_run_only_counts_for_the_exact_plan() {
        let mut t = Tab::new(side("a", "shop", "o"));
        t.dst.coll = "p".into();
        t.dry = Some((t.plan().hash(), SyncCounts { insert: 1, replace: 0, delete: 0 }));
        assert!(t.dry_planned().is_some());
        t.delete = true;
        assert!(t.dry_planned().is_none(), "flags changed");
        t.delete = false;
        t.direction = Direction::DstToSrc;
        assert!(t.dry_planned().is_none(), "direction changed");
        assert_eq!(t.target(), &side("a", "shop", "o"));
    }

    #[test]
    fn row_detail_shows_field_changes_or_the_lone_document() {
        let r = DiffRow { kind: DiffKind::Different, key: "1".into(), src: Some(r#"{"_id":1,"a":1}"#.into()), dst: Some(r#"{"_id":1,"a":2,"b":3}"#.into()) };
        let (rows, doc, note) = row_detail(&r, Direction::SrcToDst);
        assert_eq!(rows, [vec!["a".to_string(), "2".into(), "1".into()], vec!["b".into(), "3".into(), "∅".into()]]);
        assert!(doc.is_empty() && note.key.is_empty());
        let gone = DiffRow { src: None, ..r.clone() };
        assert_eq!(row_detail(&gone, Direction::SrcToDst).2.key, "compare_gone");
        let only = DiffRow { kind: DiffKind::OnlySrc, key: "2".into(), src: Some(r#"{"_id":2}"#.into()), dst: None };
        assert!(row_detail(&only, Direction::SrcToDst).1.contains("\"_id\": 2"));
    }
}

//! Export wizard (port of `ExportWizard.svelte` + stores `exportJob`, `exportRequest`): pick
//! collections of a session and export each to `<folder>/<db>.<coll>.<ext>`, or export one
//! collection (with a filter / sort / column choice from the collection tab) to a file. JSON, CSV,
//! BSON or SQL; optional `.metadata.json` sidecar (indexes + options); progress; cancel.
//!
//! The wizard starts from last time's format and metadata choice (prefs keys `export-format` =
//! json | csv | bson | sql, `export-include-metadata` = "true" / "false"), saved when an export
//! starts. In-memory exports (query results without a source collection) write the rows
//! the caller holds: JSON / CSV / SQL, no BSON, no metadata. Query exports (a query tab's paged
//! result) stream the run's find / pipeline to the file: no metadata.

/// Prefs key of the last export format.
pub const EXPORT_FORMAT_KEY: &str = "export-format";
/// Prefs key of the last "include metadata" choice.
pub const EXPORT_METADATA_KEY: &str = "export-include-metadata";

/// The file text of an in-memory export: CSV, SQL (table = `coll`) or
/// an Extended JSON array (also for any other format: BSON is not offered for rows in memory).
pub fn memory_text(format: &str, docs: &[lumio_domain::doc::Doc], coll: &str) -> String {
    use lumio_domain::exporter::{to_csv, to_json_array, to_sql};
    match format {
        "csv" => to_csv(docs),
        "sql" => to_sql(docs, coll),
        _ => to_json_array(docs),
    }
}

/// A known format, else JSON.
pub fn saved_format(v: Option<&str>) -> &'static str {
    match v {
        Some("csv") => "csv",
        Some("bson") => "bson",
        Some("sql") => "sql",
        _ => "json",
    }
}

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use lumio_core::error::AppError;
use lumio_core::services::import_export::{self as ie, ExportProgress, ExportSource};
use lumio_core::services::{index, stats};
use lumio_core::state::AppState;
use lumio_core::{Core, Sink};
use lumio_domain::collection_metadata::{build_metadata_bundle, metadata_path_for};
use lumio_domain::doc::Doc;
use lumio_domain::export_plan::{aggregate_progress, build_export_projection, build_targets, count_lossy_export_fields, export_file_name, filter_pick_tree, matches_filter, pick_columns, target_key, ExportColumn, LossyFormat, PickDb, ProgressRow};
use lumio_domain::extjson::BsonType;
use slint::{ComponentHandle, ModelRc, VecModel};

use super::{picker, Docs};
use crate::bridge::lock;
use crate::msg::{error_msg, msg};
use crate::{AppWindow, ExportRow, ExportUi, Msg, PickRow};

/// A column offered by a scoped export (from the collection tab's grid).
#[derive(Debug, Clone)]
pub struct ColumnChoice {
    pub path: String,
    pub visible: bool,
    pub ty: Option<BsonType>,
}

/// One collection exported with a filter / sort (the collection tab's view).
#[derive(Debug, Clone)]
pub struct Scope {
    pub db: String,
    pub coll: String,
    pub filter: String,
    pub sort: Option<String>,
    pub columns: Vec<ColumnChoice>,
    /// Line shown under the title (already translated by the caller, or empty).
    pub summary: String,
}

#[derive(Clone)]
struct Job {
    db: String,
    coll: String,
    status: &'static str,
    done: u64,
    total: Option<u64>,
    error: Option<Msg>,
}

pub struct ExportState {
    session: String,
    scope: Option<Scope>,
    dbs: Vec<PickDb>,
    checked: HashSet<String>,
    query: String,
    /// Scoped mode: the checked column paths.
    columns_checked: HashSet<String>,
    phase: &'static str,
    jobs: Arc<Mutex<Vec<Job>>>,
    cancel: Arc<AtomicBool>,
    error: Option<Msg>,
    /// Rows shown in the picker (pick: db/coll keys; scoped: column paths).
    shown: Vec<(i32, String, String)>,
    /// The dialog was hidden with "Run in background" while this run goes on.
    background: Arc<AtomicBool>,
    /// Scoped export of rows in memory (no query): the rows.
    memory: Option<Arc<Vec<Doc>>>,
    /// Scoped export of a query tab's result: its find / pipeline (else the scope's filter / sort).
    source: Option<ExportSource>,
}

impl ExportState {
    pub(crate) fn is_running(&self) -> bool {
        self.phase == "running"
    }
}

fn ext_of(format: &str) -> &'static str {
    match format {
        "csv" => "csv",
        "bson" => "bson",
        "sql" => "sql",
        _ => "json",
    }
}

#[allow(clippy::too_many_arguments)]
async fn export_one(core: &Core, format: &str, session: &str, db: &str, coll: &str, source: ExportSource, path: String, sink: Sink<ExportProgress>) -> Result<u64, AppError> {
    let (s, d, c, st) = (session.to_string(), db.to_string(), coll.to_string(), core.state::<AppState>());
    match format {
        "csv" => ie::export_csv_progress(s, d, c, source, path, sink, st).await,
        "bson" => ie::export_bson_progress(s, d, c, source, path, sink, st).await,
        "sql" => ie::export_sql_progress(s, d, c, source, path, sink, st).await,
        _ => ie::export_json_progress(s, d, c, source, path, sink, st).await,
    }
}

/// A query export's source with the unchecked columns dropped from every row: client-side, as the
/// query's own projection or pipeline cannot be combined with an exclusion projection.
pub fn query_source(source: &ExportSource, all: &[&str], selected: &[&str]) -> ExportSource {
    let omit = all.iter().filter(|p| !selected.contains(*p)).map(|p| p.to_string()).collect();
    ExportSource { omit, ..source.clone() }
}

async fn write_metadata(core: &Core, session: &str, db: &str, coll: &str, path: &str) -> Result<(), String> {
    let idx = index::list_indexes(session.into(), db.into(), coll.into(), core.state::<AppState>()).await.map_err(|e| e.to_string())?;
    let opts = stats::coll_options(session.into(), db.into(), coll.into(), core.state::<AppState>()).await.map_err(|e| e.to_string())?;
    let bundle = build_metadata_bundle(&idx, &opts).map_err(|e| e.to_string())?;
    ie::write_text_file(metadata_path_for(path), bundle).map_err(|e| e.to_string())
}

impl Docs {
    /// Export collections of `session` (pick mode); `pre_checked`: `(db, coll)` ticked at start.
    pub fn open_export(self: &Arc<Self>, session: &str, pre_checked: &[(String, String)]) {
        let mut dbs: Vec<PickDb> = Vec::new();
        for (s, _, d, c) in self.sessions.palette_namespaces() {
            if s != session {
                continue;
            }
            match dbs.iter_mut().find(|p| p.name == d) {
                Some(p) => p.collections.push(c),
                None => dbs.push(PickDb { name: d, collections: vec![c] }),
            }
        }
        let checked = pre_checked.iter().map(|(d, c)| target_key(d, c)).collect();
        self.open_export_with(session, None, dbs, checked, None, None);
    }

    /// Export one collection with the collection tab's filter / sort / columns (scoped mode).
    pub fn open_export_scoped(self: &Arc<Self>, session: &str, scope: Scope) {
        self.open_export_with(session, Some(scope), Vec::new(), HashSet::new(), None, None);
    }

    /// Export a query tab's whole result: `source` (its find / pipeline, skip and projection) is
    /// streamed to the file; `scope.filter` / `sort` are unused.
    pub fn open_export_query(self: &Arc<Self>, session: &str, scope: Scope, source: ExportSource) {
        self.open_export_with(session, Some(scope), Vec::new(), HashSet::new(), None, Some(source));
    }

    /// Export rows the caller holds: `scope.coll` names the file and the SQL
    /// table; `scope.db` / `filter` / `sort` are unused.
    pub fn open_export_memory(self: &Arc<Self>, session: &str, scope: Scope, docs: Vec<Doc>) {
        self.open_export_with(session, Some(scope), Vec::new(), HashSet::new(), Some(Arc::new(docs)), None);
    }

    fn open_export_with(self: &Arc<Self>, session: &str, scope: Option<Scope>, dbs: Vec<PickDb>, checked: HashSet<String>, memory: Option<Arc<Vec<Doc>>>, source: Option<ExportSource>) {
        if lock(&self.export).as_ref().is_some_and(|s| s.phase == "running") {
            // One export at a time: bring the running one (maybe hidden in the background) back.
            return self.b.with_ui(|ui| self.show(ui, "export"));
        }
        let columns_checked = scope.as_ref().map(|s| s.columns.iter().filter(|c| c.visible).map(|c| c.path.clone()).collect()).unwrap_or_default();
        let ns = scope.as_ref().map(|s| format!("{}.{}", s.db, s.coll)).unwrap_or_default();
        let summary = scope.as_ref().map(|s| s.summary.clone()).unwrap_or_default();
        let prefs = self.prefs.get();
        let format = match saved_format(prefs.and_then(|p| p.get(EXPORT_FORMAT_KEY)).as_deref()) {
            // BSON is not offered for rows in memory.
            "bson" if memory.is_some() => "json",
            f => f,
        };
        let is_memory = memory.is_some();
        let is_query = source.is_some();
        let include_metadata = prefs.and_then(|p| p.get(EXPORT_METADATA_KEY)).as_deref() == Some("true");
        let file = scope.as_ref().map(|s| format!("{}.{format}", s.coll)).unwrap_or_default();
        *lock(&self.export) = Some(ExportState {
            session: session.into(),
            scope,
            dbs,
            checked,
            query: String::new(),
            columns_checked,
            phase: "setup",
            jobs: Arc::new(Mutex::new(Vec::new())),
            cancel: Arc::new(AtomicBool::new(false)),
            error: None,
            shown: Vec::new(),
            background: Arc::new(AtomicBool::new(false)),
            memory,
            source,
        });
        self.b.with_ui(|ui| {
            let g = ui.global::<ExportUi>();
            g.set_ns(ns.into());
            g.set_summary(summary.into());
            g.set_file(file.into());
            g.set_format(format.into());
            g.set_include_metadata(include_metadata);
            g.set_has_picker(picker::AVAILABLE);
            g.set_memory(is_memory);
            g.set_no_metadata(is_query);
            g.set_csfle_notice(false);
            self.push_export(ui);
            self.show(ui, "export");
        });
        // A session with client-side encryption reads fields decrypted: the file holds plain text.
        let core = self.b.core.clone();
        let s = session.to_string();
        self.b.run(async move { lumio_core::services::csfle::csfle_session_enabled(s, core.state::<AppState>()).await.unwrap_or(false) }, |ui, on| {
            ui.global::<ExportUi>().set_csfle_notice(on);
        });
    }

    pub(super) fn wire_export(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<ExportUi>();
        let me = self.clone();
        g.on_filter_changed(move |q| {
            if let Some(s) = lock(&me.export).as_mut() {
                s.query = q.to_string();
            }
            me.b.with_ui(|ui| me.push_export(ui));
        });
        let me = self.clone();
        g.on_toggle(move |i| me.export_toggle(i.max(0) as usize));
        let me = self.clone();
        g.on_select_all(move |on| me.export_select_all(on));
        let me = self.clone();
        g.on_format_changed(move || {
            // The scoped file name follows the format's extension.
            me.b.with_ui(|ui| {
                let g = ui.global::<ExportUi>();
                let file = g.get_file().to_string();
                let ext = ext_of(&g.get_format());
                if let Some((stem, _)) = file.rsplit_once('.') {
                    g.set_file(format!("{stem}.{ext}").into());
                }
                me.push_export(ui);
            });
        });
        let me = self.clone();
        g.on_choose_folder(move || {
            me.b.run(picker::pick_folder(), |ui, dir| {
                if let Some(dir) = dir {
                    ui.global::<ExportUi>().set_folder(dir.into());
                }
            });
        });
        let me = self.clone();
        g.on_choose_file(move || {
            let Some(ui) = me.b.ui.upgrade() else { return };
            let g = ui.global::<ExportUi>();
            let ext = ext_of(&g.get_format()).to_string();
            let name = std::path::Path::new(g.get_file().as_str()).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            me.b.run(picker::save_file(name, ext), |ui, path| {
                if let Some(p) = path {
                    ui.global::<ExportUi>().set_file(p.into());
                }
            });
        });
        let me = self.clone();
        g.on_start(move || me.start_export());
        let me = self.clone();
        g.on_cancel(move || {
            let session = {
                let st = lock(&me.export);
                let Some(s) = st.as_ref().filter(|s| s.phase == "running") else { return };
                s.cancel.store(true, Ordering::SeqCst);
                s.session.clone()
            };
            let core = me.b.core.clone();
            me.b.run(async move { ie::cancel_export(session, core.state::<AppState>()).await }, |_, _| {});
        });
        let me = self.clone();
        g.on_background(move || {
            if let Some(s) = lock(&me.export).as_ref().filter(|s| s.phase == "running") {
                s.background.store(true, Ordering::SeqCst);
            } else {
                return;
            }
            me.b.with_ui(|ui| me.show(ui, ""));
        });
        let me = self.clone();
        g.on_close(move || {
            if lock(&me.export).as_ref().is_some_and(|s| s.phase == "running") {
                return;
            }
            *lock(&me.export) = None;
            me.b.with_ui(|ui| me.show(ui, ""));
        });
    }

    fn export_toggle(&self, i: usize) {
        {
            let mut st = lock(&self.export);
            let Some(s) = st.as_mut() else { return };
            let Some((kind, db, name)) = s.shown.get(i).cloned() else { return };
            match kind {
                0 => {
                    // A database toggles all of its (shown) collections.
                    let colls: Vec<String> = filter_pick_tree(&s.dbs, &s.query).into_iter().find(|d| d.name == db).map(|d| d.collections).unwrap_or_default();
                    let keys: Vec<String> = colls.iter().map(|c| target_key(&db, c)).collect();
                    let all = keys.iter().all(|k| s.checked.contains(k));
                    for k in keys {
                        if all {
                            s.checked.remove(&k);
                        } else {
                            s.checked.insert(k);
                        }
                    }
                }
                1 => {
                    let k = target_key(&db, &name);
                    if !s.checked.remove(&k) {
                        s.checked.insert(k);
                    }
                }
                _ => {
                    if !s.columns_checked.remove(&name) {
                        s.columns_checked.insert(name);
                    }
                }
            }
        }
        self.b.with_ui(|ui| self.push_export(ui));
    }

    fn export_select_all(&self, on: bool) {
        {
            let mut st = lock(&self.export);
            let Some(s) = st.as_mut() else { return };
            let shown = s.shown.clone();
            for (kind, db, name) in shown {
                let key = match kind {
                    1 => target_key(&db, &name),
                    2 => name,
                    _ => continue,
                };
                let set = if kind == 2 { &mut s.columns_checked } else { &mut s.checked };
                if on {
                    set.insert(key);
                } else {
                    set.remove(&key);
                }
            }
        }
        self.b.with_ui(|ui| self.push_export(ui));
    }

    fn start_export(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<ExportUi>();
        let format = ext_of(&g.get_format()).to_string();
        let metadata = g.get_include_metadata();
        if let Some(p) = self.prefs.get() {
            p.set(EXPORT_FORMAT_KEY, &format);
            p.set(EXPORT_METADATA_KEY, if metadata { "true" } else { "false" });
        }
        type Plan = (String, String, ExportSource, String);
        let plan: Result<Vec<Plan>, Msg> = {
            let st = lock(&self.export);
            let Some(s) = st.as_ref() else { return };
            match &s.scope {
                None => {
                    let targets = build_targets(&s.dbs, &s.checked);
                    let dir = g.get_folder().trim().trim_end_matches(['/', '\\']).to_string();
                    if targets.is_empty() {
                        Err(msg("export_wizard_no_targets", &[]))
                    } else if dir.is_empty() {
                        Err(msg("export_wizard_no_folder", &[]))
                    } else {
                        Ok(targets
                            .into_iter()
                            .map(|t| {
                                let path = format!("{dir}/{}", export_file_name(&t.db, &t.coll, &format));
                                (t.db, t.coll, ExportSource::find(Some("{}".into()), None, None), path)
                            })
                            .collect())
                    }
                }
                Some(sc) => {
                    let file = g.get_file().trim().to_string();
                    if file.is_empty() {
                        Err(msg("export_wizard_no_folder", &[]))
                    } else {
                        let all: Vec<&str> = sc.columns.iter().map(|c| c.path.as_str()).collect();
                        let selected: Vec<&str> = sc.columns.iter().filter(|c| s.columns_checked.contains(&c.path)).map(|c| c.path.as_str()).collect();
                        let source = match &s.source {
                            Some(q) => query_source(q, &all, &selected),
                            None => ExportSource::find(Some(sc.filter.clone()), sc.sort.clone(), build_export_projection(&all, &selected)),
                        };
                        Ok(vec![(sc.db.clone(), sc.coll.clone(), source, file)])
                    }
                }
            }
        };
        let plan = match plan {
            Ok(p) => p,
            Err(m) => {
                if let Some(s) = lock(&self.export).as_mut() {
                    s.error = Some(m);
                }
                self.push_export(&ui);
                return;
            }
        };
        let (memory, is_query) = lock(&self.export).as_ref().map(|s| (s.memory.clone(), s.source.is_some())).unwrap_or_default();
        let selected_columns: Vec<String> = {
            let st = lock(&self.export);
            st.as_ref()
                .and_then(|s| s.scope.as_ref().map(|sc| sc.columns.iter().filter(|c| s.columns_checked.contains(&c.path)).map(|c| c.path.clone()).collect()))
                .unwrap_or_default()
        };
        let (session, jobs, cancel, background) = {
            let mut st = lock(&self.export);
            let Some(s) = st.as_mut() else { return };
            s.phase = "running";
            s.error = None;
            s.cancel.store(false, Ordering::SeqCst);
            s.background.store(false, Ordering::SeqCst);
            *lock(&s.jobs) = plan.iter().map(|p| Job { db: p.0.clone(), coll: p.1.clone(), status: "pending", done: 0, total: None, error: None }).collect();
            (s.session.clone(), s.jobs.clone(), s.cancel.clone(), s.background.clone())
        };
        self.push_export(&ui);
        // Status-bar background task, cancellable from there too.
        let target = match plan.as_slice() {
            [one] => format!("{}.{}", one.0, one.1),
            many => crate::msg::text_now(&ui.get_language_key(), "jobs_collections", &[&many.len().to_string()]),
        };
        let job = {
            let (core, rt, cancel, session) = (self.b.core.clone(), self.b.clone(), cancel.clone(), session.clone());
            self.register_job(
                &ui,
                "jobs_export_label",
                &target,
                Some(Box::new(move || {
                    cancel.store(true, Ordering::SeqCst);
                    let (core, session) = (core.clone(), session.clone());
                    rt.run(async move { ie::cancel_export(session, core.state::<AppState>()).await }, |_, _| {});
                })),
            )
        };
        let core = self.b.core.clone();
        let weak = ui.as_weak();
        let me = self.clone();
        let done_me = self.clone();
        let refresh = {
            let me = self.clone();
            move || {
                let me = me.clone();
                move |ui: AppWindow| me.push_export(&ui)
            }
        };
        let (jobs_after, cancel_after) = (jobs.clone(), cancel.clone());
        self.b.run(
            async move {
                for (i, (db, coll, source, path)) in plan.into_iter().enumerate() {
                    if cancel.load(Ordering::SeqCst) {
                        break;
                    }
                    lock(&jobs)[i].status = "running";
                    let _ = weak.upgrade_in_event_loop(refresh());
                    let (j2, w2, r2, m2) = (jobs.clone(), weak.clone(), refresh.clone(), me.clone());
                    let sink = Sink::new(move |p: ExportProgress| {
                        let rows = {
                            let mut j = lock(&j2);
                            j[i].done = p.done;
                            j[i].total = p.total;
                            j.iter().map(|j| ProgressRow { done: j.done, total: j.total }).collect::<Vec<_>>()
                        };
                        let pct = aggregate_progress(&rows).percent;
                        m2.job_progress(job, pct.map(|p| format!("{}%", p.min(100))).unwrap_or_else(|| p.done.to_string()));
                        let _ = w2.upgrade_in_event_loop(r2());
                    });
                    let res = match &memory {
                        // Rows in memory: serialize the chosen columns, no backend query.
                        Some(docs) => {
                            let text = memory_text(&format, &pick_columns(docs, &selected_columns), &coll);
                            ie::write_text_file(path.clone(), text).map(|()| docs.len() as u64)
                        }
                        None => export_one(&core, &format, &session, &db, &coll, source, path.clone(), sink).await,
                    };
                    let meta_err = match (&res, metadata && memory.is_none() && !is_query) {
                        (Ok(_), true) => write_metadata(&core, &session, &db, &coll, &path).await.err(),
                        _ => None,
                    };
                    {
                        let mut j = lock(&jobs);
                        match res {
                            Ok(n) => {
                                j[i].status = "done";
                                j[i].done = n;
                                j[i].total = Some(n);
                                j[i].error = meta_err.map(|e| msg("export_wizard_metadata_error", &[&e]));
                            }
                            Err(e) => {
                                j[i].status = "error";
                                j[i].error = Some(error_msg(&e));
                            }
                        }
                    }
                    let _ = weak.upgrade_in_event_loop(refresh());
                }
            },
            move |ui, ()| {
                let rows = lock(&jobs_after).clone();
                let (ok, fail) = (rows.iter().filter(|j| j.status == "done").count(), rows.iter().filter(|j| j.status == "error").count());
                let hidden = background.load(Ordering::SeqCst);
                let state = if cancel_after.load(Ordering::SeqCst) {
                    "cancelled"
                } else if fail > 0 {
                    "failed"
                } else {
                    "done"
                };
                done_me.job_finish(job, state, false);
                if hidden && state != "cancelled" {
                    // The dialog is hidden: say how it ended.
                    let level = if fail > 0 { crate::ToastLevel::Error } else { crate::ToastLevel::Info };
                    crate::controllers::toasts::push(ui, level, msg("jobs_export_finished", &[&ok.to_string(), &fail.to_string()]));
                }
                if let Some(s) = lock(&done_me.export).as_mut() {
                    s.phase = "done";
                }
                done_me.push_export(ui);
            },
        );
    }

    pub(super) fn push_export(&self, ui: &AppWindow) {
        let mut st = lock(&self.export);
        let Some(s) = st.as_mut() else { return };
        let g = ui.global::<ExportUi>();
        g.set_mode(if s.scope.is_some() { "scoped" } else { "pick" }.into());
        g.set_phase(s.phase.into());
        g.set_error(s.error.clone().unwrap_or_default());
        // Picker rows.
        let mut rows = Vec::new();
        let mut shown = Vec::new();
        match &s.scope {
            None => {
                for d in filter_pick_tree(&s.dbs, &s.query) {
                    let n = d.collections.iter().filter(|c| s.checked.contains(&target_key(&d.name, c))).count();
                    rows.push(PickRow { kind: 0, name: d.name.as_str().into(), checked: n > 0 && n == d.collections.len(), partial: n > 0 && n < d.collections.len(), count: format!("{n}/{}", d.collections.len()).into() });
                    shown.push((0, d.name.clone(), String::new()));
                    for c in &d.collections {
                        rows.push(PickRow { kind: 1, name: c.as_str().into(), checked: s.checked.contains(&target_key(&d.name, c)), partial: false, count: Default::default() });
                        shown.push((1, d.name.clone(), c.clone()));
                    }
                }
                g.set_selected(s.checked.len() as i32);
                g.set_lossy_fields(0);
            }
            Some(sc) => {
                for c in sc.columns.iter().filter(|c| matches_filter(&c.path, &s.query)) {
                    rows.push(PickRow { kind: 2, name: c.path.as_str().into(), checked: s.columns_checked.contains(&c.path), partial: false, count: Default::default() });
                    shown.push((2, String::new(), c.path.clone()));
                }
                g.set_selected(s.columns_checked.len() as i32);
                let fmt = g.get_format();
                let lossy: Vec<ExportColumn> = sc.columns.iter().filter(|c| s.columns_checked.contains(&c.path)).map(|c| ExportColumn { path: c.path.clone(), ty: c.ty }).collect();
                let n = match fmt.as_str() {
                    "csv" => count_lossy_export_fields(&lossy, LossyFormat::Csv),
                    "sql" => count_lossy_export_fields(&lossy, LossyFormat::Sql),
                    _ => 0,
                };
                g.set_lossy_fields(n as i32);
            }
        }
        s.shown = shown;
        g.set_items(ModelRc::new(VecModel::from(rows)));
        // Run rows.
        let jobs = lock(&s.jobs).clone();
        let progress = aggregate_progress(&jobs.iter().map(|j| ProgressRow { done: j.done, total: j.total }).collect::<Vec<_>>());
        g.set_percent(progress.percent.map_or(-1, |p| p.min(100) as i32));
        g.set_ok_count(jobs.iter().filter(|j| j.status == "done").count() as i32);
        g.set_fail_count(jobs.iter().filter(|j| j.status == "error").count() as i32);
        let scoped = s.scope.is_some();
        g.set_rows(ModelRc::new(VecModel::from(
            jobs.iter()
                .map(|j| ExportRow {
                    name: if scoped { j.coll.clone() } else { format!("{}.{}", j.db, j.coll) }.into(),
                    status: j.status.into(),
                    error: j.error.clone().unwrap_or_default(),
                    progress: match j.total {
                        Some(t) => format!("{} / {t}", j.done),
                        None if j.done > 0 => j.done.to_string(),
                        None => String::new(),
                    }
                    .into(),
                })
                .collect::<Vec<_>>(),
        )));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc(v: serde_json::Value) -> Doc {
        v.as_object().cloned().unwrap_or_default()
    }

    // 0.6.0 exportJob.test.ts: "sql + memory source: table name comes from the target's coll" and
    // "memory source: serialize provided docs, no backend call".
    #[test]
    fn memory_text_serializes_the_given_rows() {
        let docs = vec![doc(json!({"_id": 1, "a": 1}))];
        assert!(memory_text("sql", &docs, "results").contains("CREATE TABLE \"results\""));
        let json_text = memory_text("json", &docs, "results");
        let back: Vec<serde_json::Value> = serde_json::from_str(&json_text).unwrap();
        assert_eq!(back, vec![json!({"_id": 1, "a": 1})]);
        assert!(memory_text("csv", &docs, "results").starts_with("_id,a"));
        // BSON is never offered for rows in memory: anything else is JSON.
        assert_eq!(memory_text("bson", &docs, "results"), json_text);
    }

    #[test]
    fn a_query_source_keeps_its_query_and_omits_the_unchecked_columns() {
        let q = ExportSource { projection: Some(r#"{"name":1}"#.into()), skip: 20, ..ExportSource::find(Some("{}".into()), None, None) };
        let s = query_source(&q, &["_id", "name", "a.b"], &["name"]);
        assert_eq!(s, ExportSource { omit: vec!["_id".into(), "a.b".into()], ..q.clone() });
        assert!(query_source(&q, &["_id", "name"], &["_id", "name"]).omit.is_empty());
    }
}

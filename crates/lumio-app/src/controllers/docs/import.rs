//! Import dialog (port of `ImportDialog.svelte`, `ImportBatchPanel.svelte` and the stores
//! `importDialog`, `importJob`, `importBatch`, `csvImport`, `sqlImport`): one JSON / JSONL / BSON /
//! CSV file into a collection, a SQL dump into one or several collections, or several files /
//! a folder into one collection each (database level), with `.metadata.json` sidecars restored.
//!
//! Only SQL imports can be cancelled mid-file (core has no cancel flag for the others); a batch
//! stops between files. Not ported: the command log.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use lumio_core::csv_import::{CsvColumnPreview, CsvDelimiter};
use lumio_core::error::AppError;
use lumio_core::services::import_export::{self as ie, ExportProgress, ImportResult, InsertMode};
use lumio_core::services::{admin, csv, index, sql};
use lumio_core::state::AppState;
use lumio_core::value_infer::InferOptions;
use lumio_core::{Core, Sink};
use lumio_domain::collection_metadata::{metadata_path_for, parse_metadata_bundle};
use lumio_domain::import_batch::{batch_target_errors, collection_name_from_file, file_name_of, import_format_of, plan_import_batch, BatchSkip, ImportFormat};
use lumio_domain::import_plan::{describe_import_target, describe_sql_import_targets, format_file_size, is_large_import_file, ImportTargetPlan, SqlImportTargetPlan};
use lumio_domain::namespaces::validate_collection_name;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::{picker, Docs};
use crate::bridge::lock;
use crate::msg::{error_msg, msg, raw};
use crate::controllers::toasts;
use crate::{AppWindow, BatchRow, CsvColumnRow, ImportResultRow, ImportUi, Msg, SqlTableRow, ToastLevel};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Setup,
    Running,
    Done,
}

struct BatchItem {
    path: String,
    file_name: String,
    format: ImportFormat,
    skip: Option<BatchSkip>,
    target: String,
    status: &'static str,
    inserted: Option<u64>,
    error: Option<Msg>,
}

pub struct ImportState {
    session: String,
    db: String,
    coll: Option<String>,
    existing: Vec<String>,
    path: String,
    format: Option<ImportFormat>,
    size: Option<u64>,
    metadata: Option<String>,
    csv_cols: Vec<CsvColumnPreview>,
    sql_tables: Vec<sql::SqlTablePreview>,
    sql_checked: Vec<bool>,
    preview_loading: bool,
    batch: Vec<BatchItem>,
    phase: Phase,
    /// Bumped per chosen file: late answers for a replaced file are dropped.
    seq: u64,
    cancel: Arc<AtomicBool>,
    results: Vec<ResultData>,
    error: Option<Msg>,
    metadata_error: Option<Msg>,
    cancelled: bool,
    batch_done: usize,
    /// Status-bar background task of the running import, and whether its dialog was hidden.
    job: Option<u64>,
    background: bool,
}

impl ImportState {
    pub(crate) fn is_running(&self) -> bool {
        self.phase == Phase::Running
    }
}

fn format_name(f: Option<ImportFormat>, batch: bool) -> &'static str {
    if batch {
        return "batch";
    }
    match f {
        None => "",
        Some(ImportFormat::Json) => "json",
        Some(ImportFormat::Jsonl) => "jsonl",
        Some(ImportFormat::Bson) => "bson",
        Some(ImportFormat::Csv) => "csv",
        Some(ImportFormat::Sql) => "sql",
    }
}

fn insert_mode(i: i32) -> InsertMode {
    match i {
        1 => InsertMode::UpsertById,
        2 => InsertMode::StopOnFirstError,
        _ => InsertMode::SkipDuplicates,
    }
}

fn delimiter(i: i32) -> CsvDelimiter {
    match i {
        1 => CsvDelimiter::Semicolon,
        2 => CsvDelimiter::Tab,
        _ => CsvDelimiter::Comma,
    }
}

/// One result summary as plain data (Slint rows hold `Rc` models and must stay on the UI thread).
struct ResultData {
    label: String,
    result: ImportResult,
}

fn result_row(label: &str, r: &ImportResult) -> ResultData {
    ResultData { label: label.into(), result: ImportResult { inserted: r.inserted, failed: r.failed, errors: r.errors.clone() } }
}

fn result_model(d: &ResultData) -> ImportResultRow {
    ImportResultRow {
        label: d.label.as_str().into(),
        inserted: d.result.inserted.to_string().into(),
        failed: d.result.failed.to_string().into(),
        errors: ModelRc::new(VecModel::from(d.result.errors.iter().map(SharedString::from).collect::<Vec<_>>())),
    }
}

/// A progress sink that shows `(done, total)` in the dialog (from any thread).
fn progress_sink(ui: slint::Weak<AppWindow>) -> Sink<ExportProgress> {
    Sink::new(move |p: ExportProgress| {
        let _ = ui.upgrade_in_event_loop(move |ui| {
            let g = ui.global::<ImportUi>();
            g.set_progress_known(p.total.is_some());
            g.set_progress_done(p.done.min(i32::MAX as u64) as i32);
            g.set_progress_total(p.total.unwrap_or(0).min(i32::MAX as u64) as i32);
        });
    })
}

/// Restores a `.metadata.json` sidecar (indexes + validator) onto `db.coll`.
async fn restore_metadata(core: &Core, session: &str, db: &str, coll: &str, bundle: &str) -> Result<(), AppError> {
    let Some(m) = parse_metadata_bundle(bundle) else { return Ok(()) };
    let state = core.state::<AppState>();
    if m.indexes_json != "[]" {
        index::create_indexes_raw(session.into(), db.into(), coll.into(), m.indexes_json, state).await?;
    }
    if let Some(v) = m.validator_json {
        admin::set_collection_validator(session.into(), db.into(), coll.into(), v, m.validation_level, m.validation_action, core.state::<AppState>()).await?;
    }
    Ok(())
}

/// One JSON / JSONL / BSON / CSV file into `db.coll` (CSV with the given options), plus its sidecar.
#[allow(clippy::too_many_arguments)]
async fn import_file(
    core: Core,
    session: String,
    db: String,
    coll: String,
    path: String,
    format: ImportFormat,
    mode: InsertMode,
    csv_opts: (CsvDelimiter, InferOptions),
    metadata: Option<String>,
    sink: Sink<ExportProgress>,
) -> (Result<ImportResult, AppError>, Option<AppError>) {
    let state = core.state::<AppState>();
    let res = match format {
        ImportFormat::Bson => ie::import_bson(session.clone(), db.clone(), coll.clone(), path, mode, sink, state).await,
        ImportFormat::Csv => csv::csv_import_commit(session.clone(), db.clone(), coll.clone(), path, csv_opts.0, csv_opts.1, mode, sink, state).await,
        _ => ie::import_documents(session.clone(), db.clone(), coll.clone(), path, mode, sink, state).await,
    };
    let meta_err = match (&res, metadata) {
        (Ok(_), Some(bundle)) => restore_metadata(&core, &session, &db, &coll, &bundle).await.err(),
        _ => None,
    };
    (res, meta_err)
}

impl Docs {
    /// Opens the import dialog: into `db.coll` (one file), or into `db` (`coll: None`: several
    /// files or a folder, one collection each).
    pub fn open_import(self: &Arc<Self>, session: &str, db: &str, coll: Option<&str>) {
        if lock(&self.import).as_ref().is_some_and(|s| s.phase == Phase::Running) {
            // One import at a time: bring the running one (maybe hidden in the background) back.
            return self.b.with_ui(|ui| self.show(ui, "import"));
        }
        let existing: Vec<String> =
            self.sessions.palette_namespaces().into_iter().filter(|(s, _, d, _)| s == session && d == db).map(|(_, _, _, c)| c).collect();
        *lock(&self.import) = Some(ImportState {
            session: session.into(),
            db: db.into(),
            coll: coll.map(str::to_string),
            existing,
            path: String::new(),
            format: None,
            size: None,
            metadata: None,
            csv_cols: Vec::new(),
            sql_tables: Vec::new(),
            sql_checked: Vec::new(),
            preview_loading: false,
            batch: Vec::new(),
            phase: Phase::Setup,
            seq: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            results: Vec::new(),
            error: None,
            metadata_error: None,
            cancelled: false,
            batch_done: 0,
            job: None,
            background: false,
        });
        self.b.with_ui(|ui| {
            let g = ui.global::<ImportUi>();
            g.set_path("".into());
            g.set_target(coll.unwrap_or_default().into());
            g.set_insert_mode(0);
            g.set_restore_metadata(true);
            g.set_csv_delimiter(0);
            g.set_csv_parse_json(true);
            g.set_csv_infer(true);
            g.set_sql_target("".into());
            g.set_has_picker(picker::AVAILABLE);
            self.push_import(ui);
            self.show(ui, "import");
        });
    }

    pub(super) fn wire_import(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<ImportUi>();
        let me = self.clone();
        g.on_path_entered(move |p| me.set_import_path(p.trim().to_string()));
        let me = self.clone();
        g.on_browse(move || {
            let multi = lock(&me.import).as_ref().is_some_and(|s| s.coll.is_none());
            let me2 = me.clone();
            me.b.run(picker::pick_import_files(multi), move |_, paths| match paths.as_deref() {
                Some([one]) => me2.set_import_path(one.clone()),
                Some(many) if !many.is_empty() => me2.set_import_batch(many.to_vec()),
                _ => {}
            });
        });
        let me = self.clone();
        g.on_browse_folder(move || {
            let me2 = me.clone();
            me.b.run(picker::pick_folder(), move |_, dir| {
                if let Some(dir) = dir {
                    me2.set_import_folder(dir);
                }
            });
        });
        let me = self.clone();
        g.on_options_changed(move || me.import_options_changed());
        let me = self.clone();
        g.on_sql_toggle(move |i| {
            if let Some(s) = lock(&me.import).as_mut() {
                if let Some(c) = s.sql_checked.get_mut(i.max(0) as usize) {
                    *c = !*c;
                }
            }
            me.b.with_ui(|ui| me.push_import(ui));
        });
        let me = self.clone();
        g.on_sql_select_all(move |on| {
            if let Some(s) = lock(&me.import).as_mut() {
                s.sql_checked.iter_mut().for_each(|c| *c = on);
            }
            me.b.with_ui(|ui| me.push_import(ui));
        });
        let me = self.clone();
        g.on_batch_target_edited(move |i, t| {
            if let Some(s) = lock(&me.import).as_mut() {
                if let Some(item) = s.batch.get_mut(i.max(0) as usize) {
                    item.target = t.to_string();
                }
            }
            me.b.with_ui(|ui| me.push_import_status(ui));
        });
        let me = self.clone();
        g.on_start(move || me.start_import());
        let me = self.clone();
        g.on_cancel(move || me.cancel_import());
        let me = self.clone();
        g.on_background(move || {
            match lock(&me.import).as_mut().filter(|s| s.phase == Phase::Running) {
                Some(s) => s.background = true,
                None => return,
            }
            me.b.with_ui(|ui| me.show(ui, ""));
        });
        let me = self.clone();
        g.on_back(move || {
            if let Some(s) = lock(&me.import).as_mut() {
                s.phase = Phase::Setup;
                s.error = None;
                s.metadata_error = None;
                s.results.clear();
            }
            me.b.with_ui(|ui| me.push_import(ui));
        });
        let me = self.clone();
        g.on_another(move || {
            let (session, db, coll) = match lock(&me.import).as_ref() {
                Some(s) => (s.session.clone(), s.db.clone(), s.coll.clone()),
                None => return,
            };
            let keep = me.b.ui.upgrade().map(|ui| {
                let g = ui.global::<ImportUi>();
                (g.get_target(), g.get_insert_mode())
            });
            me.open_import(&session, &db, coll.as_deref());
            if let (Some((target, mode)), Some(ui)) = (keep, me.b.ui.upgrade()) {
                let g = ui.global::<ImportUi>();
                g.set_target(target);
                g.set_insert_mode(mode);
            }
        });
        let me = self.clone();
        g.on_close(move || {
            if lock(&me.import).as_ref().is_some_and(|s| s.phase == Phase::Running) {
                return;
            }
            *lock(&me.import) = None;
            me.b.with_ui(|ui| me.show(ui, ""));
        });
    }

    /// A single file was chosen / typed: detect its format, read size, sidecar and preview.
    pub(super) fn set_import_path(self: &Arc<Self>, path: String) {
        if path.is_empty() {
            return;
        }
        let format = import_format_of(&path);
        let seq = {
            let mut st = lock(&self.import);
            let Some(s) = st.as_mut().filter(|s| s.phase == Phase::Setup) else { return };
            s.seq += 1;
            s.path = path.clone();
            s.format = Some(format);
            s.size = None;
            s.metadata = None;
            s.csv_cols.clear();
            s.sql_tables.clear();
            s.sql_checked.clear();
            s.batch.clear();
            s.error = None;
            s.preview_loading = matches!(format, ImportFormat::Csv | ImportFormat::Sql);
            s.seq
        };
        self.b.with_ui(|ui| {
            let g = ui.global::<ImportUi>();
            g.set_path(path.as_str().into());
            if g.get_target().is_empty() && format != ImportFormat::Sql {
                g.set_target(collection_name_from_file(&path).into());
            }
            self.push_import(ui);
        });
        let me = self.clone();
        let p = path.clone();
        self.b.run(
            async move {
                let size = ie::import_file_size(p.clone()).ok();
                let meta = if format == ImportFormat::Sql { None } else { ie::read_text_file_if_exists(metadata_path_for(&p)).ok().flatten() };
                (size, meta)
            },
            move |ui, (size, meta)| {
                if let Some(s) = lock(&me.import).as_mut().filter(|s| s.seq == seq) {
                    s.size = size;
                    s.metadata = meta;
                }
                me.push_import(ui);
            },
        );
        match format {
            ImportFormat::Csv => self.load_csv_preview(),
            ImportFormat::Sql => {
                let me = self.clone();
                self.b.run(sql::sql_import_preview(path), move |ui, res| {
                    {
                        let mut st = lock(&me.import);
                        let Some(s) = st.as_mut().filter(|s| s.seq == seq) else { return };
                        s.preview_loading = false;
                        match res {
                            Ok(tables) => {
                                s.sql_checked = vec![true; tables.len()];
                                if tables.len() == 1 {
                                    if let Some(c) = &s.coll {
                                        ui.global::<ImportUi>().set_sql_target(c.as_str().into());
                                    }
                                }
                                s.sql_tables = tables;
                            }
                            Err(e) => s.error = Some(error_msg(&e)),
                        }
                    }
                    me.push_import(ui);
                });
            }
            _ => {}
        }
    }

    fn load_csv_preview(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<ImportUi>();
        let opts = InferOptions { parse_json_like: g.get_csv_parse_json(), infer_scalars: g.get_csv_infer() };
        let delim = delimiter(g.get_csv_delimiter());
        let (path, seq) = {
            let mut st = lock(&self.import);
            let Some(s) = st.as_mut().filter(|s| s.format == Some(ImportFormat::Csv)) else { return };
            s.preview_loading = true;
            (s.path.clone(), s.seq)
        };
        self.push_import(&ui);
        let me = self.clone();
        self.b.run(csv::csv_import_preview(path, delim, opts), move |ui, res| {
            {
                let mut st = lock(&me.import);
                let Some(s) = st.as_mut().filter(|s| s.seq == seq) else { return };
                s.preview_loading = false;
                match res {
                    Ok(cols) => {
                        s.csv_cols = cols;
                        s.error = None;
                    }
                    Err(e) => {
                        s.csv_cols.clear();
                        s.error = Some(error_msg(&e));
                    }
                }
            }
            me.push_import(ui);
        });
    }

    fn import_options_changed(self: &Arc<Self>) {
        let csv = lock(&self.import).as_ref().is_some_and(|s| s.format == Some(ImportFormat::Csv) && s.phase == Phase::Setup);
        let Some(ui) = self.b.ui.upgrade() else { return };
        // A CSV option changed: reload the preview (the target / SQL fields only re-validate).
        let g = ui.global::<ImportUi>();
        let key = (g.get_csv_delimiter(), g.get_csv_parse_json(), g.get_csv_infer());
        thread_local! { static LAST: std::cell::Cell<(i32, bool, bool)> = const { std::cell::Cell::new((0, true, true)) }; }
        if csv && LAST.with(|l| l.replace(key)) != key {
            self.load_csv_preview();
        } else {
            self.push_import_status(&ui);
        }
    }

    fn set_import_folder(self: &Arc<Self>, dir: String) {
        let me = self.clone();
        self.b.run(async move { ie::list_dir_files(dir) }, move |ui, res| match res {
            Ok(files) => me.set_import_batch(files),
            Err(e) => {
                if let Some(s) = lock(&me.import).as_mut() {
                    s.error = Some(error_msg(&e));
                }
                me.push_import(ui);
            }
        });
    }

    /// Several files: one collection each (database level only).
    pub(super) fn set_import_batch(self: &Arc<Self>, paths: Vec<String>) {
        {
            let mut st = lock(&self.import);
            let Some(s) = st.as_mut().filter(|s| s.phase == Phase::Setup && s.coll.is_none()) else { return };
            s.seq += 1;
            s.path.clear();
            s.format = None;
            s.size = None;
            s.metadata = None;
            s.error = None;
            s.batch = plan_import_batch(&paths)
                .into_iter()
                .map(|e| BatchItem {
                    target: e.coll,
                    path: e.path,
                    file_name: e.file_name,
                    format: e.format,
                    status: if e.skip.is_some() { "skipped" } else { "pending" },
                    skip: e.skip,
                    inserted: None,
                    error: None,
                })
                .collect();
        }
        self.b.with_ui(|ui| {
            ui.global::<ImportUi>().set_path("".into());
            self.push_import(ui);
        });
    }

    fn start_import(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        if !self.import_can_start(&ui) {
            return;
        }
        let g = ui.global::<ImportUi>();
        let mode = insert_mode(g.get_insert_mode());
        let restore = g.get_restore_metadata();
        let csv_opts = (delimiter(g.get_csv_delimiter()), InferOptions { parse_json_like: g.get_csv_parse_json(), infer_scalars: g.get_csv_infer() });
        let (session, db, format, path, metadata, batch, cancel) = {
            let mut st = lock(&self.import);
            let Some(s) = st.as_mut() else { return };
            s.phase = Phase::Running;
            s.error = None;
            s.metadata_error = None;
            s.results.clear();
            s.cancelled = false;
            s.batch_done = 0;
            s.cancel.store(false, Ordering::SeqCst);
            let batch: Vec<(usize, String, ImportFormat, String)> =
                s.batch.iter().enumerate().filter(|(_, b)| b.skip.is_none()).map(|(i, b)| (i, b.path.clone(), b.format, b.target.trim().to_string())).collect();
            (s.session.clone(), s.db.clone(), s.format, s.path.clone(), s.metadata.clone().filter(|_| restore), batch, s.cancel.clone())
        };
        g.set_progress_known(false);
        g.set_current_table("".into());
        // Status-bar background task (ruling 38); SQL and batch imports can be cancelled from there.
        let target = if !batch.is_empty() && format.is_none() {
            db.clone()
        } else if format == Some(ImportFormat::Sql) {
            let t = g.get_sql_target().trim().to_string();
            if t.is_empty() { db.clone() } else { format!("{db}.{t}") }
        } else {
            format!("{db}.{}", g.get_target().trim())
        };
        let cancellable = format == Some(ImportFormat::Sql) || (!batch.is_empty() && format.is_none());
        let canceller = self.clone();
        let job = self.register_job(&ui, "jobs_import_label", &target, cancellable.then(|| Box::new(move || canceller.cancel_import()) as Box<dyn Fn() + Send + Sync>));
        if let Some(s) = lock(&self.import).as_mut() {
            s.job = job;
            s.background = false;
        }
        self.push_import(&ui);
        let core = self.b.core.clone();
        let me = self.clone();
        if !batch.is_empty() && format.is_none() {
            self.run_batch(session, db, batch, mode, restore, cancel);
            return;
        }
        match format {
            Some(ImportFormat::Sql) => {
                let (tables, target) = {
                    let st = lock(&self.import);
                    let Some(s) = st.as_ref() else { return };
                    let t: Vec<String> = s.sql_tables.iter().zip(&s.sql_checked).filter(|(_, c)| **c).map(|(t, _)| t.table.clone()).collect();
                    (t, g.get_sql_target().trim().to_string())
                };
                let weak = ui.as_weak();
                let sink = Sink::new(move |p: sql::SqlImportProgress| {
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        let g = ui.global::<ImportUi>();
                        g.set_progress_known(true);
                        g.set_current_table(p.table.into());
                        g.set_progress_done(p.done.min(i32::MAX as u64) as i32);
                        g.set_progress_total(p.total.min(i32::MAX as u64) as i32);
                    });
                });
                self.b.run(
                    async move {
                        let target = (!target.is_empty()).then_some(target);
                        sql::sql_import_commit(session, db, path, tables, target, mode, sink, core.state::<AppState>()).await
                    },
                    move |ui, res| {
                        {
                            let mut st = lock(&me.import);
                            let Some(s) = st.as_mut() else { return };
                            s.phase = Phase::Done;
                            match res {
                                Ok(r) => {
                                    s.cancelled = r.cancelled;
                                    s.results = r
                                        .tables
                                        .iter()
                                        .map(|t| result_row(&t.table, &ImportResult { inserted: t.inserted, failed: t.failed, errors: t.errors.clone() }))
                                        .collect();
                                }
                                Err(e) => s.error = Some(error_msg(&e)),
                            }
                        }
                        me.import_finished(ui);
                    },
                );
            }
            Some(format) => {
                let coll = g.get_target().trim().to_string();
                let sink = progress_sink(ui.as_weak());
                self.b.run(import_file(core, session, db, coll, path, format, mode, csv_opts, metadata, sink), move |ui, (res, meta_err)| {
                    {
                        let mut st = lock(&me.import);
                        let Some(s) = st.as_mut() else { return };
                        s.phase = Phase::Done;
                        match res {
                            Ok(r) => s.results = vec![result_row("", &r)],
                            Err(e) => s.error = Some(error_msg(&e)),
                        }
                        s.metadata_error = meta_err.map(|e| error_msg(&e));
                    }
                    me.import_finished(ui);
                });
            }
            None => {}
        }
    }

    fn run_batch(self: &Arc<Self>, session: String, db: String, items: Vec<(usize, String, ImportFormat, String)>, mode: InsertMode, restore: bool, cancel: Arc<AtomicBool>) {
        let core = self.b.core.clone();
        let me = self.clone();
        let weak = self.b.ui.clone();
        self.b.run(
            async move {
                for (i, path, format, coll) in items {
                    if cancel.load(Ordering::SeqCst) {
                        let me = me.clone();
                        let _ = weak.upgrade_in_event_loop(move |ui| me.batch_update(&ui, i, "cancelled", None, None, true));
                        continue;
                    }
                    let m2 = me.clone();
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        let g = ui.global::<ImportUi>();
                        g.set_progress_known(false);
                        m2.batch_update(&ui, i, "running", None, None, false)
                    });
                    let metadata = if restore { ie::read_text_file_if_exists(metadata_path_for(&path)).ok().flatten() } else { None };
                    let defaults = (CsvDelimiter::Comma, InferOptions { parse_json_like: true, infer_scalars: true });
                    let outcome = if format == ImportFormat::Csv {
                        match csv::csv_import_preview(path.clone(), defaults.0, defaults.1).await {
                            Ok(cols) if cols.is_empty() => Err(msg("csv_import_no_columns", &[])),
                            Err(e) => Err(error_msg(&e)),
                            Ok(_) => Ok(()),
                        }
                    } else {
                        Ok(())
                    };
                    let (status, inserted, error) = match outcome {
                        Err(m) => ("failed", None, Some(m)),
                        Ok(()) => {
                            let sink = progress_sink(weak.clone());
                            let (res, meta_err) = import_file(core.clone(), session.clone(), db.clone(), coll, path, format, mode, defaults, metadata, sink).await;
                            match res {
                                Ok(r) => {
                                    let err = r.errors.first().map(|e| raw(e.clone())).or(meta_err.map(|e| error_msg(&e)));
                                    let status = if err.is_some() && r.inserted == 0 { "failed" } else { "done" };
                                    (status, Some(r.inserted), err)
                                }
                                Err(e) => ("failed", None, Some(error_msg(&e))),
                            }
                        }
                    };
                    let me = me.clone();
                    let _ = weak.upgrade_in_event_loop(move |ui| me.batch_update(&ui, i, status, inserted, error, true));
                }
            },
            // Each file reports through `batch_update`; the last one flips the phase to Done.
            |_, ()| {},
        );
    }

    fn batch_update(&self, ui: &AppWindow, i: usize, status: &'static str, inserted: Option<u64>, error: Option<Msg>, finished_one: bool) {
        let all_done = {
            let mut st = lock(&self.import);
            let Some(s) = st.as_mut() else { return };
            if let Some(b) = s.batch.get_mut(i) {
                b.status = status;
                b.inserted = inserted.or(b.inserted);
                b.error = error;
            }
            if finished_one {
                s.batch_done += 1;
            }
            let importable = s.batch.iter().filter(|b| b.skip.is_none()).count();
            if s.batch_done >= importable {
                s.phase = Phase::Done;
                true
            } else {
                false
            }
        };
        if all_done {
            self.import_finished(ui);
        } else {
            self.push_import(ui);
        }
    }

    fn import_finished(&self, ui: &AppWindow) {
        let ended = lock(&self.import).as_mut().map(|s| {
            let state = if s.cancelled || s.cancel.load(Ordering::SeqCst) {
                "cancelled"
            } else if s.error.is_some() || s.batch.iter().any(|b| b.status == "failed") || s.results.iter().any(|r| r.result.inserted == 0 && r.result.failed > 0) {
                "failed"
            } else {
                "done"
            };
            (s.job.take(), state, std::mem::take(&mut s.background))
        });
        if let Some((job, state, hidden)) = ended {
            self.job_finish(job, state, hidden);
            if hidden && state == "done" {
                let target = ui.global::<ImportUi>().get_target().to_string();
                let db = lock(&self.import).as_ref().map(|s| s.db.clone()).unwrap_or_default();
                let target = if target.trim().is_empty() { db } else { format!("{db}.{target}") };
                toasts::push(ui, ToastLevel::Info, msg("jobs_import_finished", &[&target]));
            }
        }
        let target = lock(&self.import).as_ref().map(|s| (s.session.clone(), s.db.clone()));
        self.push_import(ui);
        if let Some((session, db)) = target {
            // New collections may exist now.
            self.sessions.refresh_session(&session);
            let coll = ui.global::<ImportUi>().get_target().to_string();
            self.changed(ui, &session, &db, &coll);
        }
    }

    fn cancel_import(self: &Arc<Self>) {
        let (session, sql) = {
            let st = lock(&self.import);
            let Some(s) = st.as_ref().filter(|s| s.phase == Phase::Running) else { return };
            s.cancel.store(true, Ordering::SeqCst);
            (s.session.clone(), s.format == Some(ImportFormat::Sql))
        };
        if sql {
            let core = self.b.core.clone();
            self.b.run(async move { sql::cancel_import(session, core.state::<AppState>()).await }, |_, _| {});
        }
    }

    fn import_can_start(&self, ui: &AppWindow) -> bool {
        let st = lock(&self.import);
        let Some(s) = st.as_ref() else { return false };
        if s.phase != Phase::Setup {
            return false;
        }
        let g = ui.global::<ImportUi>();
        if !s.batch.is_empty() {
            let entries: Vec<(String, Option<BatchSkip>)> = s.batch.iter().map(|b| (b.target.trim().to_string(), b.skip)).collect();
            return s.batch.iter().any(|b| b.skip.is_none()) && batch_target_errors(&entries).iter().all(Option::is_none);
        }
        match s.format {
            None => false,
            Some(ImportFormat::Sql) => {
                let t = g.get_sql_target();
                !s.preview_loading && s.sql_checked.iter().any(|c| *c) && (t.trim().is_empty() || validate_collection_name(t.trim()).is_none())
            }
            Some(f) => {
                validate_collection_name(g.get_target().trim()).is_none() && (f != ImportFormat::Csv || (!s.preview_loading && !s.csv_cols.is_empty()))
            }
        }
    }

    /// Validation and notices that depend on typed fields (cheap; no model rebuild of the lists).
    fn push_import_status(&self, ui: &AppWindow) {
        let can_start = self.import_can_start(ui);
        let st = lock(&self.import);
        let Some(s) = st.as_ref() else { return };
        let g = ui.global::<ImportUi>();
        g.set_can_start(can_start);
        let target = g.get_target().trim().to_string();
        g.set_target_error(if target.is_empty() { Msg::default() } else { validate_collection_name(&target).map(|e| msg(e, &[])).unwrap_or_default() });
        g.set_target_notice(
            match describe_import_target(&target, &s.existing) {
                _ if validate_collection_name(&target).is_some() => "",
                ImportTargetPlan::Existing { .. } => "existing",
                ImportTargetPlan::New { .. } => "new",
                ImportTargetPlan::Unset => "",
            }
            .into(),
        );
        let sql_target = g.get_sql_target().trim().to_string();
        g.set_sql_target_error(if sql_target.is_empty() { Msg::default() } else { validate_collection_name(&sql_target).map(|e| msg(e, &[])).unwrap_or_default() });
        let selected: Vec<String> = s.sql_tables.iter().zip(&s.sql_checked).filter(|(_, c)| **c).map(|(t, _)| t.table.clone()).collect();
        g.set_sql_selected(selected.len() as i32);
        match describe_sql_import_targets(&selected, Some(&sql_target)) {
            SqlImportTargetPlan::Existing { .. } => {
                g.set_sql_target_notice("existing".into());
            }
            SqlImportTargetPlan::New { collections } => {
                g.set_sql_target_notice(if collections.is_empty() { "" } else { "new" }.into());
                g.set_sql_target_names(collections.join(", ").into());
            }
        }
        // Batch target errors are shown per row.
        if !s.batch.is_empty() && s.phase == Phase::Setup {
            let entries: Vec<(String, Option<BatchSkip>)> = s.batch.iter().map(|b| (b.target.trim().to_string(), b.skip)).collect();
            let errors = batch_target_errors(&entries);
            let rows = g.get_batch();
            for (i, e) in errors.iter().enumerate() {
                if let Some(mut r) = slint::Model::row_data(&rows, i) {
                    let m = e.map(|k| msg(k, &[])).unwrap_or_default();
                    if r.error != m {
                        r.error = m;
                        slint::Model::set_row_data(&rows, i, r);
                    }
                }
            }
        }
    }

    pub(super) fn push_import(&self, ui: &AppWindow) {
        {
            let st = lock(&self.import);
            let Some(s) = st.as_ref() else { return };
            let g = ui.global::<ImportUi>();
            g.set_db(s.db.as_str().into());
            g.set_coll(s.coll.clone().unwrap_or_default().into());
            g.set_collections(crate::controllers::suggest::labels(&s.existing));
            g.set_phase(match s.phase {
                Phase::Setup => "setup",
                Phase::Running => "running",
                Phase::Done => "done",
            }
            .into());
            g.set_format(format_name(s.format, !s.batch.is_empty()).into());
            g.set_size(s.size.map(format_file_size).unwrap_or_default().into());
            g.set_large(s.size.is_some_and(is_large_import_file));
            g.set_metadata_file(s.metadata.as_ref().map(|_| file_name_of(&metadata_path_for(&s.path)).to_string()).unwrap_or_default().into());
            g.set_preview_loading(s.preview_loading);
            g.set_csv_columns(ModelRc::new(VecModel::from(
                s.csv_cols
                    .iter()
                    .map(|c| CsvColumnRow { path: c.path.as_str().into(), r#type: c.inferred_type.as_str().into(), samples: c.samples.join(", ").into() })
                    .collect::<Vec<_>>(),
            )));
            g.set_sql_tables(ModelRc::new(VecModel::from(
                s.sql_tables
                    .iter()
                    .zip(&s.sql_checked)
                    .map(|(t, c)| SqlTableRow {
                        name: t.table.as_str().into(),
                        rows: t.row_count.to_string().into(),
                        cols: t.columns.len() as i32,
                        columns: t.columns.iter().map(|c| format!("{}: {}", c.name, c.inferred_type)).collect::<Vec<_>>().join(", ").into(),
                        checked: *c,
                    })
                    .collect::<Vec<_>>(),
            )));
            g.set_batch(ModelRc::new(VecModel::from(
                s.batch
                    .iter()
                    .map(|b| BatchRow {
                        file: b.file_name.as_str().into(),
                        target: b.target.as_str().into(),
                        skip: match b.skip {
                            None => "",
                            Some(BatchSkip::Sql) => "sql",
                            Some(BatchSkip::Metadata) => "metadata",
                            Some(BatchSkip::Unsupported) => "unsupported",
                        }
                        .into(),
                        status: b.status.into(),
                        inserted: b.inserted.map(|n| n.to_string()).unwrap_or_default().into(),
                        error: b.error.clone().unwrap_or_default(),
                    })
                    .collect::<Vec<_>>(),
            )));
            g.set_batch_importable(s.batch.iter().filter(|b| b.skip.is_none()).count() as i32);
            g.set_batch_has_csv(s.batch.iter().any(|b| b.skip.is_none() && b.format == ImportFormat::Csv));
            g.set_batch_done(s.batch_done as i32);
            g.set_results(ModelRc::new(VecModel::from(s.results.iter().map(result_model).collect::<Vec<_>>())));
            g.set_cancelled(s.cancelled);
            g.set_error(s.error.clone().unwrap_or_default());
            g.set_metadata_error(s.metadata_error.clone().unwrap_or_default());
            g.set_can_cancel(s.format == Some(ImportFormat::Sql) || !s.batch.is_empty());
        }
        self.push_import_status(ui);
    }
}

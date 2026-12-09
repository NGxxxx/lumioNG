//! Documents & collection admin: document form (insert / edit / duplicate) with tree and
//! JSON editors, bulk update / delete, the destructive-operation gate, … The bulk / import / export
//! dialogs are window-level panels shown by `DocsHost` (`ui/screens/docs`), one at a time; the
//! document form is a work tab and the collection Schema / Indexes / Info and database pages are
//! panes of the destination, shown by `Nav` through [`Docs::show_form`], [`Docs::show_admin`] and
//! [`Docs::show_database`].
//!
//! Entry points for the collection tab / sidebar / palette ([`Docs`] methods):
//! - [`Docs::open_insert`], [`Docs::open_edit`], [`Docs::open_duplicate`]: the form of a document tab
//!   (opened through `Nav::open_document`);
//! - [`Docs::open_bulk`], [`Docs::open_bulk_selection`]: update / delete many;
//! - [`Docs::open_import`]: import into a collection or a database;
//! - [`Docs::request_admin`]: indexes, search indexes, schema, info + validator of a collection;
//! - [`Docs::request_database`]: collections with stats, unused-index check, relationship diagram;
//! - [`Docs::open_name_dialog`] (new / rename / duplicate collection, new database),
//!   [`Docs::request_drop_database`]; drop / truncate collections through the destructive gate.
//! - [`Docs::open_export`] (pick collections), [`Docs::open_export_scoped`] (one collection with the
//!   tab's filter / sort / columns);
//! - [`Docs::set_on_changed`]: told after a write so the collection tab can reload;
//! - [`Docs::set_on_open_query`] (validator "Open violators"), [`Docs::set_on_open_filter`]
//!   (diagram "Open filter").
//!
//! Sidebar context-menu items arrive as `DocsUi.sidebar-action(row, action)`.

pub mod admin;
pub mod bulk;
pub mod db;
pub mod editor;
pub mod export;
pub mod form;
pub mod gate;
pub mod import;
pub mod picker;
pub mod ref_edges;
pub mod tree;
pub mod validator;
#[cfg(test)]
mod ui_tests;

use std::sync::{Arc, Mutex, OnceLock};

use slint::ComponentHandle;

use super::sessions::Sessions;
use crate::bridge::{lock, Bridge};
use crate::{AppWindow, DocsUi};

/// Called after a write changed documents of `(session, db, coll)`.
type ChangedHook = Box<dyn Fn(&AppWindow, &str, &str, &str) + Send + Sync>;
/// Command-log entry of a write: `(session, mongosh command, elapsed ms)`.
type LogHook = Box<dyn Fn(&str, String, u64) + Send + Sync>;
/// Undo entry of a document-form write: `(session, db, coll, kind)`.
type UndoHook = Box<dyn Fn(&str, &str, &str, lumio_domain::undo::UndoKind) + Send + Sync>;
/// Opens a Query tab: `(session, db, statement)` (validator "Open violators").
type OpenQueryHook = Box<dyn Fn(&str, &str, &str) + Send + Sync>;
/// Applies a filter to the open collection tab of `(session, db, coll)` (diagram "Open filter").
type FilterHook = Box<dyn Fn(&str, &str, &str, String) + Send + Sync>;

/// Told about a finished drop / rename.
type DdlHook = Box<dyn Fn(Ddl) + Send + Sync>;

/// A finished drop / rename (work tabs and selections follow, `Nav::ddl`).
#[derive(Debug, Clone, PartialEq)]
pub enum Ddl {
    DroppedCollection { session: String, db: String, coll: String },
    DroppedDatabase { session: String, db: String },
    Renamed { session: String, db: String, old: String, new: String },
}

pub struct Docs {
    pub(crate) b: Bridge,
    pub(crate) sessions: Arc<Sessions>,
    pub(crate) gate: Arc<gate::Gate>,
    /// Document tabs' forms (`WorkId` → state) and the shown one.
    pub(crate) forms: Mutex<form::Forms>,
    pub(crate) bulk: Mutex<Option<bulk::BulkState>>,
    pub(crate) import: Mutex<Option<import::ImportState>>,
    pub(crate) export: Mutex<Option<export::ExportState>>,
    pub(crate) admin: Mutex<Option<admin::AdminState>>,
    pub(crate) db: Mutex<Option<db::DbState>>,
    pub(crate) name: Mutex<Option<db::NameTarget>>,
    on_changed: Mutex<Option<ChangedHook>>,
    log: Mutex<Option<LogHook>>,
    on_undo: Mutex<Option<UndoHook>>,
    open_query: Mutex<Option<OpenQueryHook>>,
    open_filter: Mutex<Option<FilterHook>>,
    /// Sampled top-level field names per `(session, db, coll)`.
    pub(crate) field_cache: Mutex<std::collections::HashMap<(String, String, String), Vec<String>>>,
    /// Prefs store (export wizard's remembered format / metadata choice).
    pub(crate) prefs: OnceLock<Arc<crate::prefs::Prefs>>,
    /// Session id → the server is Atlas / search capable.
    pub(crate) atlas: Mutex<std::collections::HashMap<String, bool>>,
    /// Background-task list of the status bar (import / export runs, ruling 38).
    jobs: OnceLock<Arc<super::server::jobs::Jobs>>,
    /// Create-key half of the form's encrypt dialog.
    csfle: OnceLock<Arc<super::server::csfle::Csfle>>,
    on_ddl: Mutex<Option<DdlHook>>,
    nav: OnceLock<std::sync::Weak<super::nav_ctl::Nav>>,
    /// The tab a sidebar / menu entry asked for, applied when the pane shows.
    pub(crate) want_admin_tab: Mutex<Option<String>>,
    pub(crate) want_db_tab: Mutex<Option<String>>,
}

impl Docs {
    pub fn new(b: Bridge, sessions: Arc<Sessions>) -> Arc<Docs> {
        Arc::new(Docs {
            gate: gate::Gate::new(b.clone()),
            b,
            sessions,
            forms: Mutex::new(form::Forms::default()),
            bulk: Mutex::new(None),
            import: Mutex::new(None),
            export: Mutex::new(None),
            admin: Mutex::new(None),
            db: Mutex::new(None),
            name: Mutex::new(None),
            on_changed: Mutex::new(None),
            log: Mutex::new(None),
            on_undo: Mutex::new(None),
            open_query: Mutex::new(None),
            open_filter: Mutex::new(None),
            field_cache: Mutex::new(std::collections::HashMap::new()),
            atlas: Mutex::new(std::collections::HashMap::new()),
            prefs: OnceLock::new(),
            jobs: OnceLock::new(),
            csfle: OnceLock::new(),
            on_ddl: Mutex::new(None),
            nav: OnceLock::new(),
            want_admin_tab: Mutex::new(None),
            want_db_tab: Mutex::new(None),
        })
    }

    pub fn set_nav(&self, nav: std::sync::Weak<super::nav_ctl::Nav>) {
        let _ = self.nav.set(nav);
    }

    pub(crate) fn nav(&self) -> Option<Arc<super::nav_ctl::Nav>> {
        self.nav.get().and_then(std::sync::Weak::upgrade)
    }

    /// Drops and renames are reported through `f` once they finished.
    pub fn set_on_ddl(&self, f: impl Fn(Ddl) + Send + Sync + 'static) {
        *lock(&self.on_ddl) = Some(Box::new(f));
    }

    pub(crate) fn fire_ddl(&self, e: Ddl) {
        if let Some(f) = lock(&self.on_ddl).as_ref() {
            f(e);
        }
    }

    /// Shows the collection page's Schema / Indexes / Info view of `db.coll` ("search" = the Indexes
    /// view on its Search indexes tab).
    pub fn request_admin(&self, session: &str, db: &str, coll: &str, tab: &str) {
        let Some(nav) = self.nav() else { return };
        let view = if tab == "search" { "indexes" } else { tab };
        let Some(v) = super::nav::CollectionView::parse(view) else { return };
        *lock(&self.want_admin_tab) = Some(tab.to_string());
        nav.select_collection_view(session, db, coll, v);
    }

    /// Opens a document tab (`Nav::open_document`): Insert with `None` = new, Insert with a document =
    /// duplicate, Edit = that document.
    pub fn request_document(&self, session: &str, db: &str, coll: &str, mode: super::nav::DocMode, doc: Option<lumio_domain::doc::Doc>) {
        if let Some(nav) = self.nav() {
            nav.open_document(Some(session), db, coll, mode, doc);
        }
    }

    /// Shows the database page of `db` on `tab` ("collections" | "indexcheck" | "diagram").
    pub fn request_database(&self, session: &str, db: &str, tab: &str) {
        let Some(nav) = self.nav() else { return };
        *lock(&self.want_db_tab) = Some(tab.to_string());
        nav.select_database(session, db);
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        self.gate.wire(ui);
        super::suggest::init(ui);
        let g = ui.global::<DocsUi>();
        let me = self.clone();
        g.on_sidebar_action(move |row, action| me.sidebar_action(row.max(0) as usize, &action));
        let me = self.clone();
        g.on_close_screen(move || me.close_screen());
        self.wire_form(ui);
        self.wire_bulk(ui);
        self.wire_import(ui);
        self.wire_export(ui);
        self.wire_admin(ui);
        self.wire_db(ui);
    }

    /// The prefs store (remembered export choices).
    pub fn set_prefs(&self, prefs: Arc<crate::prefs::Prefs>) {
        let _ = self.prefs.set(prefs);
    }

    /// Lists import / export runs in the status bar's background tasks.
    pub fn set_jobs(&self, jobs: Arc<super::server::jobs::Jobs>) {
        let _ = self.jobs.set(jobs);
    }

    /// Registers a background task labelled `key` (`{target}` = `target`, in the UI language); `None`
    /// when no task list is linked (tests).
    pub(crate) fn register_job(&self, ui: &AppWindow, key: &str, target: &str, cancel: Option<Box<dyn Fn() + Send + Sync>>) -> Option<u64> {
        let jobs = self.jobs.get()?;
        let label = crate::msg::text_now(&ui.get_language_key(), key, &[target]);
        Some(jobs.register(label, cancel))
    }

    pub(crate) fn job_progress(&self, job: Option<u64>, text: String) {
        if let (Some(jobs), Some(id)) = (self.jobs.get(), job) {
            jobs.progress(id, text);
        }
    }

    /// `state`: "done" | "failed" | "cancelled". A failure toasts only when the dialog was hidden
    /// (`background`): otherwise the dialog shows it.
    pub(crate) fn job_finish(&self, job: Option<u64>, state: &'static str, background: bool) {
        if let (Some(jobs), Some(id)) = (self.jobs.get(), job) {
            jobs.finish(id, state, background);
        }
    }

    /// Lets the collection tab reload after a document write / bulk operation.
    pub fn set_on_changed(&self, f: impl Fn(&AppWindow, &str, &str, &str) + Send + Sync + 'static) {
        *lock(&self.on_changed) = Some(Box::new(f));
    }

    /// Document writes are logged through `f` (the command log).
    pub fn set_log(&self, f: impl Fn(&str, String, u64) + Send + Sync + 'static) {
        *lock(&self.log) = Some(Box::new(f));
    }

    pub(crate) fn log_write(&self, session: &str, cmd: String, ms: u64) {
        if let Some(f) = lock(&self.log).as_ref() {
            f(session, cmd, ms);
        }
    }

    /// Undo entries of document-form writes go to `f` (the app-wide undo stack, `controllers::undo::record`).
    pub fn set_on_undo(&self, f: impl Fn(&str, &str, &str, lumio_domain::undo::UndoKind) + Send + Sync + 'static) {
        *lock(&self.on_undo) = Some(Box::new(f));
    }

    pub(crate) fn record_undo(&self, session: &str, db: &str, coll: &str, kind: lumio_domain::undo::UndoKind) {
        if let Some(f) = lock(&self.on_undo).as_ref() {
            f(session, db, coll, kind);
        }
    }

    /// "Open violators" opens a Query tab through `f` (`QueryTabs::open`).
    pub fn set_on_open_query(&self, f: impl Fn(&str, &str, &str) + Send + Sync + 'static) {
        *lock(&self.open_query) = Some(Box::new(f));
    }

    /// Opens a Query tab with `statement`; `false` when no query tabs are linked.
    pub(crate) fn open_query(&self, session: &str, db: &str, statement: &str) -> bool {
        let hook = lock(&self.open_query);
        let Some(f) = hook.as_ref() else { return false };
        f(session, db, statement);
        true
    }

    /// The diagram's "Open filter" applies its filter through `f` (`Nav::open_filter`).
    pub fn set_on_open_filter(&self, f: impl Fn(&str, &str, &str, String) + Send + Sync + 'static) {
        *lock(&self.open_filter) = Some(Box::new(f));
    }

    pub(crate) fn apply_filter(&self, session: &str, db: &str, coll: &str, filter: String) {
        if let Some(f) = lock(&self.open_filter).as_ref() {
            f(session, db, coll, filter);
        }
    }

    pub(crate) fn changed(&self, ui: &AppWindow, session: &str, db: &str, coll: &str) {
        if let Some(f) = lock(&self.on_changed).as_ref() {
            f(ui, session, db, coll);
        }
    }

    /// Environment label of a session (`""` when unknown).
    pub(crate) fn env_of(&self, session: &str) -> String {
        self.sessions.session_env(session).unwrap_or_default()
    }

    pub(crate) fn show(&self, ui: &AppWindow, screen: &str) {
        ui.global::<DocsUi>().set_screen(screen.into());
    }

    fn close_screen(&self) {
        *lock(&self.bulk) = None;
        // A run hidden with "Run in background" keeps its state (reopening shows its progress).
        lock(&self.import).take_if(|s| !s.is_running());
        lock(&self.export).take_if(|s| !s.is_running());
        self.b.with_ui(|ui| self.show(ui, ""));
    }

    fn sidebar_action(self: &Arc<Self>, row: usize, action: &str) {
        let Some((session, db, coll)) = self.sessions.row_target(row) else { return };
        match (action, coll) {
            ("insert", Some(coll)) => self.request_document(&session, &db, &coll, super::nav::DocMode::Insert, None),
            ("update-many", Some(coll)) => self.open_bulk(&session, &db, &coll, bulk::BulkMode::Update, "{}"),
            ("delete-many", Some(coll)) => self.open_bulk(&session, &db, &coll, bulk::BulkMode::Delete, "{}"),
            ("import", coll) if !db.is_empty() => self.open_import(&session, &db, coll.as_deref()),
            ("collections" | "indexcheck" | "diagram", None) if !db.is_empty() => self.request_database(&session, &db, action),
            ("new-coll", None) if !db.is_empty() => self.open_name_dialog(db::NameTarget::NewCollection { session, db }),
            ("new-db", None) => self.open_name_dialog(db::NameTarget::NewDatabase { session }),
            ("drop-db", None) if !db.is_empty() => self.request_drop_database(&session, &db),
            ("rename", Some(coll)) => self.open_name_dialog(db::NameTarget::Rename { session, db, coll }),
            ("duplicate", Some(coll)) => self.open_name_dialog(db::NameTarget::Duplicate { session, db, coll }),
            ("drop-coll", Some(coll)) => self.request_drop_or_truncate(session, db, vec![coll], true),
            ("truncate", Some(coll)) => self.request_drop_or_truncate(session, db, vec![coll], false),
            ("indexes" | "schema" | "info", Some(coll)) => self.request_admin(&session, &db, &coll, action),
            ("export", Some(coll)) => self.open_export(&session, &[(db, coll)]),
            ("export", None) => {
                let all: Vec<(String, String)> = self
                    .sessions
                    .palette_namespaces()
                    .into_iter()
                    .filter(|(s, _, d, _)| *s == session && (db.is_empty() || *d == db))
                    .map(|(_, _, d, c)| (d, c))
                    .collect();
                self.open_export(&session, &all);
            }
            _ => {}
        }
    }
}

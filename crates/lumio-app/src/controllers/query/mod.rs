//! Query work tabs (port of `QueryTab.svelte` and its stores). `Nav` owns their ids, order and which
//! one is shown (`show`); this keeps each tab's state. Each tab is bound to the session it was opened
//! on and has its own database picker. Per-tab editors and result grids are `Rc` widgets in thread-local registries (`editor`,
//! `grid`); everything else lives here behind a mutex so async completions can come back through
//! `Bridge::run`. Submodules: `run`, `results`, `explain_ui`, `library_ui`, `builder`.

pub mod builder;
pub mod builder_forms;
pub mod editor;
pub mod explain;
pub mod grid;
pub mod history;
pub mod library;
pub mod outcome;
#[cfg(test)]
mod compat_gate;
mod explain_ui;
mod library_ui;
mod results;
mod run;
#[cfg(test)]
pub mod ui_tests;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use lumio_core::bson_json::RawDoc;
use lumio_core::query_library::QueryNode;
use lumio_core::script::outcome::{ConsoleEntry, ExplainHint, ScriptOutcome};
use lumio_core::services::query;
use lumio_core::state::AppState;
use lumio_domain::explain_plan::ExplainSummary;
use lumio_domain::paging::page_count;
use lumio_domain::query_statement::{aggregate_template, method_head_at};
use lumio_domain::query_templates::{query_templates, template_insertion};
use lumio_domain::query_tree::folder_options;
use lumio_domain::script_outcome::{next_result_view, DisplayMode, ResultViewMode};
use lumio_editor::editor::HostCommand;
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::bridge::{lock, Bridge};
use crate::controllers::collection_tabs::DEPTH_KEY;
use crate::controllers::now_ms;
use crate::controllers::sessions::{parse_color, Sessions};
use crate::msg::{msg, raw};
use crate::prefs::Prefs;
use crate::{AppWindow, ConsoleRow, Msg, QueryUi};

use outcome::Recipe;

pub const PAGE_SIZE: usize = 50;
/// Console lines longer than this are collapsed (ConsolePane's `LARGE`).
const LONG_LINE: usize = 1500;
use crate::controllers::collection_query::QUERY_TIMEOUT_KEY as TIMEOUT_KEY;
const CAP_KEY: &str = "query-result-cap";
const CAP_UNLIMITED_KEY: &str = "query-result-cap-unlimited";
const SUPPRESS_KEY: &str = "suppress-destructive-warning";
const EDITOR_H_KEY: &str = "query-editor-height-px";
const MONGOSH_COMPAT: &str = include_str!("../../../../../docs/MONGOSH_COMPAT.md");

/// The result views of a query tab (0.6.0: Grid / Tree / Console + Explain; JSON is new).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum View {
    #[default]
    Grid,
    Tree,
    Json,
    Console,
    Explain,
}

impl View {
    pub fn key(self) -> &'static str {
        match self {
            View::Grid => "grid",
            View::Tree => "tree",
            View::Json => "json",
            View::Console => "console",
            View::Explain => "explain",
        }
    }
    pub fn parse(s: &str) -> Option<View> {
        Some(match s {
            "grid" => View::Grid,
            "tree" => View::Tree,
            "json" => View::Json,
            "console" => View::Console,
            "explain" => View::Explain,
            _ => return None,
        })
    }
    fn to_domain(self) -> ResultViewMode {
        match self {
            View::Grid | View::Json => ResultViewMode::Grid,
            View::Tree => ResultViewMode::Tree,
            View::Console => ResultViewMode::Console,
            View::Explain => ResultViewMode::Explain,
        }
    }
    /// `next_result_view` for this tab: JSON is kept like Grid.
    pub fn after_run(self, mode: DisplayMode, console: bool) -> View {
        match next_result_view(self.to_domain(), mode, console) {
            ResultViewMode::Grid if self == View::Json => View::Json,
            ResultViewMode::Grid => View::Grid,
            ResultViewMode::Tree => View::Tree,
            ResultViewMode::Console => View::Console,
            ResultViewMode::Explain => View::Explain,
        }
    }
}

/// A message for the UI: `key` "" = `arg` shown as is.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Text {
    pub key: String,
    pub arg: String,
}

impl crate::bridge::PanicError for Text {
    fn panicked() -> Self {
        Text::raw(<String as crate::bridge::PanicError>::panicked())
    }
}

/// A panicked run: its error, nothing to page.
impl crate::bridge::Recover for RunDone {
    fn panicked() -> Self {
        RunDone { outcome: Err(crate::bridge::PanicError::panicked()), page: None, total: None, elapsed_ms: 0, cap: 0 }
    }
}

impl Text {
    fn key(k: &str) -> Text {
        Text { key: k.into(), arg: String::new() }
    }
    fn raw(s: impl Into<String>) -> Text {
        Text { key: String::new(), arg: s.into() }
    }
    fn of_error(e: &lumio_core::error::AppError) -> Text {
        let m = crate::msg::error_msg(e);
        Text { key: m.key.to_string(), arg: m.arg.to_string() }
    }
}

fn to_msg(t: &Option<Text>) -> Msg {
    match t {
        Some(t) if t.key.is_empty() => raw(t.arg.as_str()),
        Some(t) => msg(&t.key, &[&t.arg]),
        None => Msg::default(),
    }
}

#[derive(Debug, Default)]
struct ExplainState {
    hint: Option<ExplainHint>,
    /// The editor changed after the run that produced `hint`.
    dirty: bool,
    summary: Option<ExplainSummary>,
    raw: String,
    prev: Option<ExplainSummary>,
    loading: bool,
    error: Option<Text>,
    /// Explain was asked for: show it once the run finishes.
    after_run: bool,
    gen: u64,
}

/// What a result area shows, kept to restore it after a builder preview.
#[derive(Debug, Clone, Default)]
struct ResultSnapshot {
    mode: Option<DisplayMode>,
    value_text: String,
    recipe: Option<Recipe>,
    page: usize,
    total: usize,
    capped: bool,
    /// The run's rows when capped, and whether the 48 MB byte cap (not the row cap) stopped it.
    cap_rows: usize,
    cap_bytes: bool,
    /// The single source collection `(db, coll)` of the rows (0.6.0 provenance: editable results).
    provenance: Option<(String, String)>,
    /// A pipeline that reshapes documents made the rows: read-only, with a notice.
    reshaped: bool,
}

pub struct Tab {
    pub id: u64,
    pub seq: u32,
    pub session: String,
    pub db: String,
    pub saved_id: Option<u32>,
    builder_mode: bool,
    view: View,
    running: bool,
    gen: u64,
    /// The page fetch in flight (its sequence number) and whether a builder preview is loading.
    page_loading: Option<u64>,
    preview_loading: bool,
    /// Cancel token of the tab's current run or page fetch (Stop and closing the tab set it).
    cancel: Arc<AtomicBool>,
    console: Vec<ConsoleEntry>,
    expanded: HashSet<usize>,
    elapsed_ms: Option<u64>,
    error: Option<Text>,
    result: ResultSnapshot,
    ack: Option<String>,
    explain: ExplainState,
    search: String,
    search_invalid: bool,
    has_selection: bool,
    can_builder: bool,
    /// The bottom pane shows the Command log tab (else Result), and is collapsed (0.6.0 `bottomTab` /
    /// `bottomCollapsed`).
    bottom_log: bool,
    bottom_collapsed: bool,
    builder: builder::Builder,
    /// The run's own result while a builder preview replaces it.
    preview_stash: Option<ResultSnapshot>,
    /// Builder preview shown: (stage, of).
    preview: Option<(usize, usize)>,
    /// The DocPeek drawer of the results.
    pub(crate) peek: crate::controllers::peek::PeekState,
}

impl Tab {
    fn mode(&self) -> DisplayMode {
        self.result.mode.unwrap_or(DisplayMode::None)
    }

    /// Run / Explain bring the Result tab back and expand the pane (0.6.0 `runQuery`).
    fn show_result(&mut self) {
        self.bottom_log = false;
        self.bottom_collapsed = false;
    }
}

/// A run waiting for the destructive / critical confirmation.
#[derive(Debug, Clone)]
struct Pending {
    tab: u64,
    session: String,
    db: String,
    script: String,
}

/// A run waiting for "Switch session before running?" (0.6.0 `pendingSessionSwitch`).
#[derive(Debug, Clone)]
struct PendingSwitch {
    tab: u64,
    to: String,
    script: String,
    /// An Explain asked for it (retried as Explain, not as a run of `script`).
    explain: bool,
}

/// Which kind of text to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunKind {
    All,
    Selection,
    Statement,
}

/// Everything a finished run brings back to the UI thread.
#[derive(Debug)]
pub struct RunDone {
    pub outcome: Result<ScriptOutcome, Text>,
    /// First page of a paged (cursorQuery) result.
    pub page: Option<Result<Vec<RawDoc>, Text>>,
    pub total: Option<Result<u64, Text>>,
    pub elapsed_ms: u64,
    /// The row cap the script ran with (0 = unlimited).
    pub cap: u64,
}

#[derive(Default)]
struct LibState {
    nodes: Vec<QueryNode>,
    loaded: bool,
    load_error: Option<String>,
    save_error: Option<String>,
    expanded: HashSet<u32>,
}

#[derive(Default)]
struct State {
    tabs: Vec<Tab>,
    /// The tab on screen (its work tab id).
    shown: Option<u64>,
    dialog: String,
    dialog_text: String,
    /// Second argument of the dialog message ("" = none).
    dialog_text2: String,
    dialog_prod: bool,
    pending: Option<Pending>,
    pending_switch: Option<PendingSwitch>,
    /// History "Load" waiting for "Replace?": (tab, script).
    replace_with: Option<(u64, String)>,
    /// The tab the Save dialog saves.
    save_tab: Option<u64>,
    /// Saved-query rename / new folder / delete target.
    name_target: Option<(String, Option<u32>)>,
    delete_target: Option<u32>,
    history_open: bool,
    history_query: String,
    history_this_tab: bool,
    history_errors: bool,
    history_expanded: Option<String>,
}

/// Field names sampled per `session/db/coll` for completion (`fieldSuggestions.ts`).
#[derive(Default)]
struct FieldCache {
    done: HashMap<String, Vec<String>>,
    inflight: HashSet<String>,
}

/// Where finished runs are logged (the command log: `ServerTabs::cmdlog`). Args: session, script, ms.
pub type LogHook = Box<dyn Fn(&str, String, u64) + Send + Sync>;

/// An open query tab as the workspace snapshot sees it: (session, database, editor text).
pub type OpenQueryTab = (String, String, String);
/// `(tab id, session, db, editor text version)` of an open query tab ([`QueryTabs::open_tab_versions`]).
pub type QueryTabVersion = (u64, String, String, u64);

pub struct QueryTabs {
    b: Bridge,
    sessions: Arc<Sessions>,
    prefs: Arc<Prefs>,
    st: Mutex<State>,
    lib: Mutex<LibState>,
    pub history: history::History,
    fields: Mutex<FieldCache>,
    /// Document form / export screens and the collection tabs (delete confirmation, open a tab).
    links: std::sync::OnceLock<(Arc<crate::controllers::docs::Docs>, Arc<crate::controllers::collection_tabs::CollectionTabs>)>,
    log: Mutex<Option<LogHook>>,
    nav: std::sync::OnceLock<std::sync::Weak<crate::controllers::nav_ctl::Nav>>,
}

impl QueryTabs {
    pub fn new(b: Bridge, sessions: Arc<Sessions>, prefs: Arc<Prefs>) -> Arc<QueryTabs> {
        let history = history::History::load(&prefs, now_ms());
        Arc::new(QueryTabs {
            b,
            sessions,
            prefs,
            st: Mutex::new(State::default()),
            lib: Mutex::new(LibState::default()),
            history,
            fields: Mutex::new(FieldCache::default()),
            links: std::sync::OnceLock::new(),
            log: Mutex::new(None),
            nav: std::sync::OnceLock::new(),
        })
    }

    pub fn set_nav(&self, nav: std::sync::Weak<crate::controllers::nav_ctl::Nav>) {
        let _ = self.nav.set(nav);
    }

    pub(crate) fn nav(&self) -> Option<Arc<crate::controllers::nav_ctl::Nav>> {
        self.nav.get().and_then(std::sync::Weak::upgrade)
    }

    /// A new Query tab through `Nav` (it owns the work tab ids and order).
    pub(crate) fn open_through_nav(&self, session: &str, db: &str, statement: &str, saved_id: Option<u32>) -> Option<u64> {
        self.nav()?.open_query(Some(session), Some(db), statement, saved_id)
    }

    /// The saved query's library name, while it exists.
    pub fn saved_name(&self, id: u32) -> Option<String> {
        library::query_name(&lock(&self.lib).nodes, id)
    }

    /// Links the document form / export screens and the collection tabs (row menu, drawer, delete).
    pub fn set_links(&self, docs: Arc<crate::controllers::docs::Docs>, tabs: Arc<crate::controllers::collection_tabs::CollectionTabs>) {
        let _ = self.links.set((docs, tabs));
    }

    /// Finished runs go to `f` (the command log).
    pub fn set_log(&self, f: impl Fn(&str, String, u64) + Send + Sync + 'static) {
        *lock(&self.log) = Some(Box::new(f));
    }

    fn log_run(&self, session: &str, script: &str, ms: u64) {
        if let Some(f) = lock(&self.log).as_ref() {
            f(session, script.to_string(), ms);
        }
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        editor::wire(ui);
        let g = ui.global::<QueryUi>();
        macro_rules! on {
            ($setter:ident, |$me:ident $(, $arg:ident)*| $body:expr) => {{
                let $me = self.clone();
                g.$setter(move |$($arg),*| $body);
            }};
        }
        on!(on_command, |me, c| me.command(c.as_str()));
        on!(on_sidebar_new, |me, i| me.sidebar_new(i.max(0) as usize));
        on!(on_run, |me| me.run_shown(RunKind::All));
        on!(on_run_selection, |me| me.run_shown(RunKind::Selection));
        on!(on_run_statement, |me| me.run_shown(RunKind::Statement));
        on!(on_cancel, |me| me.cancel());
        on!(on_explain, |me| me.explain());
        on!(on_save, |me| me.save());
        on!(on_format, |_me| {});
        on!(on_insert_template, |me, i| me.insert_template(i));
        on!(on_set_mode, |me, m| me.set_mode(m.as_str()));
        on!(on_editor_height_changed, |me, h| me.prefs.set(EDITOR_H_KEY, &if h > 0.0 { format!("{}", h.round() as i64) } else { String::new() }));
        on!(on_set_view, |me, v| me.set_view(v.as_str()));
        on!(on_set_bottom, |me, v| me.with_active(|t| t.bottom_log = v.as_str() == "log"));
        on!(on_preview_back, |me| me.clear_preview());
        on!(on_page_to, |me, p| me.page_to(p.max(1) as usize));
        on!(on_search_changed, |me, t| me.set_search(t.as_str()));
        g.on_table_event(|e| grid::route(0, e));
        g.on_tree_event(|e| grid::route(1, e));
        g.on_json_event(|e| grid::route(2, e));
        on!(on_peek_action, |me, a| me.peek_action(a.as_str()));
        on!(on_peek_toggle, |me, i| me.peek_toggle(i.max(0) as usize));
        on!(on_peek_follow, |me, i, _x, _y| me.peek_follow_field(i.max(0) as usize));
        on!(on_peek_draft_edited, |me, t| me.peek_draft_edited(t.as_str()));
        on!(on_peek_resize, |me, w| me.peek_resize(w));
        on!(on_console_clear, |me| me.with_active(|t| {
            t.console.clear();
            t.expanded.clear();
        }));
        on!(on_console_toggle, |me, i| me.with_active(|t| {
            let i = i.max(0) as usize;
            if !t.expanded.remove(&i) {
                t.expanded.insert(i);
            }
        }));
        on!(on_console_copy, |me, i| me.console_copy(i.max(0) as usize));
        on!(on_move_match_first, |me| me.move_match_first());
        on!(on_copy_suggestion, |me| me.copy_suggestion());
        on!(on_create_index, |me| me.ask_create_index());
        on!(on_refresh_explain, |me| me.start_explain());
        on!(on_settings_changed, |me| me.settings_changed());
        on!(on_dialog_confirm, |me| me.dialog_confirm(false));
        on!(on_dialog_dont_ask, |me| me.dialog_confirm(true));
        on!(on_dialog_cancel, |me| me.dialog_cancel());
        on!(on_history_changed, |me| me.history_changed());
        on!(on_history_toggle, |me, id| me.history_toggle(id.as_str()));
        on!(on_history_load, |me, id| me.history_load(id.as_str()));
        on!(on_history_open_tab, |me, id| me.history_open_tab(id.as_str()));
        on!(on_history_clear, |me| {
            me.history.clear(&me.prefs);
            me.refresh();
        });
        on!(on_history_close, |me| {
            lock(&me.st).history_open = false;
            me.refresh();
        });
        on!(on_saved_click, |me, id| me.saved_click(id.max(0) as u32));
        on!(on_saved_action, |me, id, a| me.saved_action(u32::try_from(id).ok(), a.as_str()));
        on!(on_saved_move, |me, id, row| me.saved_move(id.max(0) as u32, row));
        self.wire_builder(ui);
        self.push_settings(ui);
        self.load_library();
        self.refresh();
    }

    // ---- prefs ------------------------------------------------------------------------------

    fn timeout_ms(&self) -> u64 {
        crate::controllers::collection_query::query_timeout_ms(self.prefs.get(TIMEOUT_KEY).as_deref())
    }
    fn cap(&self) -> u64 {
        self.prefs.get(CAP_KEY).and_then(|v| v.parse::<f64>().ok()).filter(|n| *n > 0.0).map_or(1000, |n| n as u64)
    }
    fn cap_unlimited(&self) -> bool {
        self.prefs.get(CAP_UNLIMITED_KEY).as_deref() == Some("true")
    }
    fn depth(&self) -> Option<usize> {
        match self.prefs.get(DEPTH_KEY).as_deref() {
            Some("all") => None,
            Some(v) => v.parse::<f64>().ok().filter(|n| *n > 0.0).map_or(Some(1), |n| Some(n as usize)),
            None => Some(1),
        }
    }

    fn push_settings(&self, ui: &AppWindow) {
        let g = ui.global::<QueryUi>();
        g.set_timeout_text(self.timeout_ms().to_string().into());
        g.set_cap_text(self.cap().to_string().into());
        g.set_cap_unlimited(self.cap_unlimited());
        g.set_record_history(history::record_enabled(&self.prefs));
        let h = self.prefs.get(EDITOR_H_KEY).and_then(|v| v.parse::<f32>().ok()).filter(|h| *h > 0.0).unwrap_or(0.0);
        g.set_editor_height(h);
    }

    /// The settings popover changed: store valid values under the 0.6.0 keys.
    fn settings_changed(&self) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<QueryUi>();
        if let Ok(n) = g.get_timeout_text().trim().parse::<f64>() {
            if n >= 1.0 {
                self.prefs.set(TIMEOUT_KEY, &(n.floor() as u64).to_string());
            }
        }
        if let Ok(n) = g.get_cap_text().trim().parse::<f64>() {
            if n >= 1.0 {
                self.prefs.set(CAP_KEY, &(n.floor() as u64).to_string());
            }
        }
        self.prefs.set(CAP_UNLIMITED_KEY, if g.get_cap_unlimited() { "true" } else { "false" });
        self.prefs.set(history::RECORD_KEY, if g.get_record_history() { "true" } else { "false" });
    }

    // ---- tabs ------------------------------------------------------------------------------

    /// Creates the state of work tab `id` (`seq` = its "Query #n") on `session` with `statement` and
    /// shows it. Called by `Nav::open_query`. UI thread only.
    pub fn open(self: &Arc<Self>, id: u64, seq: u32, session: &str, db: &str, statement: &str, saved_id: Option<u32>) {
        {
            let mut st = lock(&self.st);
            st.tabs.push(Tab {
                id,
                seq,
                session: session.into(),
                db: db.into(),
                saved_id,
                builder_mode: false,
                view: View::Grid,
                running: false,
                gen: 0,
                page_loading: None,
                preview_loading: false,
                cancel: Arc::default(),
                console: Vec::new(),
                expanded: HashSet::new(),
                elapsed_ms: None,
                error: None,
                result: ResultSnapshot::default(),
                ack: None,
                explain: ExplainState::default(),
                search: String::new(),
                search_invalid: false,
                has_selection: false,
                can_builder: is_aggregate(statement),
                bottom_log: false,
                bottom_collapsed: false,
                builder: builder::Builder::default(),
                preview_stash: None,
                preview: None,
                peek: crate::controllers::peek::PeekState::default(),
            });
            st.shown = Some(id);
        }
        if let Some(ui) = self.b.ui.upgrade() {
            let me = self.clone();
            let on_change = move |text_changed: bool| me.editor_changed(id, text_changed);
            let me = self.clone();
            let on_host = move |c: HostCommand| match c {
                HostCommand::Run => me.run_shown(RunKind::All),
                HostCommand::RunSelection => me.run_shown(RunKind::Selection),
                HostCommand::Explain => me.explain(),
                HostCommand::Format => me.format(id),
            };
            let me = self.clone();
            let me2 = self.clone();
            let src = editor::source(move || me.tab_collections(id), move |coll| me2.fields_for(id, coll));
            editor::create(&ui, id, statement, on_change, on_host, src);
            let me = self.clone();
            grid::create(&ui, id, self.depth(), move |v, a| me.grid_action(id, v, a));
        }
        self.refresh();
    }

    /// The work tab on screen (`None`: no query tab shown).
    pub fn show(self: &Arc<Self>, id: Option<u64>) {
        let changed = {
            let mut st = lock(&self.st);
            let changed = st.shown != id;
            st.shown = id;
            changed
        };
        if changed {
            self.refresh();
        } else if let Some(id) = id {
            // Unchanged tab: only its database label can have moved (focused session / selection).
            let db = self.current_db(id);
            self.b.with_ui(|ui| ui.global::<QueryUi>().set_db_label(db.into()));
        }
    }

    /// Releases work tab `id` (its editor and result grids).
    pub fn close_id(self: &Arc<Self>, id: u64) {
        let found = {
            let mut st = lock(&self.st);
            let before = st.tabs.len();
            // Its run (script, page, count) stops too.
            st.tabs.retain(|t| {
                if t.id == id {
                    t.cancel.store(true, Ordering::Relaxed);
                }
                t.id != id
            });
            if st.shown == Some(id) {
                st.shown = None;
            }
            before != st.tabs.len()
        };
        if found {
            editor::remove(id);
            grid::remove(id);
            self.refresh();
        }
    }

    /// The open tabs in strip order with the shown one (workspace snapshot). UI thread only (the
    /// editor text lives in the thread-local editors).
    pub fn open_tabs(&self) -> (Vec<OpenQueryTab>, Option<usize>) {
        let (tabs, active): (Vec<(u64, String, String)>, Option<usize>) = {
            let st = lock(&self.st);
            (st.tabs.iter().map(|t| (t.id, t.session.clone(), t.db.clone())).collect(), st.shown.and_then(|id| st.tabs.iter().position(|t| t.id == id)))
        };
        (tabs.into_iter().map(|(id, session, db)| (session, db, editor::text(id))).collect(), active)
    }

    /// What [`Self::open_tabs`] captures, with each text's version instead of the text: `(tab id,
    /// session, db, version)` per tab and the shown one. Cheap: the workspace autosave compares it
    /// to skip an unchanged snapshot. UI thread only.
    pub fn open_tab_versions(&self) -> (Vec<QueryTabVersion>, Option<usize>) {
        let st = lock(&self.st);
        let tabs = st.tabs.iter().map(|t| (t.id, t.session.clone(), t.db.clone(), editor::version(t.id))).collect();
        (tabs, st.shown.and_then(|id| st.tabs.iter().position(|t| t.id == id)))
    }

    /// The last open tab of `session` holding `script` (workspace restore finds the tab it reopened).
    /// UI thread only.
    pub fn find_by_script(&self, session: &str, script: &str) -> Option<u64> {
        let ids: Vec<u64> = lock(&self.st).tabs.iter().filter(|t| t.session == session).map(|t| t.id).collect();
        ids.into_iter().rev().find(|id| editor::text(*id) == script)
    }

    /// "New aggregate…" / "New aggregate query": `db.getCollection("<coll>").aggregate([...])`.
    pub fn open_new(self: &Arc<Self>, session: &str, db: &str, coll: &str) -> Option<u64> {
        let db = if db.is_empty() { self.default_db(session) } else { db.to_string() };
        self.open_through_nav(session, &db, &aggregate_template(coll), None)
    }

    /// The first user database of `session` (system databases last), "" when none is known.
    pub fn default_db(&self, session: &str) -> String {
        let dbs = self.sessions.databases(session);
        dbs.iter().find(|d| !matches!(d.as_str(), "admin" | "local" | "config")).or(dbs.first()).cloned().unwrap_or_default()
    }

    fn sidebar_new(self: &Arc<Self>, row: usize) {
        if let Some((session, db, coll)) = self.sessions.row_target(row) {
            self.open_new(&session, &db, coll.as_deref().unwrap_or(""));
        }
    }

    /// Menu bar / palette entries.
    pub fn command(self: &Arc<Self>, cmd: &str) {
        match cmd {
            "new" => {
                if let Some(nav) = self.nav() {
                    nav.new_query();
                }
            }
            "compat" => {
                self.set_dialog("compat", "", false);
            }
            "history" => {
                let opened = self.active_id().is_none();
                if opened {
                    match self.sessions.active_session() {
                        Some(s) => {
                            self.open_new(&s.id, "", "");
                        }
                        None => return self.b.with_ui(|ui| ui.global::<crate::ConnUi>().set_manager_open(true)),
                    }
                }
                {
                    let mut st = lock(&self.st);
                    st.history_open = !st.history_open;
                }
                self.refresh();
            }
            "save" => self.save(),
            // View > toggle log while a query tab is shown (0.6.0 `toggleLog`): its bottom pane.
            "toggle-log" => self.with_active(|t| t.bottom_collapsed = !t.bottom_collapsed),
            _ => {}
        }
    }

    fn active_id(&self) -> Option<u64> {
        let st = lock(&self.st);
        st.shown.filter(|id| st.tabs.iter().any(|t| t.id == *id))
    }

    /// Runs `f` on tab `id` (if still open).
    fn with_tab<R>(&self, id: u64, f: impl FnOnce(&mut Tab) -> R) -> Option<R> {
        let mut st = lock(&self.st);
        st.tabs.iter_mut().find(|t| t.id == id).map(f)
    }

    /// Runs `f` on the shown tab, then refreshes the window.
    fn with_active(self: &Arc<Self>, f: impl FnOnce(&mut Tab)) {
        if let Some(id) = self.active_id() {
            self.with_tab(id, f);
            self.refresh();
        }
    }

    fn tab_collections(&self, id: u64) -> Vec<String> {
        let Some((session, db)) = self.with_tab(id, |t| (t.session.clone(), t.db.clone())) else { return Vec::new() };
        self.sessions.coll_context(&session, &db).map(|c| c.2).unwrap_or_default()
    }

    /// Sampled field paths of `coll` for completion; starts the sample on first use.
    fn fields_for(self: &Arc<Self>, id: u64, coll: &str) -> Option<Vec<String>> {
        let (session, db) = self.with_tab(id, |t| (t.session.clone(), t.db.clone()))?;
        let key = format!("{session}:{db}.{coll}");
        {
            let mut f = lock(&self.fields);
            if let Some(v) = f.done.get(&key) {
                return Some(v.clone());
            }
            if !f.inflight.insert(key.clone()) {
                return None;
            }
        }
        let (core, coll, timeout) = (self.b.core.clone(), coll.to_string(), self.timeout_ms());
        let me = self.clone();
        self.b.run(
            async move {
                let docs = query::sample_documents(session, db, coll, Some("{}".into()), 50, Some(timeout), core.clone(), core.state::<AppState>()).await.unwrap_or_default();
                let parsed: Vec<lumio_domain::doc::Doc> = docs.iter().filter_map(|d| serde_json::from_str(d.get()).ok()).collect();
                lumio_domain::schema::infer_schema(&parsed).fields.into_iter().map(|f| f.path).collect::<Vec<String>>()
            },
            move |_, paths| {
                let mut f = lock(&me.fields);
                f.inflight.remove(&key);
                f.done.insert(key, paths);
            },
        );
        None
    }

    fn editor_changed(self: &Arc<Self>, id: u64, text_changed: bool) {
        let sel = editor::selection(id);
        let text = if text_changed { Some(editor::text(id)) } else { None };
        let has_sel = sel.is_some_and(|(a, b)| {
            let t = editor::text(id);
            t.chars().skip(a).take(b - a).any(|c| !c.is_whitespace())
        });
        let changed = self
            .with_tab(id, |t| {
                let before = (t.has_selection, t.can_builder);
                t.has_selection = has_sel;
                if let Some(text) = &text {
                    t.explain.dirty = true;
                    t.can_builder = is_aggregate(text);
                }
                before != (t.has_selection, t.can_builder)
            })
            .unwrap_or(false);
        if changed && self.active_id() == Some(id) {
            self.refresh();
        }
    }

    /// The session the strip shows for tab `id` (the focused one): where its runs are meant to go.
    fn intended_session(&self, id: u64) -> Option<String> {
        self.nav()?.work_session(id)
    }

    /// The database runs go to: the selected one of the session the strip shows (0.6.0 `currentDb`);
    /// "" when none is selected. Only without `Nav` (unit tests) the tab's own.
    fn current_db(&self, id: u64) -> String {
        let nav_db = self.nav().map(|n| n.work_db(id));
        pick_db(nav_db, || self.with_tab(id, |t| t.db.clone()).unwrap_or_default())
    }

    /// The switch gate (0.6.0 `guardSessionSwitch`): when `intended` is not the tab's own session, stash the
    /// retry, ask, and return true (the caller stops).
    fn gate_switch(self: &Arc<Self>, id: u64, intended: Option<String>, script: String, explain: bool) -> bool {
        let Some(session) = self.with_tab(id, |t| t.session.clone()) else { return false };
        let Some(to) = intended.filter(|to| *to != session) else { return false };
        let labels = (self.session_label(&session), self.session_label(&to));
        lock(&self.st).pending_switch = Some(PendingSwitch { tab: id, to, script, explain });
        self.set_dialog2("switch-session", &labels.0, &labels.1, false);
        true
    }

    fn session_label(&self, session: &str) -> String {
        self.sessions.session_info(session).map(|i| i.label).unwrap_or_else(|| session.to_string())
    }

    /// 0.6.0 `rebindSession`: the tab's runs go to `session` from now on.
    pub fn rebind_session(self: &Arc<Self>, id: u64, session: &str) {
        self.with_tab(id, |t| t.session = session.to_string());
        self.refresh();
    }

    fn set_mode(self: &Arc<Self>, mode: &str) {
        let Some(id) = self.active_id() else { return };
        if mode == "builder" {
            self.builder_sync_from_script(id);
            self.with_tab(id, |t| t.builder_mode = t.can_builder);
        } else {
            self.with_tab(id, |t| t.builder_mode = false);
        }
        self.refresh();
    }

    fn set_view(self: &Arc<Self>, v: &str) {
        let Some(view) = View::parse(v) else { return };
        let mut need_explain = false;
        self.with_active(|t| {
            t.view = view;
            need_explain = view == View::Explain && t.explain.summary.is_none() && !t.explain.loading && t.explain.hint.is_some();
        });
        if need_explain {
            self.start_explain();
        }
    }

    fn set_search(self: &Arc<Self>, text: &str) {
        let Some(id) = self.active_id() else { return };
        let re = lumio_domain::search::compile_search(text);
        let invalid = !text.is_empty() && re.is_none();
        grid::set_search(id, re);
        self.with_active(|t| {
            t.search = text.to_string();
            t.search_invalid = invalid;
        });
    }

    fn insert_template(self: &Arc<Self>, index: i32) {
        let Some(id) = self.active_id() else { return };
        let text = editor::text(id);
        let coll = method_head_at(&text, text.chars().count()).map(|h| h.coll).filter(|c| !c.is_empty()).unwrap_or_else(|| "collection".into());
        let Some(t) = usize::try_from(index).ok().and_then(|i| query_templates(&coll).into_iter().nth(i)) else { return };
        let (from, to) = editor::selection(id).unwrap_or_else(|| {
            let c = editor::caret(id);
            (c, c)
        });
        let (insert, caret) = template_insertion(&text, from, to, &t.text);
        editor::replace_range(id, from, to, &insert, caret);
        editor::focus(id);
    }

    fn console_copy(self: &Arc<Self>, i: usize) {
        let Some(id) = self.active_id() else { return };
        if let Some(text) = self.with_tab(id, |t| t.console.get(i).map(|e| e.text.clone())).flatten() {
            self.b.with_ui(|ui| {
                ui.invoke_copy_text(text.into());
                ui.set_status(msg("about_dialog_copied", &[]));
            });
        }
    }

    fn set_dialog(self: &Arc<Self>, dialog: &str, text: &str, prod: bool) {
        self.set_dialog2(dialog, text, "", prod);
    }

    fn set_dialog2(self: &Arc<Self>, dialog: &str, text: &str, text2: &str, prod: bool) {
        {
            let mut st = lock(&self.st);
            st.dialog = dialog.into();
            st.dialog_text = text.into();
            st.dialog_text2 = text2.into();
            st.dialog_prod = prod;
        }
        self.b.with_ui(|ui| {
            let g = ui.global::<QueryUi>();
            g.set_dialog_input("".into());
            if dialog == "compat" {
                g.set_compat_text(MONGOSH_COMPAT.into());
            }
        });
        self.refresh();
    }

    fn dialog_cancel(self: &Arc<Self>) {
        if lock(&self.st).dialog == "switch-session" {
            return self.cancel_switch();
        }
        {
            let mut st = lock(&self.st);
            st.dialog.clear();
            st.pending = None;
            st.replace_with = None;
            st.save_tab = None;
            st.name_target = None;
            st.delete_target = None;
        }
        self.refresh();
    }

    fn dialog_confirm(self: &Arc<Self>, dont_ask: bool) {
        let (dialog, prod) = {
            let st = lock(&self.st);
            (st.dialog.clone(), st.dialog_prod)
        };
        let input = self.b.ui.upgrade().map(|ui| ui.global::<QueryUi>().get_dialog_input().to_string()).unwrap_or_default();
        match dialog.as_str() {
            "destructive" | "critical" => {
                if dialog == "critical" && input != lock(&self.st).dialog_text {
                    return;
                }
                if dont_ask && !prod {
                    self.prefs.set(SUPPRESS_KEY, "true");
                }
                let p = {
                    let mut st = lock(&self.st);
                    st.dialog.clear();
                    st.pending.take()
                };
                if let Some(p) = p {
                    // The run only goes ahead on the session the confirm was raised for.
                    let same = self.with_tab(p.tab, |t| t.session == p.session).unwrap_or(false);
                    if same {
                        self.execute(p.tab, &p.db, &p.script, true);
                    } else {
                        self.with_tab(p.tab, |t| t.error = Some(Text::key("script_confirm_session_changed")));
                    }
                }
            }
            "switch-session" => return self.confirm_switch(),
            "replace" => {
                let r = {
                    let mut st = lock(&self.st);
                    st.dialog.clear();
                    st.replace_with.take()
                };
                if let Some((id, script)) = r {
                    editor::set_text(id, &script);
                }
            }
            "save" => return self.submit_save(input.trim()),
            "name" => return self.submit_name(input.trim()),
            "delete-saved" => return self.submit_delete(),
            "create-index" => {
                lock(&self.st).dialog.clear();
                self.create_index();
            }
            _ => lock(&self.st).dialog.clear(),
        }
        self.refresh();
    }

    // ---- format ----------------------------------------------------------------------------

    /// Editor menu "Format" (0.6.0 `CodeEditor.format`): the whole script through js-beautify,
    /// applied as one undoable edit when it changed. The result is dropped when the
    /// text changed while it was being formatted, so typing is never overwritten.
    fn format(&self, id: u64) {
        let src = editor::text(id);
        let input = src.clone();
        let work = async move { tokio::task::spawn_blocking(move || lumio_core::script::format::beautify(&input)).await.ok() };
        self.b.run(work, move |_, r| {
            if let Some(Ok(formatted)) = r {
                apply_format(id, &src, &formatted);
            }
        });
    }

    // ---- push ------------------------------------------------------------------------------

    /// Pushes the strip and the shown tab to the window.
    pub fn refresh(self: &Arc<Self>) {
        self.b.with_ui(|ui| self.push(ui));
    }

    fn push(&self, ui: &AppWindow) {
        let g = ui.global::<QueryUi>();
        // Nav's lock is taken before ours is held.
        let shown = lock(&self.st).shown;
        let nav_db = self.nav().map(|n| shown.and_then(|id| n.work_db(id)));
        let st = lock(&self.st);
        g.set_dialog(st.dialog.as_str().into());
        g.set_dialog_text(st.dialog_text.as_str().into());
        g.set_dialog_text2(st.dialog_text2.as_str().into());
        g.set_dialog_prod(st.dialog_prod);
        g.set_name_mode(st.name_target.as_ref().map(|t| t.0.clone()).unwrap_or_default().into());
        g.set_history_open(st.history_open);
        // Library panel + save dialog folders.
        {
            let lib = lock(&self.lib);
            g.set_saved(ModelRc::new(VecModel::from(library::rows(&lib.nodes, &lib.expanded))));
            g.set_saved_error(match (&lib.load_error, &lib.save_error) {
                (Some(_), _) => msg("saved_queries_blocked_hint", &[]),
                (None, Some(e)) => raw(e.as_str()),
                _ => Msg::default(),
            });
            g.set_save_blocked(lib.load_error.is_some());
            if st.dialog == "save" {
                let labels: Vec<slint::SharedString> = folder_options(&library::tree_nodes(&lib.nodes), "/").into_iter().map(|f| f.label.into()).collect();
                g.set_folder_labels(ModelRc::new(VecModel::from(labels)));
            }
        }
        let tab = st.shown.and_then(|id| st.tabs.iter().find(|t| t.id == id));
        if st.history_open {
            let list = self.history.entries();
            g.set_history_any(!list.is_empty());
            let tab_filter = if st.history_this_tab { tab.map(|t| t.id as i64) } else { None };
            g.set_history(ModelRc::new(VecModel::from(history::rows(&list, &st.history_query, tab_filter, st.history_errors, st.history_expanded.as_deref(), now_ms()))));
        }
        editor::show(ui, tab.map(|t| t.id));
        grid::show(ui, tab.map(|t| t.id));
        let Some(t) = tab else {
            // No tab shown: drop the last tab's result texts so they are not kept until the next one.
            g.set_loading(false);
            g.set_value_text(Default::default());
            g.set_console(ModelRc::default());
            g.set_flow(ModelRc::default());
            g.set_advice(ModelRc::default());
            g.set_raw_explain(Default::default());
            g.set_peek(Default::default());
            g.set_peek_draft(Default::default());
            return;
        };
        self.push_peek(ui, t);
        let info = self.sessions.session_info(&t.session);
        g.set_seq(t.seq as i32);
        g.set_session_label(info.as_ref().map(|i| i.label.clone()).unwrap_or_default().into());
        g.set_session_color(info.as_ref().and_then(|i| parse_color(&i.color)).unwrap_or_default());
        g.set_read_only(info.as_ref().is_some_and(|i| i.read_only));
        g.set_session_live(info.as_ref().is_some_and(|i| i.live));
        g.set_db_label(pick_db(nav_db, || t.db.clone()).into());
        g.set_running(t.running);
        g.set_loading(t.page_loading.is_some() || t.preview_loading);
        g.set_has_selection(t.has_selection);
        g.set_can_builder(t.can_builder);
        g.set_mode(if t.builder_mode { "builder" } else { "script" }.into());
        g.set_view(t.view.key().into());
        g.set_bottom_log(t.bottom_log);
        g.set_bottom_collapsed(t.bottom_collapsed);
        let display = match t.mode() {
            DisplayMode::GridEditable | DisplayMode::GridReadonly => "docs",
            DisplayMode::Value => "value",
            DisplayMode::Ack => "ack",
            DisplayMode::None => "none",
        };
        g.set_display(display.into());
        g.set_value_text(t.result.value_text.as_str().into());
        g.set_error(to_msg(&t.error));
        g.set_capped(t.result.capped);
        g.set_reshaped(t.result.reshaped);
        // The cap that applied to this run: the rows it kept, and why it stopped.
        g.set_cap(t.result.cap_rows as i32);
        g.set_cap_bytes(t.result.cap_bytes);
        g.set_elapsed(t.elapsed_ms.map(|ms| format!("{ms} ms")).unwrap_or_default().into());
        g.set_stale(false);
        let paged = t.result.recipe.as_ref().is_some_and(|r| r.fixed_limit.is_none());
        g.set_paged(paged);
        g.set_page(t.result.page.max(1) as i32);
        g.set_page_count(page_count(t.result.total, PAGE_SIZE).max(1) as i32);
        g.set_total(t.result.total as i32);
        g.set_search(t.search.as_str().into());
        g.set_search_invalid(t.search_invalid);
        // Console.
        let rows: Vec<ConsoleRow> = t
            .console
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let long = e.text.chars().count() > LONG_LINE;
                let expanded = t.expanded.contains(&i);
                let text = if long && !expanded { format!("{}…", e.text.chars().take(LONG_LINE).collect::<String>()) } else { e.text.clone() };
                ConsoleRow { text: text.into(), error: e.level == "error", long, expanded }
            })
            .collect();
        g.set_console(ModelRc::new(VecModel::from(rows)));
        // Explain.
        let ex = &t.explain;
        g.set_explain_loading(ex.loading);
        g.set_explain_error(to_msg(&ex.error));
        g.set_has_explain(ex.summary.is_some());
        if let Some(s) = &ex.summary {
            let suggestion = Self::suggestion(t);
            g.set_verdict(explain::verdict_key(s).into());
            g.set_verdict_text(explain::verdict_text(s));
            g.set_total_time(explain::total_time(s).into());
            let (a, b, c) = explain::efficiency_parts(s).unwrap_or_default();
            g.set_eff_examined(a.into());
            g.set_eff_returned(b.into());
            g.set_eff_pct(c.into());
            g.set_flow(ModelRc::new(VecModel::from(explain::flow(s))));
            let pipeline: Option<Vec<String>> = (ex.hint.as_ref().is_some_and(|h| h.cursor_kind == "agg")).then(|| t.builder.enabled_names());
            let (advice, can_move) = explain::advice(s, pipeline.as_deref(), suggestion.is_some());
            g.set_advice(ModelRc::new(VecModel::from(advice)));
            g.set_advice_move(can_move && t.can_builder);
            g.set_suggestion(suggestion.map(|s| s.snippet).unwrap_or_default().into());
            g.set_has_prev(ex.prev.is_some());
            if let Some(p) = &ex.prev {
                g.set_prev_verdict(explain::verdict_key(p).into());
                g.set_prev_verdict_text(explain::verdict_text(p));
                g.set_improvement(explain::improvement(p, s).map_or(Msg::default(), |n| msg("explain_pane_improvement", &[&n.to_string()])));
            } else {
                g.set_improvement(Msg::default());
            }
            g.set_raw_explain(ex.raw.as_str().into());
        }
        self.push_builder(ui, t);
    }
}

/// The completion of "Format": replaces the editor text of tab `id` with `formatted` (one undoable
/// edit) unless it is unchanged or the text is no longer `src`. Returns whether it was applied.
/// UI thread only.
pub(crate) fn apply_format(id: u64, src: &str, formatted: &str) -> bool {
    if formatted == src || editor::text(id) != src {
        return false;
    }
    editor::set_text(id, formatted);
    editor::focus(id);
    true
}

/// The database of a run: with `Nav` its selected one ("" when none, never the tab's own: it may name
/// a database of another server); without `Nav` the tab's own.
fn pick_db(nav_db: Option<Option<String>>, own: impl FnOnce() -> String) -> String {
    match nav_db {
        Some(db) => db.unwrap_or_default(),
        None => own(),
    }
}

fn is_aggregate(text: &str) -> bool {
    method_head_at(text, text.chars().count()).is_some_and(|h| h.method == "aggregate")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views_after_a_run_follow_0_6_0_and_keep_json() {
        assert_eq!(View::Grid.after_run(DisplayMode::None, true), View::Console, "console-only output jumps to Console");
        assert_eq!(View::Console.after_run(DisplayMode::GridReadonly, true), View::Grid);
        assert_eq!(View::Explain.after_run(DisplayMode::Value, false), View::Grid);
        assert_eq!(View::Tree.after_run(DisplayMode::GridEditable, false), View::Tree);
        assert_eq!(View::Json.after_run(DisplayMode::GridEditable, false), View::Json);
        for v in [View::Grid, View::Tree, View::Json, View::Console, View::Explain] {
            assert_eq!(View::parse(v.key()), Some(v));
        }
    }

    #[test]
    fn the_compat_doc_is_bundled() {
        assert!(MONGOSH_COMPAT.starts_with("# mongosh compatibility"));
    }
}

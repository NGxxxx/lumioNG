//! The app command registry (port of the `commands` map of `+page.svelte`, `GlobalShortcuts.svelte`
//! and the quit confirmation): every menu item, global shortcut and palette command runs through
//! [`Commands::run`] with its 0.6.0 command id (`lumio_domain::commands`), and is refused while it is
//! disabled or a window-level dialog is open.
//!
//! Keys: menu items carry the shortcuts Slint can express (`@keys`, matched by the menu bar before any
//! widget); the root `capture-key-pressed` hands every other key press to [`global_command`], which
//! matches the 0.6.0 combos with `lumio_domain::shortcuts::matches_event`.

use std::sync::{Arc, OnceLock};

use lumio_domain::commands::shortcut;
use lumio_domain::shortcuts::{format_combo, matches_event, KeyPress, Platform};
use lumio_domain::toolbar_layout::{toolbar_for, ToolbarStyle, ViewKey};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use super::collection_tabs::CollectionTabs;
use super::docs::Docs;
use super::nav::{crumb, CollectionView, DocMode, HostSection, Page, WorkKind, Zone};
use super::nav_ctl::{Nav, NavSnapshot};
use super::query::QueryTabs;
use super::server::ServerTabs;
use super::sessions::Sessions;
use super::settings::Settings;
use crate::bridge::Bridge;
use crate::msg::msg;
use crate::{AppWindow, CollUi, ConnUi, Msg, NavUi, QueryUi, ServerUi, ShellUi, ToolbarItem};

/// Commands the root key handler dispatches (General + Navigation groups of the shortcut sheet).
/// Not here: Mod+T, Mod+K, F1 (menu `@keys`), Mod+S (the root key handler / document form, ruling 122),
/// Mod+Z (collection tabs, ruling 105), Escape (Stop: every popup and field uses Escape), "?".
/// `grid.focusFilter` (Mod+F) runs only while a collection tab is shown (ruling 227): elsewhere the
/// key goes on to the focused widget (the query editor's search, the result grid's quick search).
pub const GLOBAL_KEYS: [&str; 18] = [
    "file.refresh",
    "file.newDocument",
    "file.import",
    "file.export",
    "query.run",
    "query.runSelection",
    "query.explain",
    "query.aggregate",
    "query.watch",
    "query.history",
    "goto.nextTab",
    "goto.prevTab",
    "goto.host",
    "goto.database",
    "goto.data",
    "goto.schema",
    "view.closeWorkTab",
    "grid.focusFilter",
];

thread_local! {
    /// Last pushed `(menu-enabled, goto-checked)`.
    static LAST_MENU: std::cell::RefCell<(Vec<bool>, Vec<bool>)> = const { std::cell::RefCell::new((Vec::new(), Vec::new())) };
    static STATUS_TIMER: std::cell::RefCell<Option<slint::Timer>> = const { std::cell::RefCell::new(None) };
}

/// The DOM `key` name of a Slint key text (`Key.F5` → `"F5"`, `Key.Backtab` → `"Tab"`); printable text
/// stays as typed.
pub fn key_name(text: &str) -> String {
    use slint::platform::Key;
    let Some(c) = text.chars().next() else { return String::new() };
    let named: &[(Key, &str)] = &[
        (Key::Tab, "Tab"),
        (Key::Backtab, "Tab"),
        (Key::Return, "Enter"),
        (Key::Escape, "Escape"),
        (Key::Delete, "Delete"),
        (Key::Insert, "Insert"),
        (Key::Home, "Home"),
        (Key::End, "End"),
        (Key::PageUp, "PageUp"),
        (Key::PageDown, "PageDown"),
        (Key::UpArrow, "ArrowUp"),
        (Key::DownArrow, "ArrowDown"),
        (Key::LeftArrow, "ArrowLeft"),
        (Key::RightArrow, "ArrowRight"),
        (Key::F1, "F1"),
        (Key::F2, "F2"),
        (Key::F3, "F3"),
        (Key::F4, "F4"),
        (Key::F5, "F5"),
        (Key::F6, "F6"),
        (Key::F7, "F7"),
        (Key::F8, "F8"),
        (Key::F9, "F9"),
        (Key::F10, "F10"),
        (Key::F11, "F11"),
        (Key::F12, "F12"),
    ];
    for (k, name) in named {
        if char::from(*k) == c {
            return (*name).to_string();
        }
    }
    text.to_string()
}

/// The global command a key press runs (Slint reports ⌘ as `control` on macOS, so `Mod` = control).
pub fn global_command(text: &str, control: bool, shift: bool, alt: bool, meta: bool) -> Option<&'static str> {
    let key = key_name(text);
    // Shift+Tab may arrive as Backtab: keep the Shift the combo expects.
    let shift = shift || text.starts_with(char::from(slint::platform::Key::Backtab));
    let press = KeyPress { key, code: None, ctrl: control, meta, shift, alt };
    GLOBAL_KEYS.iter().copied().find(|id| shortcut(id).is_some_and(|c| matches_event(c, &press, Platform::Other)))
}

/// The Tools menu (0.6.0 MenuBar; the menu itself is in `app.slint`): MCP server toggle, MCP settings, Audit log, settings export / import.
#[cfg(test)]
const TOOLS_MENU: [&str; 5] = ["tools.toggleMcp", "tools.mcpSettings", "tools.auditLog", "tools.exportSettings", "tools.importSettings"];

/// Menu items whose enabled state Rust pushes (`ShellUi.menu-enabled[i]` in app.slint).
pub const MENU_IDS: [&str; 21] = [
    "file.refresh",
    "file.newDocument",
    "file.import",
    "file.export",
    "query.history",
    "query.run",
    "query.runSelection",
    "query.stop",
    "query.explain",
    "query.aggregate",
    "query.watch",
    "query.save",
    "goto.host",
    "goto.database",
    "goto.data",
    "goto.schema",
    "goto.indexes",
    "goto.info",
    "goto.nextTab",
    "goto.prevTab",
    "view.closeWorkTab",
];

/// Go to items with a check mark (`ShellUi.goto-checked[i]`).
pub const GOTO_IDS: [&str; 6] = ["goto.host", "goto.database", "goto.data", "goto.schema", "goto.indexes", "goto.info"];

/// Header label of a command (0.6.0 AppShell `COMMAND_LABELS`).
pub fn toolbar_label(id: &str) -> &'static str {
    match id {
        "file.refresh" => "toolbar_refresh",
        "file.import" => "toolbar_import",
        "file.export" => "toolbar_export",
        "file.newDocument" => "toolbar_new_document",
        "file.newQuery" => "tab_bar_new_query",
        "query.aggregate" => "toolbar_aggregate",
        "query.watch" => "menu_watch_changes",
        "query.save" => "toolbar_save",
        "grid.focusFilter" => "toolbar_find_title",
        "view.toggleWrap" => "wrap_toggle_label",
        "view.toggleSavedQueries" => "toolbar_saved_queries",
        "view.toggleLog" => "toolbar_command_log",
        "view.resetLayout" => "cmd_reset_layout",
        _ => "",
    }
}

/// The header entries of `view` split into (icons, primary, ⋯ menu). `grid.focusFilter` ("Find") runs
/// the Mod+F handler: the collection tab's quick search takes focus (ruling 300).
pub fn toolbar_parts(view: ViewKey) -> (Vec<&'static str>, Option<&'static str>, Vec<&'static str>) {
    let (mut icons, mut primary, mut more) = (Vec::new(), None, Vec::new());
    for e in toolbar_for(view) {
        if e.style == ToolbarStyle::Primary {
            primary = Some(e.id);
        } else if e.overflow {
            more.push(e.id);
        } else {
            icons.push(e.id);
        }
    }
    (icons, primary, more)
}

/// What command enablement depends on (0.6.0 `+page.svelte` derived state).
#[derive(Debug, Clone, Default)]
pub struct CmdContext {
    pub connected: bool,
    pub page: Option<Page>,
    pub sel_db: Option<String>,
    pub sel_coll: Option<String>,
    pub read_only: bool,
    pub on_destination: bool,
    pub data_view_active: bool,
    pub query_shown: bool,
    pub query_running: bool,
    pub query_has_selection: bool,
    pub zone_work: bool,
    pub work_count: usize,
    pub undo_available: bool,
    pub can_export: bool,
    /// The shown document tab can save (0.6.0 `activeDocumentForm.canSave`).
    pub doc_form_can_save: bool,
}

/// Whether `id` can run (0.6.0 `disabled` of each command); unlisted commands are always enabled.
pub fn command_enabled(id: &str, c: &CmdContext) -> bool {
    let writable = !c.read_only;
    match id {
        "file.refresh" | "file.newQuery" | "query.watch" => c.connected,
        "file.newDocument" => c.sel_coll.is_some() && writable,
        "file.import" => c.sel_db.is_some() && writable,
        "file.export" => c.can_export,
        "query.run" | "query.explain" | "query.history" => c.query_shown,
        "query.save" => c.query_shown || c.doc_form_can_save,
        "query.runSelection" => c.query_shown && c.query_has_selection,
        "query.stop" => c.query_shown && c.query_running,
        "query.aggregate" | "goto.data" | "goto.schema" | "goto.indexes" | "goto.info" => c.sel_coll.is_some(),
        "goto.host" => c.page.is_some(),
        "goto.database" => c.sel_db.is_some(),
        "goto.nextTab" | "goto.prevTab" => c.work_count > 1,
        "view.closeWorkTab" => c.zone_work,
        "view.resetLayout" | "grid.focusFilter" => c.data_view_active,
        "edit.undo" => c.undo_available,
        _ => true,
    }
}

/// Check mark of a Go to menu item (AppShell `gotoItems`).
pub fn goto_checked(id: &str, c: &CmdContext, view: CollectionView) -> bool {
    let on = |p: Page| c.on_destination && c.page == Some(p);
    match id {
        "goto.host" => on(Page::Host),
        "goto.database" => on(Page::Database),
        "goto.data" => c.data_view_active,
        "goto.schema" => on(Page::Collection) && view == CollectionView::Schema,
        "goto.indexes" => on(Page::Collection) && view == CollectionView::Indexes,
        "goto.info" => on(Page::Collection) && view == CollectionView::Info,
        _ => false,
    }
}

/// The model already holds exactly `rows`.
fn same_rows<T: Clone + PartialEq + 'static>(model: &ModelRc<T>, rows: &[T]) -> bool {
    model.row_count() == rows.len() && model.iter().zip(rows).all(|(a, b)| a == *b)
}

/// The header entries of the shown view; none for query, watch, compare or nothing shown.
pub fn header_for(view: Option<ViewKey>) -> (Vec<&'static str>, Option<&'static str>, Vec<&'static str>) {
    match view {
        None | Some(ViewKey::Query | ViewKey::Watch | ViewKey::Compare) => Default::default(),
        Some(v) => toolbar_parts(v),
    }
}

/// The quit confirmation's lines (0.6.0: message, running tasks, uncommitted cell edits).
pub fn quit_lines(jobs: usize, pending: usize) -> Vec<Msg> {
    let mut v = vec![msg("page_quit_message", &[])];
    if jobs > 0 {
        v.push(crate::msg::msg_count("jobs_running_warning", jobs));
    }
    if pending > 0 {
        v.push(crate::msg::msg_count("pending_quit_warning", pending));
    }
    v
}

pub struct Commands {
    b: Bridge,
    sessions: Arc<Sessions>,
    tabs: Arc<CollectionTabs>,
    settings: Arc<Settings>,
    nav: Arc<Nav>,
    server: OnceLock<Arc<ServerTabs>>,
    docs: OnceLock<Arc<Docs>>,
    query: OnceLock<Arc<QueryTabs>>,
}

impl Commands {
    pub fn new(b: Bridge, sessions: Arc<Sessions>, tabs: Arc<CollectionTabs>, settings: Arc<Settings>, nav: Arc<Nav>) -> Arc<Commands> {
        Arc::new(Commands { b, sessions, tabs, settings, nav, server: OnceLock::new(), docs: OnceLock::new(), query: OnceLock::new() })
    }

    pub fn set_links(&self, server: Arc<ServerTabs>, docs: Arc<Docs>) {
        let _ = self.server.set(server);
        let _ = self.docs.set(docs);
    }

    pub fn set_query(&self, query: Arc<QueryTabs>) {
        let _ = self.query.set(query);
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<ShellUi>();
        let me = self.clone();
        g.on_run(move |id| me.run(&id));
        let me = self.clone();
        g.on_global_key(move |text, control, shift, alt, meta| match global_command(&text, control, shift, alt, meta) {
            Some(id) => me.run(id),
            None => false,
        });
        let me = self.clone();
        ui.on_quit(move || {
            me.run("file.quit");
        });
        g.on_confirm_quit(super::shell::quit_now);
        let me = self.clone();
        g.on_context_changed(move || me.push_status());
        // Start-up: no session yet, so 0.6.0's "Not connected" until the first status push.
        g.set_title_crumb(lumio_domain::breadcrumb::build_breadcrumb(None, None, None).into());
        // The system window's close button asks only when work would be lost.
        let me = self.clone();
        ui.window().on_close_requested(move || {
            if me.lost_work() == (0, 0) {
                return slint::CloseRequestResponse::HideWindow;
            }
            // Drawn above every other dialog, so it is asked even with one open.
            me.ask_quit();
            slint::CloseRequestResponse::KeepWindowShown
        });
    }

    /// Status bar: the focused session's label, collection count and connected-for time, refreshed
    /// every second.
    pub fn start_status(self: &Arc<Self>) {
        let me = self.clone();
        let t = slint::Timer::default();
        t.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(1), move || me.push_status());
        STATUS_TIMER.with(|c| *c.borrow_mut() = Some(t));
        self.push_status();
    }

    /// `(db, coll)` selected on the focused session.
    fn selection(snap: &NavSnapshot) -> (Option<String>, Option<String>) {
        snap.active().and_then(|a| snap.nav(a)).and_then(|n| n.selection()).map_or((None, None), |(d, c)| (Some(d.to_string()), c.map(String::from)))
    }

    pub fn push_status(&self) {
        let info = self.sessions.status_info();
        let snap = self.nav.snapshot();
        self.b.with_ui(|ui| {
            let g = ui.global::<ShellUi>();
            match &info {
                Some((label, colls, at)) => {
                    let label = Self::selection(&snap).0.unwrap_or_else(|| label.clone());
                    g.set_status_label(label.into());
                    g.set_status_colls(*colls as i32);
                    g.set_status_connected(lumio_domain::host::format_uptime(at.map(|t| t.elapsed().as_secs_f64())).into());
                }
                None => {
                    g.set_status_label("".into());
                    g.set_status_connected("—".into());
                }
            }
            self.push_header(ui, &snap);
        });
    }

    /// Panel header (0.6.0 Toolbar: breadcrumb + the shown view's actions), the menu states and the
    /// title bar's breadcrumb / environment chip of the focused session.
    fn push_header(&self, ui: &AppWindow, snap: &NavSnapshot) {
        let g = ui.global::<ShellUi>();
        let ctx = self.context(ui, snap);
        let active = snap.active().and_then(|a| self.sessions.session_info(a));
        let label = active.as_ref().map(|a| a.label.clone()).unwrap_or_default();
        let parts: Vec<slint::SharedString> = crumb(snap, &label).into_iter().map(Into::into).collect();
        let platform = crate::command_labels::current_platform();
        let item = |id: &str| ToolbarItem {
            id: id.into(),
            label: crate::msg::msg(toolbar_label(id), &[]),
            hint: shortcut(id).map(|c| format_combo(c, platform)).unwrap_or_default().into(),
            enabled: command_enabled(id, &ctx),
        };
        let (icons, primary, more) = header_for(snap.view_key());
        // Models are replaced only when a value changed (this runs every second).
        let items: Vec<ToolbarItem> = icons.into_iter().map(item).collect();
        if !same_rows(&g.get_toolbar_items(), &items) {
            g.set_toolbar_items(ModelRc::new(VecModel::from(items)));
        }
        g.set_toolbar_primary(primary.map(item).unwrap_or_default());
        let more: Vec<ToolbarItem> = more.into_iter().map(item).collect();
        if !same_rows(&g.get_toolbar_more(), &more) {
            g.set_toolbar_more(ModelRc::new(VecModel::from(more)));
        }
        if !same_rows(&g.get_toolbar_crumb(), &parts) {
            g.set_toolbar_crumb(ModelRc::new(VecModel::from(parts)));
        }
        let view = snap.active().and_then(|a| snap.nav(a)).map_or(CollectionView::Data, |n| n.collection_view());
        let enabled: Vec<bool> = MENU_IDS.iter().map(|id| command_enabled(id, &ctx)).collect();
        let checked: Vec<bool> = GOTO_IDS.iter().map(|id| goto_checked(id, &ctx, view)).collect();
        LAST_MENU.with(|l| {
            let mut l = l.borrow_mut();
            if l.0 != enabled {
                g.set_menu_enabled(ModelRc::new(VecModel::from(enabled.clone())));
                l.0 = enabled;
            }
            if l.1 != checked {
                g.set_goto_checked(ModelRc::new(VecModel::from(checked.clone())));
                l.1 = checked;
            }
        });
        // Title bar: the focused session and its selection, and its environment chip.
        let live = active.filter(|s| s.live);
        let (db, coll) = Self::selection(snap);
        let title = lumio_domain::breadcrumb::build_breadcrumb(live.as_ref().map(|a| a.label.as_str()), db.as_deref(), coll.as_deref());
        g.set_title_crumb(title.into());
        g.set_focus_env(live.map(|a| a.environment).unwrap_or_default().into());
    }

    /// `(running background tasks, uncommitted cell edits)`.
    fn lost_work(&self) -> (usize, usize) {
        let jobs = self.server.get().map_or(0, |s| s.jobs.running());
        (jobs, self.tabs.pending_count())
    }

    fn ask_quit(&self) {
        let (jobs, pending) = self.lost_work();
        self.b.with_ui(|ui| {
            let g = ui.global::<ShellUi>();
            g.set_quit_lines(ModelRc::new(VecModel::from(quit_lines(jobs, pending))));
            g.set_modal("quit".into());
        });
    }

    /// The enablement inputs of the moment (0.6.0 `+page.svelte` derived state).
    fn context(&self, ui: &AppWindow, snap: &NavSnapshot) -> CmdContext {
        let info = snap.active().and_then(|a| self.sessions.session_info(a));
        let (sel_db, sel_coll) = Self::selection(snap);
        let q = ui.global::<QueryUi>();
        let query_shown = matches!(snap.shown_work().map(|t| &t.kind), Some(WorkKind::Query { .. }));
        let data_view_active = snap.data_view_active();
        CmdContext {
            connected: info.as_ref().is_some_and(|i| i.live),
            page: snap.page(),
            sel_db,
            sel_coll,
            read_only: info.as_ref().is_some_and(|i| i.read_only),
            on_destination: snap.on_destination(),
            data_view_active,
            query_shown,
            query_running: query_shown && q.get_running(),
            query_has_selection: query_shown && q.get_has_selection(),
            zone_work: matches!(snap.zone(), Some(Zone::Work(_))),
            work_count: snap.work().len(),
            undo_available: ui.global::<CollUi>().get_undo_available(),
            can_export: data_view_active,
            doc_form_can_save: match snap.shown_work() {
                Some(t) if matches!(t.kind, WorkKind::Document { .. }) => self.docs.get().is_some_and(|d| d.form_can_save(t.id)),
                _ => false,
            },
        }
    }

    /// Whether `id` can run now (0.6.0 `disabled` of each command; the palette greys the rest out).
    pub fn enabled(&self, ui: &AppWindow, id: &str) -> bool {
        command_enabled(id, &self.context(ui, &self.nav.snapshot()))
    }

    /// `db.coll` selected on the focused session's collection page (palette context chip).
    pub fn shown_collection(&self, _ui: &AppWindow) -> Option<String> {
        let snap = self.nav.snapshot();
        match (snap.page(), Self::selection(&snap)) {
            (Some(Page::Collection), (Some(d), Some(c))) => Some(format!("{d}.{c}")),
            _ => None,
        }
    }

    /// Runs command `id` if it is enabled and no window-level dialog is open; `true` when it ran.
    pub fn run(self: &Arc<Self>, id: &str) -> bool {
        let Some(ui) = self.b.ui.upgrade() else { return false };
        if ui.get_any_overlay() || !self.enabled(&ui, id) {
            return false;
        }
        let g = ui.global::<ShellUi>();
        let (srv, q) = (ui.global::<ServerUi>(), ui.global::<QueryUi>());
        let snap = self.nav.snapshot();
        let active = snap.active().map(String::from);
        let (sel_db, sel_coll) = Self::selection(&snap);
        match id {
            "file.sessionManager" => {
                let c = ui.global::<ConnUi>();
                c.set_manager_open(!c.get_manager_open());
            }
            "file.refresh" => {
                self.sessions.refresh_active();
                self.nav.bump_shown_collection();
            }
            "file.newQuery" => self.nav.new_query(),
            "file.newDocument" => {
                if let (Some(d), Some(c)) = (&sel_db, &sel_coll) {
                    self.nav.open_document(active.as_deref(), d, c, DocMode::Insert, None);
                }
            }
            "file.import" => {
                if snap.data_view_active() {
                    self.tabs.command("import");
                } else if let (Some(docs), Some(s), Some(d)) = (self.docs.get(), &active, &sel_db) {
                    docs.open_import(s, d, sel_coll.as_deref());
                }
            }
            "file.export" => self.tabs.command("export"),
            "file.quit" => self.ask_quit(),
            "query.run" => q.invoke_run(),
            "query.runSelection" => q.invoke_run_selection(),
            "query.stop" => q.invoke_cancel(),
            "query.explain" => q.invoke_explain(),
            // On a document tab: the form's Save (0.6.0 `activeDocumentForm`).
            "query.save" => match (snap.shown_work(), self.docs.get()) {
                (Some(t), Some(docs)) if matches!(t.kind, WorkKind::Document { .. }) => docs.save_form(t.id),
                _ => q.invoke_save(),
            },
            "query.history" => q.invoke_command("history".into()),
            "query.aggregate" => {
                if let (Some(s), Some(d), Some(c)) = (&active, &sel_db, &sel_coll) {
                    self.nav.open_query(Some(s), Some(d), &lumio_domain::query_statement::aggregate_template(c), None);
                }
            }
            // Watches what the destination shows: the collection, the database, or the deployment.
            "query.watch" => {
                let page = snap.page();
                let db = sel_db.filter(|_| page != Some(Page::Host));
                let coll = sel_coll.filter(|_| page == Some(Page::Collection));
                self.nav.open_watch(active.as_deref(), db, coll, None, "changes");
            }
            "goto.host" => {
                if let Some(s) = &active {
                    self.nav.select_host(s);
                }
            }
            "goto.database" => {
                if let (Some(s), Some(d)) = (&active, &sel_db) {
                    self.nav.select_database(s, d);
                }
            }
            "goto.data" | "goto.schema" | "goto.indexes" | "goto.info" => {
                if let Some(v) = CollectionView::parse(id.trim_start_matches("goto.")) {
                    self.nav.show_collection_view(v);
                }
            }
            "goto.nextTab" => self.nav.cycle_work(1),
            "goto.prevTab" => self.nav.cycle_work(-1),
            "view.closeWorkTab" => {
                if let Some(Zone::Work(w)) = snap.zone() {
                    self.nav.close_work(w);
                }
            }
            "view.resetToDefault" => g.set_modal("reset".into()),
            "view.resetLayout" => self.tabs.command("reset_layout"),
            "view.commandPalette" => ui.invoke_open_palette(),
            // A query tab has its own log tab (0.6.0 `activeDataView.toggleLog`), else the dock.
            "view.toggleLog" if ui.global::<NavUi>().get_work_kind() == "query" => q.invoke_command("toggle-log".into()),
            "view.toggleLog" => g.set_log_open(!g.get_log_open()),
            "view.toggleWrap" => self.settings.toggle_wrap(),
            "view.toggleStageEdits" => self.settings.toggle_stage_cell_edits(),
            "view.toggleSavedQueries" => g.invoke_toggle_saved_queries(),
            "view.toggleTheme" => ui.invoke_set_theme(if ui.get_theme_key() == "latte" { "mocha".into() } else { "latte".into() }),
            "view.nativeFrame" => g.invoke_set_native_frame(!g.get_native_frame()),
            "help.about" => g.set_modal("about".into()),
            "help.shortcuts" => ui.invoke_open_shortcuts(),
            "help.mongoshCompat" => q.invoke_command("compat".into()),
            "help.exportDiagnostics" => srv.invoke_command("diagnostics".into()),
            "tools.mcpSettings" => srv.invoke_command("mcp".into()),
            "tools.auditLog" => g.set_modal("audit".into()),
            "tools.toggleMcp" => srv.invoke_command("toggle-mcp".into()),
            "tools.exportSettings" => self.settings.export_settings(),
            "tools.importSettings" => self.settings.import_settings(),
            "edit.undo" => self.tabs.command("undo"),
            "grid.focusFilter" => self.tabs.focus_search(),
            // Palette entries for the host page's sections and Compare (Slint additions, ruling 34).
            "server.ops" | "server.users" | "server.roles" => {
                let Some(s) = &active else {
                    ui.global::<ConnUi>().set_manager_open(true);
                    return true;
                };
                let sec = match id {
                    "server.ops" => HostSection::CurrentOps,
                    "server.users" => HostSection::Users,
                    _ => HostSection::Roles,
                };
                self.nav.select_host(s);
                self.nav.set_host_section(sec);
            }
            "server.compare" => {
                if active.is_some() {
                    self.nav.open_compare(active.as_deref(), sel_db.as_deref().unwrap_or(""), sel_coll.as_deref().unwrap_or(""));
                } else {
                    ui.global::<ConnUi>().set_manager_open(true);
                }
            }
            other => match other.strip_prefix("density.") {
                Some(d) => self.settings.set_density(super::settings::Density::parse(Some(d))),
                None => return false,
            },
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::Key;

    fn k(key: Key) -> String {
        char::from(key).to_string()
    }

    #[test]
    fn special_keys_get_their_dom_names() {
        assert_eq!(key_name(&k(Key::F5)), "F5");
        assert_eq!(key_name(&k(Key::Tab)), "Tab");
        assert_eq!(key_name(&k(Key::Backtab)), "Tab");
        assert_eq!(key_name(&k(Key::F4)), "F4");
        assert_eq!(key_name("1"), "1");
        assert_eq!(key_name("n"), "n");
        assert_eq!(key_name(""), "");
    }

    #[test]
    fn the_0_6_0_global_shortcuts_reach_their_commands() {
        assert_eq!(global_command(&k(Key::F5), false, false, false, false), Some("file.refresh"));
        assert_eq!(global_command("n", true, false, true, false), Some("file.newDocument"));
        assert_eq!(global_command("i", true, false, true, false), Some("file.import"));
        assert_eq!(global_command("e", true, false, true, false), Some("file.export"));
        assert_eq!(global_command("a", true, false, true, false), Some("query.aggregate"));
        assert_eq!(global_command("w", true, false, true, false), Some("query.watch"));
        assert_eq!(global_command("H", true, true, false, false), Some("query.history"));
        assert_eq!(global_command(&k(Key::F9), false, false, false, false), Some("query.run"));
        assert_eq!(global_command(&k(Key::F9), true, false, false, false), Some("query.runSelection"));
        assert_eq!(global_command(&k(Key::F9), true, true, false, false), Some("query.explain"));
        assert_eq!(global_command(&k(Key::Tab), true, false, false, false), Some("goto.nextTab"));
        assert_eq!(global_command(&k(Key::Tab), true, true, false, false), Some("goto.prevTab"));
        assert_eq!(global_command(&k(Key::Backtab), true, false, false, false), Some("goto.prevTab"), "Shift+Tab reported as Backtab");
        for (d, id) in [("1", "goto.host"), ("2", "goto.database"), ("3", "goto.data"), ("4", "goto.schema")] {
            assert_eq!(global_command(d, true, false, false, false), Some(id));
        }
        assert_eq!(global_command(&k(Key::F4), true, false, false, false), Some("view.closeWorkTab"));
    }

    #[test]
    fn plain_typing_and_field_keys_are_left_alone() {
        assert_eq!(global_command("n", false, false, false, false), None);
        assert_eq!(global_command("1", false, false, false, false), None);
        assert_eq!(global_command(&k(Key::Tab), false, false, false, false), None, "plain Tab moves focus");
        assert_eq!(global_command("z", true, false, false, false), None, "undo stays with the focused widget");
        assert_eq!(global_command("f", true, false, false, false), Some("grid.focusFilter"));
        assert_eq!(global_command("s", true, false, false, false), None, "Save has its own handlers");
        assert_eq!(global_command(&k(Key::Escape), false, false, false, false), None);
        assert_eq!(global_command(&k(Key::F5), true, false, false, false), None, "modifiers must match exactly");
    }

    #[test]
    fn every_global_key_has_a_shortcut() {
        for id in GLOBAL_KEYS {
            assert!(shortcut(id).is_some(), "{id}");
        }
    }

    #[test]
    fn header_parts_follow_the_0_6_0_layout() {
        let (icons, primary, more) = toolbar_parts(ViewKey::CollectionData);
        assert_eq!(icons, ["file.refresh", "file.import", "file.export", "query.watch"]);
        assert_eq!(primary, Some("file.newDocument"));
        assert_eq!(more, ["query.aggregate", "grid.focusFilter", "view.toggleWrap", "view.toggleSavedQueries", "view.resetLayout"]);
        assert_eq!(toolbar_parts(ViewKey::Host), (vec!["file.refresh", "query.watch"], None, vec![]));
        assert_eq!(toolbar_parts(ViewKey::Query), (vec![], None, vec![]));
        for v in [ViewKey::CollectionData, ViewKey::Host, ViewKey::Database, ViewKey::Document] {
            let (i, p, m) = toolbar_parts(v);
            for id in i.into_iter().chain(p).chain(m) {
                assert_ne!(toolbar_label(id), "", "{id} has a label");
            }
        }
    }

    fn ctx() -> CmdContext {
        CmdContext { connected: true, page: Some(Page::Host), ..Default::default() }
    }

    #[test]
    fn goto_and_tab_commands_follow_0_6_0_enablement() {
        let mut c = ctx();
        assert!(command_enabled("goto.host", &c));
        assert!(!command_enabled("goto.database", &c));
        assert!(!command_enabled("goto.data", &c));
        c.sel_db = Some("shop".into());
        assert!(command_enabled("goto.database", &c));
        assert!(!command_enabled("goto.schema", &c));
        c.sel_coll = Some("orders".into());
        assert!(command_enabled("goto.data", &c) && command_enabled("goto.schema", &c));
        assert!(!command_enabled("goto.host", &CmdContext::default()), "no page");
        c.work_count = 1;
        assert!(!command_enabled("goto.nextTab", &c) && !command_enabled("goto.prevTab", &c));
        c.work_count = 2;
        assert!(command_enabled("goto.nextTab", &c) && command_enabled("goto.prevTab", &c));
        assert!(!command_enabled("view.closeWorkTab", &c));
        c.zone_work = true;
        assert!(command_enabled("view.closeWorkTab", &c));
        assert!(command_enabled("file.newQuery", &c) && command_enabled("query.watch", &c));
        assert!(!command_enabled("file.newQuery", &CmdContext::default()));
        assert!(!command_enabled("query.watch", &CmdContext::default()));
    }

    #[test]
    fn write_commands_are_disabled_on_read_only_sessions() {
        let mut c = ctx();
        c.sel_db = Some("shop".into());
        c.sel_coll = Some("orders".into());
        assert!(command_enabled("file.newDocument", &c) && command_enabled("file.import", &c));
        c.read_only = true;
        assert!(!command_enabled("file.newDocument", &c) && !command_enabled("file.import", &c));
        c.read_only = false;
        c.sel_coll = None;
        assert!(!command_enabled("file.newDocument", &c), "needs a collection");
        assert!(command_enabled("file.import", &c), "a database is enough");
        c.sel_db = None;
        assert!(!command_enabled("file.import", &c));
    }

    #[test]
    fn go_to_checks_the_destination_on_screen() {
        let mut c = ctx();
        c.on_destination = true;
        assert!(goto_checked("goto.host", &c, CollectionView::Data));
        c.page = Some(Page::Database);
        assert!(goto_checked("goto.database", &c, CollectionView::Data) && !goto_checked("goto.host", &c, CollectionView::Data));
        c.page = Some(Page::Collection);
        c.data_view_active = true;
        assert!(goto_checked("goto.data", &c, CollectionView::Data));
        c.data_view_active = false;
        assert!(goto_checked("goto.schema", &c, CollectionView::Schema) && !goto_checked("goto.data", &c, CollectionView::Schema));
        assert!(goto_checked("goto.indexes", &c, CollectionView::Indexes) && goto_checked("goto.info", &c, CollectionView::Info));
        c.on_destination = false;
        assert!(!goto_checked("goto.schema", &c, CollectionView::Schema), "a work tab is shown");
        assert!(!goto_checked("file.refresh", &c, CollectionView::Data));
    }

    #[test]
    fn header_for_has_no_actions_for_query_watch_compare() {
        assert_eq!(header_for(Some(ViewKey::Host)), toolbar_parts(ViewKey::Host));
        assert_eq!(header_for(Some(ViewKey::CollectionData)).1, Some("file.newDocument"));
        for v in [Some(ViewKey::Query), Some(ViewKey::Watch), Some(ViewKey::Compare), None] {
            assert_eq!(header_for(v), (vec![], None, vec![]));
        }
    }

    #[test]
    fn query_save_is_enabled_on_a_query_tab_or_a_savable_document_form() {
        let mut c = ctx();
        assert!(!command_enabled("query.save", &c));
        c.doc_form_can_save = true;
        assert!(command_enabled("query.save", &c), "0.6.0 +page.svelte: the document form's Save");
        c.doc_form_can_save = false;
        c.query_shown = true;
        assert!(command_enabled("query.save", &c));
    }

    /// Each menu line reading `ShellUi.menu-enabled[i]` / `goto-checked[i]` runs `MENU_IDS[i]` / `GOTO_IDS[i]`.
    #[test]
    fn menu_state_indexes_match_their_commands() {
        let app = include_str!("../../../lumio-ui/ui/app.slint");
        let index_of = |line: &str, prop: &str| line.split(prop).nth(1).and_then(|r| r.split(']').next()).and_then(|n| n.parse::<usize>().ok());
        let mut seen = 0;
        for line in app.lines().filter(|l| l.contains("menu-enabled[")) {
            let i = index_of(line, "menu-enabled[").expect("index");
            let id = line.split("root.run(\"").nth(1).and_then(|r| r.split('"').next()).expect("command id");
            assert_eq!(MENU_IDS[i], id, "{line}");
            if let Some(j) = index_of(line, "goto-checked[") {
                assert_eq!(GOTO_IDS[j], id, "{line}");
            }
            seen += 1;
        }
        assert_eq!(seen, MENU_IDS.len(), "every id has its menu item");
    }

    #[test]
    fn tools_menu_matches_0_6_0() {
        assert_eq!(TOOLS_MENU, ["tools.toggleMcp", "tools.mcpSettings", "tools.auditLog", "tools.exportSettings", "tools.importSettings"]);
        // The window's Tools menu runs exactly these ids, in this order (no server screens, no log, no Atlas).
        let app = include_str!("../../../lumio-ui/ui/app.slint");
        let menu = &app[app.find("title: root.menu-titles[4];").expect("Tools menu")..app.find("title: root.menu-titles[5];").expect("Help menu")];
        let ids: Vec<&str> = menu.match_indices("root.run(\"").map(|(i, p)| menu[i + p.len()..].split('"').next().unwrap()).collect();
        assert_eq!(ids, TOOLS_MENU);
        assert!(!menu.contains("ServerUi.command"));
    }

    #[test]
    fn quit_lines_warn_about_running_tasks_and_uncommitted_edits() {
        let keys = |v: Vec<Msg>| v.into_iter().map(|m| (m.key.to_string(), m.arg.to_string())).collect::<Vec<_>>();
        assert_eq!(keys(quit_lines(0, 0)), [("page_quit_message".to_string(), String::new())]);
        let l = keys(quit_lines(2, 1));
        assert_eq!(l[1], ("jobs_running_warning".to_string(), "2".to_string()));
        assert_eq!(l[2].0, "pending_quit_warning_one");
        assert_eq!(keys(quit_lines(0, 3))[1], ("pending_quit_warning".to_string(), "3".to_string()));
        assert_eq!(keys(quit_lines(1200, 0))[1], ("jobs_running_warning".to_string(), "1,200".to_string()), "0.6.0 msgCount grouping");
    }
}

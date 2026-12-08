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
use super::query::QueryTabs;
use super::server::ServerTabs;
use super::sessions::Sessions;
use super::settings::Settings;
use crate::bridge::Bridge;
use crate::msg::msg;
use crate::{AppWindow, CollUi, ConnUi, Msg, QueryUi, ServerUi, SessionsUi, ShellUi, ToolbarItem};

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

/// Strip of a shown tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strip {
    Coll,
    Server,
    Query,
}

/// Every tab in on-screen order (collection strip without Welcome, then server, then query tabs).
pub fn tab_order(colls: usize, servers: usize, queries: usize) -> Vec<(Strip, usize)> {
    let mut v: Vec<(Strip, usize)> = (1..=colls).map(|i| (Strip::Coll, i)).collect();
    v.extend((0..servers).map(|i| (Strip::Server, i)));
    v.extend((0..queries).map(|i| (Strip::Query, i)));
    v
}

/// Go to › Next / Previous tab: the neighbour of `shown` in `order`, wrapping (nothing shown: the first).
pub fn cycle(order: &[(Strip, usize)], shown: Option<(Strip, usize)>, dir: i32) -> Option<(Strip, usize)> {
    if order.is_empty() {
        return None;
    }
    let n = order.len() as i32;
    let next = match shown.and_then(|s| order.iter().position(|t| *t == s)) {
        Some(i) => (i as i32 + dir).rem_euclid(n),
        None => 0,
    };
    order.get(next as usize).copied()
}

/// The view whose panel header is shown (0.6.0 AppShell `viewKey`): the collection data view, the Host
/// tab, the query / watch / compare tabs (no header actions); `None` on Welcome and other server tabs.
pub fn toolbar_view(coll_shown: bool, server_kind: &str, query_shown: bool) -> Option<ViewKey> {
    if query_shown {
        return Some(ViewKey::Query);
    }
    match server_kind {
        "host" => Some(ViewKey::Host),
        "watch" => Some(ViewKey::Watch),
        "compare" => Some(ViewKey::Compare),
        "" if coll_shown => Some(ViewKey::CollectionData),
        _ => None,
    }
}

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
    server: OnceLock<Arc<ServerTabs>>,
    docs: OnceLock<Arc<Docs>>,
    query: OnceLock<Arc<QueryTabs>>,
}

impl Commands {
    pub fn new(b: Bridge, sessions: Arc<Sessions>, tabs: Arc<CollectionTabs>, settings: Arc<Settings>) -> Arc<Commands> {
        Arc::new(Commands { b, sessions, tabs, settings, server: OnceLock::new(), docs: OnceLock::new(), query: OnceLock::new() })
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

    pub fn push_status(&self) {
        let info = self.sessions.status_info();
        self.b.with_ui(|ui| {
            let g = ui.global::<ShellUi>();
            match &info {
                Some((label, colls, at)) => {
                    let label = self.tabs.current_target().filter(|(s, _, _)| self.sessions.active_session().is_some_and(|a| a.id == *s)).map(|(_, d, _)| d).unwrap_or_else(|| label.clone());
                    g.set_status_label(label.into());
                    g.set_status_colls(*colls as i32);
                    g.set_status_connected(lumio_domain::host::format_uptime(at.map(|t| t.elapsed().as_secs_f64())).into());
                }
                None => {
                    g.set_status_label("".into());
                    g.set_status_connected("—".into());
                }
            }
            self.push_header(ui);
        });
    }

    /// Panel header (0.6.0 Toolbar: breadcrumb + the shown view's actions) and the title bar's
    /// breadcrumb / environment chip of the focused session.
    fn push_header(&self, ui: &AppWindow) {
        let g = ui.global::<ShellUi>();
        let (srv, q) = (ui.global::<ServerUi>(), ui.global::<QueryUi>());
        let coll_shown = ui.get_current_tab() > 0 && srv.get_active() < 0 && q.get_active() < 0;
        let kind = if q.get_active() < 0 { srv.get_kind().to_string() } else { String::new() };
        let view = toolbar_view(coll_shown, &kind, q.get_active() >= 0);
        let target = self.tabs.current_target();
        // Where the actions apply: a collection names its namespace, the Host tab its session.
        let crumb: Vec<slint::SharedString> = match view {
            Some(ViewKey::CollectionData) => target.as_ref().map(|(_, d, c)| vec![d.as_str().into(), c.as_str().into()]).unwrap_or_default(),
            Some(ViewKey::Host) => srv.get_tabs().row_data(srv.get_active().max(0) as usize).map(|t| vec![t.title]).unwrap_or_default(),
            _ => Vec::new(),
        };
        let platform = crate::command_labels::current_platform();
        let item = |id: &str| ToolbarItem {
            id: id.into(),
            label: crate::msg::msg(toolbar_label(id), &[]),
            hint: shortcut(id).map(|c| format_combo(c, platform)).unwrap_or_default().into(),
            enabled: self.enabled(ui, id),
        };
        let (icons, primary, more) = view.map(toolbar_parts).unwrap_or_default();
        g.set_toolbar_items(ModelRc::new(VecModel::from(icons.into_iter().map(item).collect::<Vec<_>>())));
        g.set_toolbar_primary(primary.map(item).unwrap_or_default());
        g.set_toolbar_more(ModelRc::new(VecModel::from(more.into_iter().map(item).collect::<Vec<_>>())));
        g.set_toolbar_crumb(ModelRc::new(VecModel::from(crumb)));
        // Title bar: the breadcrumb of the focused session (db / coll of the current tab when it
        // belongs to that session) and its environment chip.
        let active = self.sessions.active_session().filter(|s| s.live);
        let (db, coll) = match (&active, &target) {
            (Some(a), Some((s, d, c))) if a.id == *s => (Some(d.as_str()), Some(c.as_str())),
            _ => (None, None),
        };
        let title = active.as_ref().map(|a| lumio_domain::breadcrumb::build_breadcrumb(Some(&a.label), db, coll)).unwrap_or_default();
        g.set_title_crumb(title.into());
        g.set_focus_env(active.map(|a| a.environment).unwrap_or_default().into());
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

    /// Whether `id` can run now (0.6.0 `disabled` of each command; the palette greys the rest out).
    pub fn enabled(&self, ui: &AppWindow, id: &str) -> bool {
        let has_session = ui.global::<SessionsUi>().get_session_count() > 0;
        let (srv, q) = (ui.global::<ServerUi>(), ui.global::<QueryUi>());
        let coll_current = ui.get_current_tab() > 0;
        let coll_shown = coll_current && srv.get_active() < 0 && q.get_active() < 0;
        let query_shown = q.get_active() >= 0;
        let read_only = || self.tabs.current_target().and_then(|(s, _, _)| self.sessions.session_info(&s)).is_some_and(|s| s.read_only);
        match id {
            "file.refresh" | "file.newQuery" | "query.watch" | "goto.host" | "goto.database" => has_session,
            "file.newDocument" => coll_shown && !read_only(),
            "file.import" => has_session && !(coll_shown && read_only()),
            "file.export" | "view.resetLayout" | "grid.focusFilter" => coll_shown,
            // The app-wide undo stack (ruling 131): any recorded write, whatever tab is shown.
            "edit.undo" => ui.global::<CollUi>().get_undo_available(),
            "query.run" | "query.explain" | "query.save" | "query.history" => query_shown,
            "query.runSelection" => query_shown && q.get_has_selection(),
            "query.stop" => query_shown && q.get_running(),
            "query.aggregate" | "goto.data" | "goto.schema" | "goto.indexes" | "goto.info" => coll_current,
            "goto.nextTab" | "goto.prevTab" => self.tab_list(ui).len() > 1,
            "view.closeWorkTab" => self.shown_tab(ui).is_some(),
            _ => true,
        }
    }

    /// `db.coll` of the shown collection tab (palette context chip).
    pub fn shown_collection(&self, ui: &AppWindow) -> Option<String> {
        let shown = ui.get_current_tab() > 0 && ui.global::<ServerUi>().get_active() < 0 && ui.global::<QueryUi>().get_active() < 0;
        self.tabs.current_target().filter(|_| shown).map(|(_, d, c)| format!("{d}.{c}"))
    }

    /// The database screen of `db` (palette Databases group, Go to › Database).
    pub fn open_database(&self, session: &str, db: &str) {
        if let Some(docs) = self.docs.get() {
            docs.open_database(session, db, "collections");
        }
    }

    fn tab_list(&self, ui: &AppWindow) -> Vec<(Strip, usize)> {
        tab_order(ui.get_tabs().row_count().saturating_sub(1), ui.global::<ServerUi>().get_tabs().row_count(), ui.global::<QueryUi>().get_tabs().row_count())
    }

    fn shown_tab(&self, ui: &AppWindow) -> Option<(Strip, usize)> {
        let (q, s) = (ui.global::<QueryUi>().get_active(), ui.global::<ServerUi>().get_active());
        if q >= 0 {
            Some((Strip::Query, q as usize))
        } else if s >= 0 {
            Some((Strip::Server, s as usize))
        } else if ui.get_current_tab() > 0 {
            Some((Strip::Coll, ui.get_current_tab() as usize))
        } else {
            None
        }
    }

    fn show(&self, ui: &AppWindow, tab: (Strip, usize)) {
        match tab.0 {
            Strip::Coll => {
                ui.global::<ServerUi>().invoke_deactivate();
                ui.global::<QueryUi>().invoke_deactivate();
                ui.invoke_select_tab(tab.1 as i32);
            }
            Strip::Server => {
                ui.global::<QueryUi>().invoke_deactivate();
                ui.global::<ServerUi>().invoke_select(tab.1 as i32);
            }
            Strip::Query => ui.global::<QueryUi>().invoke_select(tab.1 as i32),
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
        let coll_shown = ui.get_current_tab() > 0 && srv.get_active() < 0 && q.get_active() < 0;
        match id {
            "file.sessionManager" => {
                let c = ui.global::<ConnUi>();
                c.set_manager_open(!c.get_manager_open());
            }
            "file.refresh" => {
                self.sessions.refresh_active();
                if coll_shown {
                    self.tabs.command("refresh");
                }
            }
            "file.newQuery" => q.invoke_command("new".into()),
            "file.newDocument" => self.tabs.command("new_doc"),
            "file.import" => {
                if coll_shown {
                    self.tabs.command("import");
                } else if let (Some(docs), Some((s, db))) = (self.docs.get(), self.sessions.focused_db()) {
                    docs.open_import(&s, &db, None);
                }
            }
            "file.export" => self.tabs.command("export"),
            "file.quit" => self.ask_quit(),
            "query.run" => q.invoke_run(),
            "query.runSelection" => q.invoke_run_selection(),
            "query.stop" => q.invoke_cancel(),
            "query.explain" => q.invoke_explain(),
            "query.save" => q.invoke_save(),
            "query.history" => q.invoke_command("history".into()),
            "query.aggregate" => {
                if let (Some(query), Some((s, db, coll))) = (self.query.get(), self.tabs.current_target()) {
                    query.open_new(&s, &db, &coll);
                }
            }
            "query.watch" => match (self.server.get(), self.tabs.current_target().filter(|_| coll_shown)) {
                (Some(server), Some((s, db, coll))) => server.open_watch(&s, &db, &coll, "changes"),
                _ => srv.invoke_command("watch".into()),
            },
            "goto.host" => {
                if let Some((s, _, _)) = self.tabs.current_target().filter(|_| coll_shown) {
                    self.sessions.set_active(&s);
                }
                srv.invoke_command("host".into());
            }
            "goto.database" => {
                let target = self.tabs.current_target().filter(|_| coll_shown).map(|(s, d, _)| (s, d)).or_else(|| self.sessions.focused_db());
                if let (Some(docs), Some((s, db))) = (self.docs.get(), target) {
                    docs.open_database(&s, &db, "collections");
                }
            }
            "goto.data" => self.show(&ui, (Strip::Coll, ui.get_current_tab() as usize)),
            "goto.schema" | "goto.indexes" | "goto.info" => self.tabs.command(id.trim_start_matches("goto.")),
            "goto.nextTab" | "goto.prevTab" => {
                let dir = if id == "goto.nextTab" { 1 } else { -1 };
                if let Some(t) = cycle(&self.tab_list(&ui), self.shown_tab(&ui), dir) {
                    self.show(&ui, t);
                }
            }
            "view.closeWorkTab" => match self.shown_tab(&ui) {
                Some((Strip::Query, i)) => q.invoke_close(i as i32),
                Some((Strip::Server, i)) => srv.invoke_close(i as i32),
                Some((Strip::Coll, i)) => ui.invoke_close_tab(i as i32),
                None => {}
            },
            "view.resetToDefault" => g.set_modal("reset".into()),
            "view.resetLayout" => self.tabs.command("reset_layout"),
            "view.commandPalette" => ui.invoke_open_palette(),
            "view.toggleLog" => srv.invoke_command("cmdlog".into()),
            "view.toggleWrap" => self.settings.toggle_wrap(),
            "view.toggleSavedQueries" => q.invoke_command("saved".into()),
            "view.toggleTheme" => ui.invoke_set_theme(if ui.get_theme_key() == "latte" { "mocha".into() } else { "latte".into() }),
            "view.nativeFrame" => g.invoke_set_native_frame(!g.get_native_frame()),
            "help.about" => g.set_modal("about".into()),
            "help.shortcuts" => ui.invoke_open_shortcuts(),
            "help.mongoshCompat" => q.invoke_command("compat".into()),
            "help.exportDiagnostics" => srv.invoke_command("diagnostics".into()),
            "tools.mcpSettings" => srv.invoke_command("mcp".into()),
            "tools.auditLog" => srv.invoke_command("audit".into()),
            "tools.toggleMcp" => srv.invoke_command("toggle-mcp".into()),
            "tools.exportSettings" => self.settings.export_settings(),
            "tools.importSettings" => self.settings.import_settings(),
            "edit.undo" => self.tabs.command("undo"),
            "grid.focusFilter" => self.tabs.focus_search(),
            other => match other.strip_prefix("server.") {
                // Server / admin screens of the Tools menu and the palette.
                Some(screen) => srv.invoke_command(screen.into()),
                None => match other.strip_prefix("density.") {
                    Some(d) => self.settings.set_density(super::settings::Density::parse(Some(d))),
                    None => return false,
                },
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
    fn next_and_previous_tab_wrap_across_the_strips() {
        let order = tab_order(2, 1, 1);
        assert_eq!(order, vec![(Strip::Coll, 1), (Strip::Coll, 2), (Strip::Server, 0), (Strip::Query, 0)]);
        assert_eq!(cycle(&order, Some((Strip::Coll, 2)), 1), Some((Strip::Server, 0)));
        assert_eq!(cycle(&order, Some((Strip::Query, 0)), 1), Some((Strip::Coll, 1)), "wraps around");
        assert_eq!(cycle(&order, Some((Strip::Coll, 1)), -1), Some((Strip::Query, 0)));
        assert_eq!(cycle(&order, None, -1), Some((Strip::Coll, 1)), "from Welcome: the first tab (0.6.0)");
        assert_eq!(cycle(&[], None, 1), None);
    }

    #[test]
    fn the_header_follows_the_shown_view() {
        assert_eq!(toolbar_view(true, "", false), Some(ViewKey::CollectionData));
        assert_eq!(toolbar_view(false, "", false), None, "Welcome");
        assert_eq!(toolbar_view(false, "host", false), Some(ViewKey::Host));
        assert_eq!(toolbar_view(false, "watch", false), Some(ViewKey::Watch));
        assert_eq!(toolbar_view(false, "cmdlog", false), None);
        assert_eq!(toolbar_view(true, "host", true), Some(ViewKey::Query), "a query tab covers the rest");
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

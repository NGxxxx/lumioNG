//! Command palette (Ctrl/⌘+K; port of the palette part of `AppDialogs.svelte` + `CommandPalette.svelte`):
//! Recent (query history + collections opened lately), Collections and Databases of every open session,
//! the 0.6.0 commands in their Actions / Query / Go to / View groups (disabled ones hidden), the
//! server screens, view toggles and saved queries; ranking by `lumio_domain::palette`. Commands run
//! through `controllers::commands`.

use std::sync::{Arc, Mutex, OnceLock};

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::commands::Commands;
use super::query::QueryTabs;
use super::sessions::Sessions;
use crate::bridge::{lock, Bridge};
use crate::command_labels::current_platform;
use crate::i18n::catalog;
use crate::msg::msg;
use crate::prefs::Prefs;
use crate::{AppWindow, LabelPart, PaletteRow, ShellUi};
use lumio_domain::commands::shortcut;
use lumio_domain::palette::{filter_palette, group_matches, parse_recent_collection_id, recent_palette_items, split_by_ranges, PaletteItem, RecentQuery, PALETTE_LIMIT};
use lumio_domain::shortcuts::{format_combo, Platform};

/// Group ids are message keys (translated in Slint).
const GROUP_ACTIONS: &str = "palette_group_actions";
const GROUP_QUERY: &str = "palette_group_query";
const GROUP_NAVIGATE: &str = "palette_group_navigate";
const GROUP_VIEW: &str = "palette_group_view";
const GROUP_RECENT: &str = "palette_group_recent";
const GROUP_DATABASES: &str = "palette_group_databases";
const GROUP_COLLECTIONS: &str = "palette_group_collections";
const GROUP_SAVED: &str = "palette_group_saved";

/// `(command id, label key, group, extra keywords)`: 0.6.0 `PALETTE_COMMANDS` in its order, then the
/// screens the native app reaches from the Tools menu (server / admin tabs, ruling 34).
const COMMANDS: &[(&str, &str, &str, &str)] = &[
    ("file.newQuery", "tab_bar_new_query", GROUP_ACTIONS, "new query aggregate script mongosh console"),
    ("file.newDocument", "menu_new_document", GROUP_ACTIONS, "insert add document"),
    ("file.refresh", "menu_refresh", GROUP_ACTIONS, "reload reread"),
    ("file.import", "menu_import", GROUP_ACTIONS, "import load json csv bson sql"),
    ("file.export", "menu_export", GROUP_ACTIONS, "export save json csv bson sql"),
    ("file.sessionManager", "menu_session_manager", GROUP_ACTIONS, "connect connection open new"),
    ("query.run", "menu_run_query", GROUP_QUERY, "run execute"),
    ("query.runSelection", "menu_run_selection", GROUP_QUERY, "run selection execute"),
    ("query.stop", "menu_stop", GROUP_QUERY, "stop cancel abort"),
    ("query.explain", "menu_explain", GROUP_QUERY, "explain plan"),
    ("query.aggregate", "menu_aggregate", GROUP_QUERY, "aggregate pipeline"),
    ("query.watch", "menu_watch_changes", GROUP_QUERY, "watch change stream live"),
    ("query.save", "menu_save_query", GROUP_QUERY, "save query library"),
    ("goto.host", "nav_overview", GROUP_NAVIGATE, "host server status dashboard"),
    ("goto.database", "palette_group_databases", GROUP_NAVIGATE, "database collections"),
    ("goto.data", "view_data", GROUP_NAVIGATE, "data grid documents"),
    ("goto.schema", "view_schema", GROUP_NAVIGATE, "schema fields"),
    ("goto.nextTab", "menu_next_tab", GROUP_NAVIGATE, "tab next"),
    ("goto.prevTab", "menu_previous_tab", GROUP_NAVIGATE, "tab previous"),
    ("view.resetToDefault", "menu_reset_to_default", GROUP_VIEW, "reset defaults settings preferences"),
    ("edit.undo", "undo_last", GROUP_ACTIONS, "undo revert"),
    ("query.history", "cmd_query_history", GROUP_QUERY, "history runs past queries"),
    ("help.shortcuts", "menu_keyboard_shortcuts", GROUP_VIEW, "keys keyboard"),
    ("help.about", "menu_about", GROUP_VIEW, "version license"),
    ("help.exportDiagnostics", "menu_export_diagnostics", GROUP_ACTIONS, "diagnostics bug report logs"),
    ("help.mongoshCompat", "menu_mongosh_compat", GROUP_VIEW, "mongosh methods shim"),
    ("tools.mcpSettings", "menu_mcp_settings", GROUP_ACTIONS, "mcp ai assistant claude"),
    ("tools.auditLog", "menu_audit_log", GROUP_ACTIONS, "audit log integrity"),
    ("tools.exportSettings", "menu_export_settings", GROUP_ACTIONS, "export settings preferences backup"),
    ("tools.importSettings", "menu_import_settings", GROUP_ACTIONS, "import settings preferences restore"),
    ("file.quit", "menu_quit", GROUP_VIEW, "exit close"),
    ("view.nativeFrame", "menu_native_frame", GROUP_VIEW, "window frame title bar"),
    ("server.ops", "host_tab_current_ops", GROUP_ACTIONS, "operations kill slow"),
    ("server.users", "users_roles_toggle_users", GROUP_ACTIONS, "users admin accounts"),
    ("server.roles", "users_roles_toggle_roles", GROUP_ACTIONS, "roles privileges admin"),
    ("server.gridfs", "gridfs_tab", GROUP_ACTIONS, "files bucket gridfs"),
    ("server.compare", "menu_compare", GROUP_ACTIONS, "compare sync diff"),
    ("server.csfle", "csfle_tab", GROUP_ACTIONS, "encryption csfle keys encrypt"),
    ("server.atlas", "atlas_browser_toggle", GROUP_ACTIONS, "atlas cloud clusters"),
];

/// 0.6.0 `VIEW_TOGGLES`: `(id, label key, command it runs)`. "Review cell edits" is left out: edits are
/// always staged (ruling 49). Density rows are built separately (label "Density: <value>").
const TOGGLES: &[(&str, &str, &str)] = &[
    ("toggle:theme", "palette_toggle_theme", "view.toggleTheme"),
    ("toggle:wrap", "palette_toggle_wrap", "view.toggleWrap"),
    ("toggle:log", "palette_toggle_log", "view.toggleLog"),
    ("toggle:saved", "palette_toggle_saved", "view.toggleSavedQueries"),
    ("toggle:mcp", "palette_toggle_mcp", "tools.toggleMcp"),
    ("view:indexes", "view_indexes", "goto.indexes"),
    ("view:info", "view_info", "goto.info"),
];

const DENSITIES: [(&str, &str); 3] = [("compact", "density_compact"), ("comfortable", "density_comfortable"), ("spacious", "density_spacious")];

#[derive(Default)]
struct State {
    items: Vec<PaletteItem>,
    /// Ids of the runnable rows on screen, in order.
    flat: Vec<String>,
}

pub struct Palette {
    b: Bridge,
    sessions: Arc<Sessions>,
    st: Mutex<State>,
    commands: OnceLock<Arc<Commands>>,
    query: OnceLock<Arc<QueryTabs>>,
    prefs: OnceLock<Arc<Prefs>>,
}

fn tr(key: &str, lang: &str) -> String {
    catalog::text(key, lang).unwrap_or_else(|| key.to_string())
}

/// Items for the commands (labels in `lang`, English as keywords so either language finds them);
/// `enabled` marks the runnable ones (the others are hidden, as 0.6.0 disabled them).
pub fn command_items(lang: &str, platform: Platform, enabled: &dyn Fn(&str) -> bool) -> Vec<PaletteItem> {
    let mut out: Vec<PaletteItem> = COMMANDS
        .iter()
        .map(|(id, key, group, kw)| PaletteItem {
            id: format!("cmd:{id}"),
            group: (*group).into(),
            label: tr(key, lang),
            keywords: Some(format!("{} {kw}", catalog::text(key, "en").unwrap_or_default())),
            shortcut: shortcut(id).map(|c| format_combo(c, platform)),
            disabled: !enabled(id),
            ..Default::default()
        })
        .collect();
    out.extend(TOGGLES.iter().map(|(id, key, cmd)| PaletteItem {
        id: (*id).into(),
        group: GROUP_VIEW.into(),
        label: tr(key, lang),
        keywords: catalog::text(key, "en"),
        disabled: !enabled(cmd),
        ..Default::default()
    }));
    let density = tr("menu_density", lang);
    out.extend(DENSITIES.iter().map(|(d, key)| PaletteItem {
        id: format!("density:{d}"),
        group: GROUP_VIEW.into(),
        label: format!("{density}: {}", tr(key, lang)),
        keywords: Some(format!("density row height {}", catalog::text(key, "en").unwrap_or_default())),
        ..Default::default()
    }));
    out
}

/// The command a non-collection palette id runs (`None`: not a command row).
pub fn command_of(id: &str) -> Option<String> {
    if let Some(c) = id.strip_prefix("cmd:") {
        return Some(c.to_string());
    }
    if let Some(d) = id.strip_prefix("density:") {
        return Some(format!("density.{d}"));
    }
    TOGGLES.iter().find(|t| t.0 == id).map(|t| t.2.to_string())
}

/// Encodes a collection target as an item id (unit separators never occur in names from the server
/// in practice; ids are only decoded by [`parse_collection_id`]).
pub fn collection_id(session: &str, db: &str, coll: &str) -> String {
    format!("ns:{session}\u{1f}{db}\u{1f}{coll}")
}

pub fn parse_collection_id(id: &str) -> Option<(String, String, String)> {
    let rest = id.strip_prefix("ns:")?;
    let mut it = rest.splitn(3, '\u{1f}');
    Some((it.next()?.to_string(), it.next()?.to_string(), it.next()?.to_string()))
}

/// A database row's id.
pub fn database_id(session: &str, db: &str) -> String {
    format!("db:{session}\u{1f}{db}")
}

pub fn parse_database_id(id: &str) -> Option<(String, String)> {
    let (s, d) = id.strip_prefix("db:")?.split_once('\u{1f}')?;
    Some((s.to_string(), d.to_string()))
}

impl Palette {
    pub fn new(b: Bridge, sessions: Arc<Sessions>) -> Arc<Palette> {
        Arc::new(Palette { b, sessions, st: Mutex::new(State::default()), commands: OnceLock::new(), query: OnceLock::new(), prefs: OnceLock::new() })
    }

    /// Command dispatch (menus / shortcuts share it), recent collections (prefs) and query tabs
    /// (history, saved queries). Without them the palette lists collections only.
    pub fn set_links(&self, commands: Arc<Commands>, prefs: Arc<Prefs>) {
        let _ = self.commands.set(commands);
        let _ = self.prefs.set(prefs);
    }

    pub fn set_query(&self, query: Arc<QueryTabs>) {
        let _ = self.query.set(query);
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<ShellUi>();
        let me = self.clone();
        g.on_palette_query(move |q| me.query(&q));
        let me = self.clone();
        g.on_palette_run(move |i| me.run(i));
        let me = self.clone();
        ui.on_open_palette(move || me.open());
    }

    fn recent_items(&self) -> Vec<PaletteItem> {
        let queries: Vec<RecentQuery> = self
            .query
            .get()
            .map(|q| q.history.entries().into_iter().map(|e| RecentQuery { id: e.id, db: e.db, script: e.script, session_label: e.session_label }).collect())
            .unwrap_or_default();
        let colls = super::recent::read(self.prefs.get().and_then(|p| p.get(super::recent::KEY)).as_deref());
        // Only collections of an open session can be opened.
        let open: Vec<(Option<i64>, String, String)> = self.sessions.palette_namespaces().into_iter().filter_map(|(s, _, d, c)| self.sessions.session_info(&s).map(|i| (i.conn_id.map(i64::from), d, c))).collect();
        let colls: Vec<_> = colls.into_iter().filter(|c| open.iter().any(|(id, d, k)| *id == c.conn_id && *d == c.db && *k == c.coll)).collect();
        let mut items = recent_palette_items(&queries, &colls);
        for it in &mut items {
            it.group = GROUP_RECENT.into();
        }
        items
    }

    pub fn open(&self) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let lang = ui.get_language_key().to_string();
        // Namespaces first: jumping to a collection is the most common reason to open the palette (0.6.0).
        let mut items = self.recent_items();
        let mut seen_dbs = std::collections::HashSet::new();
        let mut dbs = Vec::new();
        for (sid, label, db, coll) in self.sessions.palette_namespaces() {
            if seen_dbs.insert((sid.clone(), db.clone())) {
                dbs.push(PaletteItem { id: database_id(&sid, &db), group: GROUP_DATABASES.into(), detail: Some(label.clone()), label: db.clone(), ..Default::default() });
            }
            items.push(PaletteItem {
                id: collection_id(&sid, &db, &coll),
                group: GROUP_COLLECTIONS.into(),
                keywords: Some(format!("{db}.{coll}")),
                detail: Some(format!("{db} · {label}")),
                label: coll,
                ..Default::default()
            });
        }
        items.extend(dbs);
        let enabled = |id: &str| self.commands.get().is_none_or(|c| c.enabled(&ui, id));
        items.extend(command_items(&lang, current_platform(), &enabled));
        if self.sessions.active_session().is_some() {
            if let Some(q) = self.query.get() {
                items.extend(q.saved_queries().into_iter().map(|(id, name, db)| PaletteItem { id: format!("saved:{id}"), group: GROUP_SAVED.into(), label: name, detail: db, ..Default::default() }));
            }
        }
        lock(&self.st).items = items;
        let g = ui.global::<ShellUi>();
        g.set_palette_context(ModelRc::new(VecModel::from(self.context(&ui))));
        g.set_palette_active(0);
        g.set_modal("palette".into());
        self.query("");
    }

    /// Context chips: the focused session and the shown collection (0.6.0 `paletteContext`).
    fn context(&self, ui: &AppWindow) -> Vec<SharedString> {
        let mut out = Vec::new();
        if let Some(s) = self.sessions.active_session() {
            out.push(s.label.into());
        }
        if let Some(c) = self.commands.get().and_then(|c| c.shown_collection(ui)) {
            out.push(c.into());
        }
        out
    }

    fn query(&self, q: &str) {
        let (rows, flat) = {
            let st = lock(&self.st);
            let groups = group_matches(filter_palette(&st.items, q, PALETTE_LIMIT));
            let mut rows = Vec::new();
            let mut flat = Vec::new();
            for g in groups {
                rows.push(PaletteRow { header: true, group: msg(&g.group, &[]), index: -1, ..Default::default() });
                for m in g.matches {
                    let parts: Vec<LabelPart> = split_by_ranges(&m.item.label, &m.ranges).into_iter().map(|(text, hit)| LabelPart { text: text.into(), hit }).collect();
                    rows.push(PaletteRow {
                        header: false,
                        group: Default::default(),
                        parts: ModelRc::new(VecModel::from(parts)),
                        detail: m.item.detail.as_deref().unwrap_or_default().into(),
                        shortcut: m.item.shortcut.as_deref().unwrap_or_default().into(),
                        index: flat.len() as i32,
                    });
                    flat.push(m.item.id.clone());
                }
            }
            (rows, flat)
        };
        let count = flat.len() as i32;
        lock(&self.st).flat = flat;
        self.b.with_ui(|ui| {
            let g = ui.global::<ShellUi>();
            g.set_palette_rows(ModelRc::new(VecModel::from(rows)));
            g.set_palette_count(count);
        });
    }

    fn run(&self, index: i32) {
        let id = usize::try_from(index).ok().and_then(|i| lock(&self.st).flat.get(i).cloned());
        let Some(id) = id else { return };
        let Some(ui) = self.b.ui.upgrade() else { return };
        ui.global::<ShellUi>().set_modal("".into());
        if let Some((sid, db, coll)) = parse_collection_id(&id) {
            self.sessions.open_collection(&sid, db, coll);
        } else if let Some((sid, db)) = parse_database_id(&id) {
            self.sessions.set_active(&sid);
            if let Some(c) = self.commands.get() {
                c.open_database(&sid, &db);
            }
        } else if let Some((db, coll)) = parse_recent_collection_id(&id) {
            let conn: Option<i64> = id.strip_prefix("recent:c:").and_then(|r| r.split('/').next()).and_then(|c| c.parse().ok());
            let target = self.sessions.palette_namespaces().into_iter().find(|(s, _, d, c)| *d == db && *c == coll && self.sessions.session_info(s).map(|i| i.conn_id.map(i64::from)) == Some(conn));
            if let Some((sid, _, d, c)) = target {
                self.sessions.open_collection(&sid, d, c);
            }
        } else if let Some(e) = id.strip_prefix("recent:q:") {
            if let Some(q) = self.query.get() {
                q.open_history_entry(e);
            }
        } else if let Some(n) = id.strip_prefix("saved:").and_then(|n| n.parse::<u32>().ok()) {
            if let Some(q) = self.query.get() {
                q.open_saved(n);
            }
        } else if let (Some(cmd), Some(c)) = (command_of(&id), self.commands.get()) {
            c.run(&cmd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_and_database_ids_round_trip_with_dots_and_slashes() {
        let id = collection_id("conn:3", "app", "a/b.c:d");
        assert_eq!(parse_collection_id(&id), Some(("conn:3".into(), "app".into(), "a/b.c:d".into())));
        assert_eq!(parse_collection_id("cmd:help.about"), None);
        assert_eq!(parse_database_id(&database_id("adhoc:1", "my.db")), Some(("adhoc:1".into(), "my.db".into())));
        assert_eq!(parse_database_id(&id), None);
    }

    #[test]
    fn commands_are_found_in_either_language() {
        let all = |_: &str| true;
        let vi = command_items("vi", Platform::Other, &all);
        let r = filter_palette(&vi, "about", 10);
        assert_eq!(r.first().map(|m| m.item.id.as_str()), Some("cmd:help.about"), "English keyword matches a Vietnamese label");
        let about = vi.iter().find(|i| i.id == "cmd:help.about").unwrap();
        assert_eq!(about.shortcut.as_deref(), Some("F1"));
        let en = command_items("en", Platform::Other, &all);
        assert_eq!(filter_palette(&en, "session", 10)[0].item.id, "cmd:file.sessionManager");
    }

    #[test]
    fn disabled_commands_are_hidden_and_groups_follow_0_6_0() {
        let only_view = |id: &str| !id.starts_with("query.");
        let items = command_items("en", Platform::Other, &only_view);
        assert!(filter_palette(&items, "run query", 10).iter().all(|m| m.item.id != "cmd:query.run"));
        let group = |id: &str| items.iter().find(|i| i.id == id).map(|i| i.group.clone()).unwrap();
        assert_eq!(group("cmd:query.run"), GROUP_QUERY);
        assert_eq!(group("cmd:goto.host"), GROUP_NAVIGATE);
        assert_eq!(group("cmd:file.quit"), GROUP_VIEW);
        assert_eq!(group("toggle:wrap"), GROUP_VIEW);
        let d = items.iter().find(|i| i.id == "density:spacious").unwrap();
        assert_eq!(d.label, "Density: Spacious");
    }

    #[test]
    fn every_row_maps_to_a_command() {
        let items = command_items("en", Platform::Other, &|_| true);
        for it in &items {
            assert!(command_of(&it.id).is_some(), "{}", it.id);
        }
        assert_eq!(command_of("toggle:log").as_deref(), Some("view.toggleLog"));
        assert_eq!(command_of("density:compact").as_deref(), Some("density.compact"));
        assert_eq!(command_of("ns:x"), None);
    }
}

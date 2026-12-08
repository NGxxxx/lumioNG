//! Collection tabs: strip index 0 is Welcome, then one tab per opened collection (of any open
//! session). A reconnect keeps a session's tabs (same session id); closing the session closes only
//! its own tabs. Each tab pages through its documents in Table / Tree / JSON views (through
//! [`super::grid_bridge`]) with a remembered layout (prefs `lumio.gridLayout.v1`).
//!
//! Plain `Send` state lives here behind a mutex; the views are UI-thread objects in `grid_bridge`.
//! Submodules: `paging`, `toolbar` (Run, history, view presets), `chips`, `columns`, `editing`,
//! `menus`, `drawer` (DocPeek + references), `screens` (document screens, Watch).

use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use lumio_core::services::index;
use lumio_core::state::AppState;
use lumio_domain::grid::SortKey;
use lumio_domain::keyset::DEEP_SKIP_HINT_THRESHOLD;
use lumio_domain::paging::page_count;
use lumio_domain::pending_edits::PendingEdit;
use lumio_domain::search::compile_search;
use lumio_grid::{GridAction, TableLayout};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::collection_chips::ChipEditor;
use super::collection_edit::EditKind;
use super::collection_query::Loaded;
use super::collection_toolbar as tb;
use super::docs::Docs;
use super::grid_bridge::{self as gb, View};
use super::grid_layout::{layout_ns, load_layout, save_layout, SavedLayout, LAYOUT_KEY};
use super::grid_menu::{menu_heading, menu_row};
use super::peek::{self, PeekState};
use super::server::ServerTabs;
use super::undo;
use crate::bridge::{lock, Bridge};
use crate::controllers::now_ms;
use crate::msg::msg;
use crate::prefs::Prefs;
use crate::{AppWindow, CollUi, Msg, TabItem, Theme};

mod chips;
mod columns;
mod drawer;
mod editing;
mod menus;
mod paging;
mod screens;
mod toolbar;
pub use drawer::RefDeliver;

use chips::EditorEvent;

/// prefs key of the grid depth (0.6.0 `settings.gridMaxDepth`): "1".."n" or "all".
pub const DEPTH_KEY: &str = "grid-max-depth";
const DEFAULT_PAGE_SIZE: usize = 50;

#[derive(Debug, Clone, Default)]
struct Drafts {
    filter: String,
    sort: String,
    projection: String,
    search: String,
}

struct Tab {
    id: u64,
    session: String,
    color: Option<slint::Color>,
    db: String,
    coll: String,
    view: View,
    sort: Vec<SortKey>,
    /// Remembered layout (hidden / pinned / user widths / order); `sort` and `mode` live above.
    saved: SavedLayout,
    /// Toolbar text fields as typed (filter / sort / fields / quick search).
    drafts: Drafts,
    /// Message key of the toolbar's validation error ("" = none).
    toolbar_error: &'static str,
    /// Staged cell edits (pending edits bar). Undo is app-wide (`controllers/undo.rs`).
    pending: Vec<PendingEdit>,
    /// Filter shown as conditions (0) or JSON (1); quick-syntax input text / error; the open
    /// condition editor.
    filter_mode: u8,
    quick: String,
    quick_error: bool,
    editor: Option<ChipEditor>,
    /// Fields an index leads with (chip "may be slow" hints), read once when the tab opens.
    indexed: HashSet<String>,
    /// The tab's DocPeek drawer.
    peek: PeekState,
    /// A page has arrived since the tab opened (in-grid loading placeholder until then).
    loaded_once: bool,
    load_started: Option<std::time::Instant>,
    /// Applied filter ("" = all documents).
    filter: String,
    page: usize,
    page_size: usize,
    total: usize,
    all_shown: bool,
    loaded: Option<Loaded>,
    last_ms: Option<u64>,
    last_skip: usize,
    /// Race guard: a load applies only if no newer load started meanwhile.
    generation: u64,
    loading: bool,
}

impl Tab {
    fn ns(&self) -> String {
        layout_ns(&self.session, &self.db, &self.coll)
    }
    fn page_count(&self) -> usize {
        page_count(self.total, self.page_size)
    }
}

/// What the open grid menu refers to.
#[derive(Debug, Clone)]
struct MenuCtx {
    tab: u64,
    view: View,
    row: Option<usize>,
    path: Option<String>,
}

#[derive(Default)]
struct State {
    tabs: Vec<Tab>,
    /// Index in the tab strip: 0 = Welcome, `i + 1` = `tabs[i]`.
    current: usize,
    next_id: u64,
    depth: Option<usize>,
    menu: Option<MenuCtx>,
    /// The open edit dialog.
    edit: Option<EditCtx>,
    /// The open delete confirmation.
    delete: Option<DeleteJob>,
    /// The open "Where is this ID from?" menu, its position, and the newest-click-wins counter.
    ref_menu: Option<drawer::RefMenu>,
    ref_xy: (f32, f32),
    ref_seq: u64,
    /// Drawer width / pinned (prefs `peek-width`, `peek-pinned`, app-wide as in 0.6.0).
    peek_width: f32,
    peek_pinned: bool,
    /// The fields chooser's draft of hidden columns `(tab, hidden)` while it is open.
    fields_draft: Option<(u64, Vec<String>)>,
}

/// A delete waiting for its confirmation: namespace, `_id`s, what to do afterwards.
struct DeleteJob {
    session: String,
    db: String,
    coll: String,
    ids: Vec<String>,
    done: Box<dyn FnOnce(&AppWindow) + Send>,
}

#[derive(Debug, Clone)]
struct EditCtx {
    tab: u64,
    id_json: String,
    path: String,
    original: Option<serde_json::Value>,
    kind: EditKind,
}

/// `(environment, colour, collections of the db)` of a session (see `Sessions::session_info`).
type SessionLookup = Box<dyn Fn(&str, &str) -> Option<(String, String, Vec<String>)> + Send + Sync>;

impl State {
    fn tab(&mut self, id: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }
    fn current_tab(&self) -> Option<&Tab> {
        self.current.checked_sub(1).and_then(|i| self.tabs.get(i))
    }
}

/// The tab to show after closing strip index `closed` (≥ 1) while `current` was shown; `remaining` is
/// the number of collection tabs left. Closing the current tab shows its right neighbour, else the left
/// one (Welcome when none is left).
pub fn index_after_close(current: usize, closed: usize, remaining: usize) -> usize {
    use std::cmp::Ordering::*;
    match closed.cmp(&current) {
        Less => current - 1,
        Equal => closed.min(remaining),
        Greater => current,
    }
}

/// 0.6.0 `readGridDepth`: "all" → unlimited, a positive number → that depth, anything else → 1.
pub fn parse_depth(v: Option<&str>) -> Option<usize> {
    match v {
        Some("all") => None,
        Some(s) => Some(s.trim().parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 1.0).map_or(1, |n| n.floor() as usize)),
        None => Some(1),
    }
}

pub fn depth_value(d: Option<usize>) -> String {
    d.map_or_else(|| "all".to_string(), |n| n.to_string())
}

/// Grid row height for the UI size (24 px at the default 13 px body text).
pub fn row_height(font_size: f32) -> f32 {
    (font_size * 1.85 * super::settings::density_factor()).round()
}

pub struct CollectionTabs {
    b: Bridge,
    prefs: Arc<Prefs>,
    me: Weak<CollectionTabs>,
    st: Mutex<State>,
    lookup: OnceLock<SessionLookup>,
    sessions: OnceLock<Weak<super::sessions::Sessions>>,
    /// Document screens and the server tabs (Watch this document), linked once after both exist.
    links: OnceLock<(Arc<Docs>, Arc<ServerTabs>)>,
}

/// The rows a command applies to: the selection, else the clicked `row`.
fn target_rows(id: u64, view: View, row: Option<usize>) -> Vec<usize> {
    let mut rows = gb::target_docs(id, view);
    if rows.is_empty() {
        rows.extend(row);
    }
    rows
}

/// Ctrl+Z / Cmd+Z (no Shift) reaching the grid unhandled: undo the tab's newest write.
pub fn is_undo_key(e: &lumio_grid::types::EventData) -> bool {
    let ev = lumio_grid::types::GridEvent::from(e.clone());
    ev.kind == lumio_grid::types::EventKind::Key && ev.mods.command() && !ev.mods.shift && ev.text.eq_ignore_ascii_case("z")
}

/// 0.6.0 `exportRequest` column visibility: not hidden, nor under a hidden prefix.
pub fn export_column_visible(path: &str, hidden: &[String]) -> bool {
    !hidden.iter().any(|h| h == path || path.strip_prefix(h.as_str()).is_some_and(|rest| rest.starts_with('.')))
}

/// `(session, db, coll, typed filter)` of an open tab (workspace snapshot).
pub type OpenTab = (String, String, String, String);

impl CollectionTabs {
    pub fn new(b: Bridge, prefs: Arc<Prefs>) -> Arc<CollectionTabs> {
        let depth = parse_depth(prefs.get(DEPTH_KEY).as_deref());
        let peek_width = peek::read_width(prefs.get(peek::WIDTH_KEY).as_deref());
        let peek_pinned = peek::read_pinned(prefs.get(peek::PINNED_KEY).as_deref());
        // The app-wide undo stack: an undo that wrote to a namespace reloads its open tabs.
        let u = undo::install(b.clone());
        let tabs = Arc::new_cyclic(|me| CollectionTabs {
            b,
            prefs,
            me: me.clone(),
            st: Mutex::new(State { depth, peek_width, peek_pinned, ..State::default() }),
            lookup: OnceLock::new(),
            sessions: OnceLock::new(),
            links: OnceLock::new(),
        });
        let me = Arc::downgrade(&tabs);
        u.on_changed(move |_, session, db, coll, id| {
            if let Some(me) = me.upgrade() {
                me.reload_ns(session, db, coll);
                me.peek_undo_changed(session, db, coll);
                // An open document form on the rewritten document says so (0.6.0 `undo.changed`).
                if let (Some(id), Some((docs, _))) = (id, me.links.get()) {
                    docs.note_undo(session, db, coll, &[id.to_string()]);
                }
            }
        });
        tabs
    }

    /// Lets the tabs read a session's environment, colour and collections (Sessions owns the tabs,
    /// so it is a weak link set once after both exist).
    pub fn set_session_lookup(&self, sessions: &Arc<super::sessions::Sessions>) {
        let s = Arc::downgrade(sessions);
        let _ = self.sessions.set(s.clone());
        let _ = self.lookup.set(Box::new(move |id, db| s.upgrade()?.coll_context(id, db)));
    }

    /// Connects the document screens (document form, bulk, export, import, admin) and the server tabs
    /// to the tabs: row / toolbar menus open them, a write reloads the affected open tabs, import /
    /// export runs are listed as background tasks.
    pub fn set_links(&self, docs: Arc<Docs>, server: Arc<ServerTabs>) {
        let me = self.me.clone();
        docs.set_on_changed(move |_, session, db, coll| {
            if let Some(me) = me.upgrade() {
                me.reload_ns(session, db, coll);
            }
        });
        docs.set_jobs(server.jobs.clone());
        let _ = self.links.set((docs, server));
    }

    /// Reloads (with a recount) every open tab of `db.coll` on `session`; an empty `coll` = every tab of `db`.
    pub fn reload_ns(self: &Arc<Self>, session: &str, db: &str, coll: &str) {
        let ids: Vec<u64> = lock(&self.st).tabs.iter().filter(|t| t.session == session && t.db == db && (coll.is_empty() || t.coll == coll)).map(|t| t.id).collect();
        for id in ids {
            self.load(id, true);
        }
    }

    /// The session refuses writes (read-only connection): the drawer offers no Edit / Delete.
    fn session_read_only(&self, session: &str) -> bool {
        self.sessions.get().and_then(Weak::upgrade).and_then(|s| s.session_info(session)).is_some_and(|i| i.read_only)
    }

    /// The saved-connection id of a session (`None`: ad-hoc or unknown).
    fn conn_id_of(&self, session: &str) -> Option<i64> {
        self.sessions.get()?.upgrade()?.session_info(session)?.conn_id.map(i64::from)
    }

    /// `(session, db, coll, typed filter)` of every open tab in strip order, and the shown one's
    /// index (workspace snapshot).
    pub fn open_tabs(&self) -> (Vec<OpenTab>, Option<usize>) {
        let st = lock(&self.st);
        let tabs = st.tabs.iter().map(|t| (t.session.clone(), t.db.clone(), t.coll.clone(), t.drafts.filter.clone())).collect();
        (tabs, st.current.checked_sub(1))
    }

    /// Opens a tab with `filter` typed in its filter box but not applied (0.6.0 workspace restore:
    /// "Nothing is run automatically" — the first page loads unfiltered).
    pub fn open_with_draft(self: &Arc<Self>, session: String, color: Option<slint::Color>, db: String, coll: String, filter: String) {
        self.open(session.clone(), color, db.clone(), coll.clone());
        if !filter.is_empty() {
            if let Some(t) = lock(&self.st).tabs.iter_mut().find(|t| t.session == session && t.db == db && t.coll == coll) {
                t.drafts.filter = filter;
            }
            self.b.with_ui(|ui| self.push(ui));
        }
    }

    /// Shows the tab of `db.coll` on `session` if it is open (workspace restore's active tab).
    pub fn show_tab(&self, session: &str, db: &str, coll: &str) {
        let i = lock(&self.st).tabs.iter().position(|t| t.session == session && t.db == db && t.coll == coll);
        if let Some(i) = i {
            self.select(i + 1);
        }
    }

    /// Types `filter` into the open tab of `db.coll` on `session` and runs it (0.6.0 `pendingFilter`:
    /// the diagram's "Open filter"). Does nothing when that tab is not open.
    pub fn run_filter(self: &Arc<Self>, session: &str, db: &str, coll: &str, filter: String) {
        let id = {
            let mut st = lock(&self.st);
            let Some(t) = st.tabs.iter_mut().find(|t| t.session == session && t.db == db && t.coll == coll) else { return };
            t.drafts.filter = filter;
            t.id
        };
        self.run(id);
    }

    // ── app-wide commands (controllers/commands.rs: menus, global shortcuts, palette) ──────────

    /// `(session, db, coll)` of the strip's current tab (Welcome: `None`).
    pub fn current_target(&self) -> Option<(String, String, String)> {
        lock(&self.st).current_tab().map(|t| (t.session.clone(), t.db.clone(), t.coll.clone()))
    }

    /// Staged cell edits not committed yet, over every tab (quit confirmation).
    pub fn pending_count(&self) -> usize {
        lock(&self.st).tabs.iter().map(|t| t.pending.len()).sum()
    }

    /// Staged cell edits in the tabs of `session` (disconnect confirmation).
    pub fn pending_count_of(&self, session: &str) -> usize {
        lock(&self.st).tabs.iter().filter(|t| t.session == session).map(|t| t.pending.len()).sum()
    }

    /// Runs a File / View / Go to command on the current tab: "refresh" | "new_doc" | "import" |
    /// "export" | "undo" | "reset_layout" | "indexes" | "schema" | "info".
    /// "undo" is the app-wide stack's newest entry (ruling 131), not tied to the current tab.
    pub fn command(self: &Arc<Self>, action: &str) {
        if action == "undo" {
            if let Some(u) = undo::get() {
                u.undo_last();
            }
            return;
        }
        self.with_current(|me, id| match action {
            "refresh" => me.load(id, true),
            "new_doc" => me.new_document(id),
            "import" => me.import(id),
            "export" => me.export(id, None),
            "reset_layout" => me.reset_layout(id),
            "indexes" | "schema" | "info" => me.admin(id, action),
            _ => {}
        });
    }

    fn session_info(&self, session: &str, db: &str) -> Option<(String, String, Vec<String>)> {
        self.lookup.get().and_then(|f| f(session, db))
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let me = self.clone();
        ui.on_select_tab(move |i| me.select(i.max(0) as usize));
        let me = self.clone();
        ui.on_close_tab(move |i| me.close(i.max(0) as usize));
        // Ctrl+Z undoes the tab's newest write (the grids leave it unhandled).
        let me = self.clone();
        ui.on_table_event(move |e| gb::route(View::Table, e.clone()) || me.undo_key(&e) || me.escape_key(&e));
        let me = self.clone();
        ui.on_tree_event(move |e| gb::route(View::Tree, e.clone()) || me.undo_key(&e) || me.escape_key(&e));
        let me = self.clone();
        ui.on_json_event(move |e| gb::route(View::Json, e.clone()) || me.undo_key(&e) || me.escape_key(&e));
        if let Some(u) = undo::get() {
            u.wire(ui);
        }
        let g = ui.global::<CollUi>();
        // `on!(setter, |me, args| body)`: a callback holding a clone of `self`.
        macro_rules! on {
            ($setter:ident, |$me:ident $(, $arg:ident)*| $body:expr) => {{
                let $me = self.clone();
                g.$setter(move |$($arg),*| $body);
            }};
        }
        // `on_tab!(setter, |me, id, args| body)`: the same, run on the current tab (none: ignored).
        macro_rules! on_tab {
            ($setter:ident, |$me:ident, $id:ident $(, $arg:ident)*| $body:expr) => {{
                let me = self.clone();
                g.$setter(move |$($arg),*| me.with_current(|$me, $id| $body));
            }};
        }
        on_tab!(on_open_more, |me, id, x, y| me.open_more(id, x, y));
        on_tab!(on_set_view, |me, id, v| me.set_view(id, View::from_i32(v)));
        on!(on_set_depth, |me, v| me.set_depth(parse_depth(Some(v.as_str()))));
        on_tab!(on_go_to_page, |me, id, n| me.go_to_page(id, n as f64));
        on_tab!(on_set_page_size, |me, id, n| me.set_page_size(id, n));
        on_tab!(on_show_all, |me, id, confirmed| me.show_all(id, confirmed));
        on_tab!(on_back_to_paged, |me, id| me.back_to_paged(id));
        on!(on_menu_action, |me, a| {
            if !super::grid_menu::dispatch(a.as_str()) {
                me.menu_action(a.as_str());
            }
        });
        on_tab!(on_draft_changed, |me, id, kind, text| me.draft_changed(id, kind.as_str(), text.to_string()));
        on_tab!(on_run, |me, id| me.run(id));
        on_tab!(on_remove_chip, |me, id, i| me.remove_chip(id, i.max(0) as usize));
        on_tab!(on_open_history, |me, id, x, y| me.open_history(id, x, y));
        on_tab!(on_open_views, |me, id, x, y| me.open_views(id, x, y));
        // The query results reuse the edit dialog with their own handler (ruling 220).
        on!(on_edit_commit, |me, t| {
            if !super::grid_menu::dispatch_edit(t.as_str()) {
                me.edit_commit(t.as_str());
            }
        });
        on_tab!(on_commit_pending, |me, id| me.commit_pending(id));
        on_tab!(on_discard_pending, |me, id| me.discard_pending(id));
        g.on_undo(|| {
            if let Some(u) = undo::get() {
                u.undo_last();
            }
        });
        on!(on_delete_confirm, |me| me.confirm_delete());
        on_tab!(on_peek_copy, |me, id| me.peek_action(id, View::Table, "copy"));
        on_tab!(on_peek_action, |me, id, a| me.peek_action(id, me.view_of(id), a.as_str()));
        on_tab!(on_peek_toggle, |me, id, i| me.peek_toggle(id, i.max(0) as usize));
        on_tab!(on_peek_follow, |me, id, i, x, y| me.peek_follow_field(id, i.max(0) as usize, x, y));
        on_tab!(on_peek_draft_edited, |me, id, t| me.peek_draft_edited(id, t.as_str()));
        on!(on_peek_resize, |me, w| me.peek_resize(w));
        // ---- filter chips ----
        on_tab!(on_set_filter_mode, |me, id, m| me.set_filter_mode(id, u8::from(m == 1)));
        on_tab!(on_quick_edited, |me, id, t| me.quick_edited(id, t.as_str()));
        on_tab!(on_quick_accepted, |me, id, t| me.quick_accepted(id, t.as_str()));
        on_tab!(on_quick_backspace, |me, id| me.quick_backspace(id));
        on_tab!(on_quick_down, |me, id| me.open_editor(id, None));
        on_tab!(on_edit_chip, |me, id, i| me.open_editor(id, Some(i.max(0) as usize)));
        on_tab!(on_join_or, |me, id, i| me.join_or_chips(id, i.max(0) as usize));
        on_tab!(on_ce_field_edited, |me, id, t| me.editor_event(id, EditorEvent::Field(t.to_string())));
        on_tab!(on_ce_field_accept, |me, id| me.editor_event(id, EditorEvent::AcceptField));
        on_tab!(on_ce_pick_field, |me, id, p| me.editor_event(id, EditorEvent::Pick(p.to_string())));
        on_tab!(on_ce_op_changed, |me, id, o| me.editor_event(id, EditorEvent::Op(o.to_string())));
        on_tab!(on_ce_value_edited, |me, id, i, t| me.editor_event(id, EditorEvent::Value(i.clamp(0, 2) as usize, t.to_string())));
        on_tab!(on_ce_quick_days, |me, id, n| me.editor_event(id, EditorEvent::Days(n.max(1) as u32)));
        on_tab!(on_ce_pick_known, |me, id, v| me.editor_event(id, EditorEvent::Known(v.to_string())));
        on_tab!(on_ce_apply, |me, id| me.editor_event(id, EditorEvent::Apply));
        on_tab!(on_ce_cancel, |me, id| me.editor_event(id, EditorEvent::Cancel));
        on!(on_menu_pin, |me, a| me.menu_pin(a.as_str()));
        start_loading_timer(self);
        on_tab!(on_save_view, |me, id, name| me.save_view(id, name.as_str()));
        self.wire_columns(ui);
        g.set_depth(depth_value(lock(&self.st).depth).into());
        self.push(ui);
    }

    fn with_current(self: &Arc<Self>, f: impl FnOnce(&Arc<Self>, u64)) {
        let id = lock(&self.st).current_tab().map(|t| t.id);
        if let Some(id) = id {
            f(self, id);
        }
    }

    /// Shows the tab of `db.coll` on `session`, opening it (and loading its first page) if needed.
    pub fn open(self: &Arc<Self>, session: String, color: Option<slint::Color>, db: String, coll: String) {
        let created = {
            let mut st = lock(&self.st);
            match st.tabs.iter().position(|t| t.session == session && t.db == db && t.coll == coll) {
                Some(i) => {
                    st.current = i + 1;
                    None
                }
                None => {
                    st.next_id += 1;
                    let id = st.next_id;
                    let ns = layout_ns(&session, &db, &coll);
                    let saved = load_layout(self.prefs.get(LAYOUT_KEY).as_deref(), &ns).unwrap_or_default();
                    st.tabs.push(Tab {
                        id,
                        session,
                        color,
                        db,
                        coll,
                        view: View::from_mode(&saved.mode),
                        sort: saved.sort.clone(),
                        drafts: Drafts {
                            sort: tb::sort_text(&saved.sort),
                            projection: tb::projection_text(&saved.hidden),
                            ..Drafts::default()
                        },
                        saved,
                        toolbar_error: "",
                        pending: Vec::new(),
                        filter_mode: 0,
                        quick: String::new(),
                        quick_error: false,
                        editor: None,
                        indexed: HashSet::new(),
                        peek: PeekState::default(),
                        loaded_once: false,
                        load_started: None,
                        filter: String::new(),
                        page: 1,
                        page_size: DEFAULT_PAGE_SIZE,
                        total: 0,
                        all_shown: false,
                        loaded: None,
                        last_ms: None,
                        last_skip: 0,
                        generation: 0,
                        loading: false,
                    });
                    st.current = st.tabs.len();
                    let t = st.tabs.last().expect("just pushed");
                    Some((id, t.saved.clone(), t.sort.clone()))
                }
            }
        };
        if let Some((id, saved, sort)) = &created {
            self.create_views(*id, saved, sort.clone());
        }
        self.b.with_ui(|ui| {
            ui.global::<crate::ServerUi>().invoke_deactivate(); // a server tab must not cover it
            ui.global::<crate::QueryUi>().invoke_deactivate(); // nor a query tab
            self.push(ui);
            ui.invoke_focus_view();
        });
        if let Some((id, _, _)) = created {
            self.load(id, true);
            self.load_indexed(id);
        }
    }

    /// Reads which fields an index leads with (chip "may be slow" hints; failures leave no hints).
    fn load_indexed(self: &Arc<Self>, id: u64) {
        let Some((s, d, c)) = self.tab_target(id) else { return };
        let core = self.b.core.clone();
        let me = self.clone();
        self.b.run(
            async move { index::list_indexes(s, d, c, core.state::<AppState>()).await },
            move |ui, res| {
                if let Ok(raw) = res {
                    if let Some(t) = lock(&me.st).tab(id) {
                        t.indexed = lumio_domain::field_info::indexed_leading_fields(&raw);
                    }
                    me.push(ui);
                }
            },
        );
    }

    /// The view the tab shows.
    fn view_of(&self, id: u64) -> View {
        lock(&self.st).tab(id).map_or(View::Table, |t| t.view)
    }

    /// The grid views of tab `tab` with a remembered layout.
    fn create_views(&self, tab: u64, saved: &SavedLayout, sort: Vec<SortKey>) {
        let layout = TableLayout {
            hidden: saved.hidden.clone(),
            pinned: saved.pinned.clone(),
            widths: saved.widths.iter().map(|(k, v)| (k.clone(), *v as f32)).collect(),
            order: saved.order.clone(),
        };
        let me = self.me.clone();
        gb::create(tab, &layout, sort, move |view, a| {
            if let Some(me) = me.upgrade() {
                me.grid_action(tab, view, a);
            }
        });
    }

    /// Closes the tabs of a closed session; the others stay (the current one too, when it survives).
    pub fn close_session(&self, session: &str) {
        let removed: Vec<u64> = {
            let mut st = lock(&self.st);
            let current_id = st.current_tab().map(|t| t.id);
            let removed = st.tabs.iter().filter(|t| t.session == session).map(|t| t.id).collect();
            st.tabs.retain(|t| t.session != session);
            st.current = current_id.and_then(|id| st.tabs.iter().position(|t| t.id == id)).map_or(0, |i| i + 1);
            removed
        };
        for id in removed {
            gb::remove(id);
        }
        self.b.with_ui(|ui| self.push(ui));
    }

    fn select(&self, index: usize) {
        {
            let mut st = lock(&self.st);
            if index > st.tabs.len() || index == st.current {
                return;
            }
            st.current = index; // each tab keeps its own drawer
        }
        self.b.with_ui(|ui| {
            self.push(ui);
            ui.invoke_focus_view();
        });
    }

    fn close(&self, index: usize) {
        let id = {
            let mut st = lock(&self.st);
            if index == 0 || index > st.tabs.len() {
                return; // Welcome cannot be closed
            }
            let t = st.tabs.remove(index - 1);
            st.current = index_after_close(st.current, index, st.tabs.len());
            t.id
        };
        gb::remove(id);
        self.b.with_ui(|ui| self.push(ui));
    }

    // ── view / layout ──────────────────────────────────────────────────────────────────────────

    fn set_view(self: &Arc<Self>, id: u64, view: View) {
        {
            let mut st = lock(&self.st);
            let Some(t) = st.tab(id) else { return };
            if t.view == view {
                return;
            }
            t.view = view;
        }
        self.save_layout(id);
        self.b.with_ui(|ui| {
            self.push(ui);
            ui.invoke_focus_view();
        });
    }

    fn set_depth(&self, depth: Option<usize>) {
        let ids: Vec<u64> = {
            let mut st = lock(&self.st);
            if st.depth == depth {
                return;
            }
            st.depth = depth;
            st.tabs.iter().map(|t| t.id).collect()
        };
        self.prefs.set(DEPTH_KEY, &depth_value(depth));
        for id in ids {
            gb::set_depth(id, depth);
        }
    }

    /// Writes the tab's layout to prefs (0.6.0 format + `order`, ruling 16).
    fn save_layout(&self, id: u64) {
        let Some(grid) = gb::table_layout(id) else { return };
        let widths = gb::take_width_changes(id);
        let (ns, layout) = {
            let mut st = lock(&self.st);
            let Some(t) = st.tab(id) else { return };
            t.saved.hidden = grid.hidden;
            t.saved.pinned = grid.pinned;
            t.saved.order = grid.order;
            t.saved.widths.extend(widths.into_iter().map(|(k, v)| (k, f64::from(v))));
            t.saved.sort = t.sort.clone();
            t.saved.mode = t.view.mode().to_string();
            t.drafts.sort = tb::sort_text(&t.sort);
            t.drafts.projection = tb::projection_text(&t.saved.hidden);
            (t.ns(), t.saved.clone())
        };
        let next = save_layout(self.prefs.get(LAYOUT_KEY).as_deref(), &ns, &layout);
        self.prefs.set(LAYOUT_KEY, &next);
    }

    fn set_sort(self: &Arc<Self>, id: u64, keys: Vec<SortKey>) {
        {
            let mut st = lock(&self.st);
            let Some(t) = st.tab(id) else { return };
            t.sort = keys.clone();
            t.page = 1;
            t.loaded = None;
        }
        gb::set_sort_indicators(id, keys);
        self.save_layout(id);
        self.load(id, true);
    }

    // ── grid actions ───────────────────────────────────────────────────────────────────────────

    pub(crate) fn grid_action(self: &Arc<Self>, id: u64, view: View, a: GridAction) {
        match a {
            GridAction::Sort(keys) => {
                {
                    let mut st = lock(&self.st);
                    let Some(t) = st.tab(id) else { return };
                    t.sort = keys;
                    t.page = 1;
                    t.loaded = None;
                }
                self.save_layout(id);
                self.load(id, true);
            }
            GridAction::LayoutChanged => self.save_layout(id),
            GridAction::Copy(text) => self.copy(text),
            GridAction::NextPage | GridAction::PrevPage => {
                let page = lock(&self.st).tab(id).map(|t| t.page).unwrap_or(1);
                let delta = if a == GridAction::NextPage { 1.0 } else { -1.0 };
                self.go_to_page(id, page as f64 + delta);
            }
            GridAction::ContextMenu { row, path, x, y } => self.open_row_menu(id, view, row, path, x, y),
            GridAction::HeaderMenu { path, x, y } => self.open_header_menu(id, path, x, y),
            GridAction::EditCell { row, path } => self.begin_edit(id, row, &path),
            GridAction::OpenDocument { row } => self.open_peek(id, row, false),
            GridAction::Peek { row, edit } => self.open_peek(id, row, edit),
            GridAction::SelectionChanged => self.peek_follow_selection(id, view),
            GridAction::DeleteSelected => self.begin_delete(id, view),
            GridAction::FollowRef { row, path, x, y } => self.follow_ref(id, row, &path, x, y),
            GridAction::FocusSearch => self.focus_search(),
            GridAction::NewDocument => self.new_document(id),
            GridAction::DuplicateSelected => {
                if let Some(&row) = gb::target_docs(id, view).first() {
                    self.duplicate_document(id, row);
                }
            }
            _ => {}
        }
    }

    fn status(&self, m: Msg) {
        self.b.with_ui(|ui| ui.set_status(m));
    }

    /// Mod+F / "/" (0.6.0 `grid.focusFilter` → `focusSearch`): the quick search box takes focus.
    pub(crate) fn focus_search(&self) {
        self.b.with_ui(|ui| {
            let g = ui.global::<CollUi>();
            g.set_search_focus_seq(g.get_search_focus_seq().wrapping_add(1));
        });
    }

    // ── undo, push ──────────────────────────────────────────────────────────────────────────────

    fn undo_key(self: &Arc<Self>, e: &lumio_grid::types::EventData) -> bool {
        if !is_undo_key(e) {
            return false;
        }
        self.undo_last();
        true
    }

    /// Undoes the newest write of the app-wide stack (0.6.0 `undo.undoLast`, Ctrl+Z).
    fn undo_last(&self) {
        if let Some(u) = undo::get() {
            u.undo_last();
        }
    }

    fn tab_target(&self, id: u64) -> Option<(String, String, String)> {
        lock(&self.st).tab(id).map(|t| (t.session.clone(), t.db.clone(), t.coll.clone()))
    }

    /// Pushes the tab strip and the current tab's state to the window. UI thread only.
    fn push(&self, ui: &AppWindow) {
        gb::set_row_height(row_height(ui.global::<Theme>().get_font_size()));
        let st = lock(&self.st);
        let mut items = vec![TabItem { title: SharedString::new(), closable: false, ..Default::default() } /* Welcome, titled in tab_bar.slint */];
        items.extend(st.tabs.iter().map(|t| TabItem {
            title: format!("{}.{}", t.db, t.coll).into(),
            closable: true,
            color: t.color.unwrap_or_default(),
            has_color: t.color.is_some(),
        }));
        ui.set_tabs(ModelRc::new(VecModel::from(items)));
        ui.set_current_tab(st.current as i32);

        let g = ui.global::<CollUi>();
        let Some(t) = st.current_tab() else {
            g.set_busy(false);
            drop(st);
            gb::show(ui, None, View::Table);
            return;
        };
        let clamp = |n: usize| n.min(i32::MAX as usize) as i32;
        g.set_view(t.view.as_i32());
        g.set_busy(t.loading);
        g.set_page(clamp(t.page));
        g.set_page_count(clamp(t.page_count()));
        g.set_total(clamp(t.total));
        g.set_page_size(clamp(t.page_size));
        g.set_all_shown(t.all_shown);
        g.set_query_time(t.last_ms.map(|ms| lumio_domain::timing::format_duration(ms as f64)).unwrap_or_default().into());
        g.set_deep_page(t.last_skip > DEEP_SKIP_HINT_THRESHOLD);
        g.set_filter_text(t.drafts.filter.as_str().into());
        g.set_sort_text(t.drafts.sort.as_str().into());
        g.set_projection_text(t.drafts.projection.as_str().into());
        g.set_search_text(t.drafts.search.as_str().into());
        g.set_search_invalid(!t.drafts.search.is_empty() && compile_search(&t.drafts.search).is_none());
        g.set_toolbar_error(if t.toolbar_error.is_empty() { Msg::default() } else { msg(t.toolbar_error, &[]) });
        g.set_pending_count(clamp(t.pending.len()));
        g.set_undo_available(undo::get().is_some_and(|u| !u.is_empty()));
        g.set_first_loading(t.loading && !t.loaded_once);
        g.set_loading_seconds(t.load_started.map_or(0, |s| s.elapsed().as_secs().min(i32::MAX as u64) as i32));
        let (id, view, session) = (t.id, t.view, t.session.clone());
        let (pinned, width) = (st.peek_pinned, st.peek_width);
        drop(st);
        self.push_chips(ui, id);
        self.push_columns(ui, id);
        let selection = gb::selected_count(id, view);
        let linked = self.links.get().is_some();
        let read_only = self.session_read_only(&session);
        if let Some(t) = lock(&self.st).tab(id) {
            t.peek.read_only = read_only;
            g.set_peek(t.peek.data(pinned, width, selection, linked));
            g.set_peek_open(t.peek.open);
            g.set_peek_text(t.peek.json().into());
            g.set_peek_draft(t.peek.draft_text.as_str().into());
        }
        gb::show(ui, Some(id), view);
    }
}

/// Once a second, while the shown tab waits for its first page, the placeholder's "still loading
/// after Ns" (0.6.0 LoadingState: after 3 s). UI thread (the timer lives in a thread-local).
fn start_loading_timer(tabs: &Arc<CollectionTabs>) {
    thread_local! {
        static TIMER: slint::Timer = slint::Timer::default();
    }
    let me = Arc::downgrade(tabs);
    TIMER.with(|t| {
        t.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(1), move || {
            let Some(me) = me.upgrade() else { return };
            let secs = {
                let st = lock(&me.st);
                st.current_tab().filter(|t| t.loading && !t.loaded_once).and_then(|t| t.load_started).map(|s| s.elapsed().as_secs())
            };
            if let (Some(s), Some(ui)) = (secs, me.b.ui.upgrade()) {
                ui.global::<CollUi>().set_loading_seconds(s.min(i32::MAX as u64) as i32);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_a_tab_left_of_the_current_shifts_the_current_index() {
        assert_eq!(index_after_close(3, 1, 2), 2);
    }

    #[test]
    fn closing_a_tab_right_of_the_current_keeps_it() {
        assert_eq!(index_after_close(1, 2, 1), 1);
        assert_eq!(index_after_close(0, 1, 0), 0);
    }

    #[test]
    fn closing_the_current_tab_shows_the_right_then_left_neighbour_then_welcome() {
        assert_eq!(index_after_close(2, 2, 3), 2); // right neighbour moved into its place
        assert_eq!(index_after_close(3, 3, 2), 2); // was last: left neighbour
        assert_eq!(index_after_close(1, 1, 0), 0); // none left: Welcome
    }

    #[test]
    fn grid_depth_pref_reads_like_0_6_0() {
        assert_eq!(parse_depth(Some("all")), None);
        assert_eq!(parse_depth(Some("3")), Some(3));
        assert_eq!(parse_depth(Some("2.7")), Some(2));
        assert_eq!(parse_depth(Some("0")), Some(1));
        assert_eq!(parse_depth(Some("x")), Some(1));
        assert_eq!(parse_depth(None), Some(1));
        assert_eq!(depth_value(None), "all");
        assert_eq!(depth_value(Some(4)), "4");
    }

    #[test]
    fn ctrl_z_without_shift_is_undo() {
        let key = |t: &str, mods: i32, kind: i32| (0, 0.0, kind, mods, 0, SharedString::from(t), 0.0, 0.0, 0.0);
        assert!(is_undo_key(&key("z", 1, 9)));
        assert!(is_undo_key(&key("Z", 8, 9)), "Cmd+Z on macOS");
        assert!(!is_undo_key(&key("z", 3, 9)), "Ctrl+Shift+Z");
        assert!(!is_undo_key(&key("z", 0, 9)), "plain z");
        assert!(!is_undo_key(&key("y", 1, 9)));
        assert!(!is_undo_key(&key("z", 1, 0)), "not a key event");
    }

    #[test]
    fn export_columns_under_a_hidden_prefix_start_unticked() {
        let hidden = vec!["address".to_string(), "big".to_string()];
        assert!(!export_column_visible("address", &hidden));
        assert!(!export_column_visible("address.city", &hidden));
        assert!(export_column_visible("addressee", &hidden), "a prefix only counts up to a dot");
        assert!(export_column_visible("name", &hidden));
    }

    #[test]
    fn row_height_follows_the_body_text_size() {
        assert_eq!(row_height(13.0), 24.0);
        assert!(row_height(16.0) > row_height(13.0));
    }
}

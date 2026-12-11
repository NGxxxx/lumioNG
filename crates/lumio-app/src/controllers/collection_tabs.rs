//! The collection Data view (0.6.0 `collectionViews` + `ResultTable`): at most one cached view per
//! session, keyed by session, namespace and version; `Nav::apply` says which one is on screen
//! ([`CollectionTabs::show`]). Switching collection in a session evicts that session's previous view;
//! staged cell edits live per namespace (`views::PendingEdits`) and outlive it. Each view pages through
//! its documents in Table / Tree / JSON (through [`super::grid_bridge`]) with a remembered layout
//! (prefs `lumio.gridLayout.v1`).
//!
//! Plain `Send` state lives here behind a mutex; the grid views are UI-thread objects in `grid_bridge`.
//! Submodules: `paging`, `toolbar` (Run, history, view presets), `chips`, `columns`, `editing`,
//! `menus`, `drawer` (DocPeek + references), `screens` (document screens, Watch), `views` (pure state).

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
use slint::ComponentHandle;

use super::collection_chips::ChipEditor;
use super::collection_edit::EditKind;
use super::collection_query::Loaded;
use super::collection_toolbar as tb;
use super::docs::Docs;
use super::grid_bridge::{self as gb, View};
use super::grid_layout::{layout_ns, load_layout, save_layout, SavedLayout, LAYOUT_KEY};
use super::grid_menu::{menu_heading, menu_row, menu_sub};
use super::peek::{self, PeekState};
use super::server::ServerTabs;
use super::undo;
use crate::bridge::{lock, Bridge};
use crate::controllers::now_ms;
use crate::msg::msg;
use crate::prefs::Prefs;
use crate::{AppWindow, CollUi, Msg, Theme};

mod chips;
mod columns;
mod drawer;
mod editing;
mod menus;
mod paging;
mod screens;
mod toolbar;
mod views;
pub use drawer::RefDeliver;
#[cfg(test)]
pub(crate) use editing::Committed;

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

/// One cached Data view.
struct CollView {
    id: u64,
    session: String,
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
    /// "Show all" is loading: the pager says "all" only once its rows are there.
    all_pending: bool,
    /// Documents read so far by the running Show all.
    progress: u64,
    /// Why the latest load failed (shown above the grid until the next load).
    load_error: Option<String>,
    loaded: Option<Loaded>,
    last_ms: Option<u64>,
    last_skip: usize,
    /// Race guard: a load applies only if no newer load started meanwhile.
    generation: u64,
    loading: bool,
    /// The running page load: aborted when a newer load starts or the view goes, so a dropped
    /// "Show all" stops fetching.
    load_task: Option<tokio::task::AbortHandle>,
}

impl Drop for CollView {
    fn drop(&mut self) {
        if let Some(h) = self.load_task.take() {
            h.abort();
        }
    }
}

impl CollView {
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
    /// The clicked cell's value when the menu opened (the cell filters; the page may change meanwhile).
    cell: Option<serde_json::Value>,
}

#[derive(Default)]
struct State {
    views: Vec<CollView>,
    /// The view on screen (`views` id).
    shown: Option<u64>,
    cache: views::ViewCache,
    pending_filters: views::PendingFilters,
    seeded: views::SeededFilters,
    /// Staged cell edits per namespace (pending edits bar). Undo is app-wide (`controllers/undo.rs`).
    edits: views::PendingEdits,
    depth: Option<usize>,
    menu: Option<MenuCtx>,
    /// The open cell editor (inline or dialog).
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
    row: usize,
    id_json: String,
    path: String,
    original: Option<serde_json::Value>,
    kind: EditKind,
    /// In the cell (else the dialog).
    inline: bool,
    /// Written at once, waiting for the server.
    saving: bool,
}

/// `(environment, colour, collections of the db)` of a session (see `Sessions::session_info`).
type SessionLookup = Box<dyn Fn(&str, &str) -> Option<(String, String, Vec<String>)> + Send + Sync>;

impl State {
    fn tab(&mut self, id: u64) -> Option<&mut CollView> {
        self.views.iter_mut().find(|t| t.id == id)
    }
    fn current_tab(&self) -> Option<&CollView> {
        self.shown.and_then(|id| self.views.iter().find(|t| t.id == id))
    }
    fn pending_of(&self, t: &CollView) -> &[PendingEdit] {
        self.edits.list(&t.session, &t.db, &t.coll)
    }
}

/// What the Data view shows: a namespace of a session at a version (a bump gives a fresh view).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataTarget {
    pub session: String,
    pub db: String,
    pub coll: String,
    pub version: u64,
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

/// Grid row height for the UI size (0.6.0 `DENSITY_ROW_H` comfortable: 28 px at the default 13 px body text).
pub fn row_height(font_size: f32) -> f32 {
    (font_size * 28.0 / 13.0 * super::settings::density_factor()).round()
}

/// Tree view row height for a grid row height (0.6.0 ResultTree: 24 px rows beside the grid's 28).
pub fn tree_row_height(grid_row_h: f32) -> f32 {
    (grid_row_h * 24.0 / 28.0).round()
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
    nav: OnceLock<Weak<super::nav_ctl::Nav>>,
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
            nav: OnceLock::new(),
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
        docs.set_csfle(server.csfle.clone());
        let _ = self.links.set((docs, server));
    }

    pub fn set_nav(&self, nav: Weak<super::nav_ctl::Nav>) {
        let _ = self.nav.set(nav);
    }

    pub(super) fn nav(&self) -> Option<Arc<super::nav_ctl::Nav>> {
        self.nav.get().and_then(Weak::upgrade)
    }

    /// Reloads (with a recount) every cached view of `db.coll` on `session`; an empty `coll` = every view of `db`.
    pub fn reload_ns(self: &Arc<Self>, session: &str, db: &str, coll: &str) {
        let ids: Vec<u64> = lock(&self.st).views.iter().filter(|t| t.session == session && t.db == db && (coll.is_empty() || t.coll == coll)).map(|t| t.id).collect();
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

    /// `(session, db, coll)` of the view on screen (headless tests).
    #[cfg(test)]
    pub(crate) fn shown_target(&self) -> Option<(String, String, String)> {
        lock(&self.st).current_tab().map(|t| (t.session.clone(), t.db.clone(), t.coll.clone()))
    }

    /// The id of the view on screen (headless tests, the debug dev hook).
    #[cfg(any(test, debug_assertions))]
    pub(crate) fn shown_id(&self) -> Option<u64> {
        lock(&self.st).shown
    }

    /// "Open document" on `row` of view `id` (the debug dev hook).
    #[cfg(debug_assertions)]
    pub(crate) fn dev_open_document(&self, id: u64, row: usize) {
        self.open_document(id, row);
    }

    /// 0.6.0 `setPendingFilter`: applied once, when the Data view of the namespace next shows.
    pub fn set_pending_filter(&self, s: &str, db: &str, coll: &str, f: String) {
        lock(&self.st).pending_filters.set(s, db, coll, &f);
    }

    /// Workspace restore: typed into the namespace's filter box when its view is created, never applied.
    pub fn seed_filter_text(&self, s: &str, db: &str, coll: &str, t: String) {
        lock(&self.st).seeded.set(s, db, coll, &t);
    }

    /// The typed filter of the namespace's cached view, else its seed ("" when none).
    pub fn peek_filter_text(&self, s: &str, db: &str, coll: &str) -> String {
        let st = lock(&self.st);
        match st.views.iter().find(|t| t.session == s && t.db == db && t.coll == coll) {
            Some(t) => t.drafts.filter.clone(),
            None => st.seeded.get(s, db, coll).unwrap_or_default().to_string(),
        }
    }

    /// Staged cell edits not committed yet, over every namespace (quit confirmation).
    pub fn pending_count(&self) -> usize {
        lock(&self.st).edits.count()
    }

    /// Staged cell edits of `session` (disconnect confirmation).
    pub fn pending_count_of(&self, session: &str) -> usize {
        lock(&self.st).edits.count_of(session)
    }

    /// Runs a File / View command on the shown view: "refresh" | "new_doc" | "import" | "export" |
    /// "undo" | "reset_layout".
    /// "undo" is the app-wide stack's newest entry, not tied to the current tab.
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
            _ => {}
        });
    }

    fn session_info(&self, session: &str, db: &str) -> Option<(String, String, Vec<String>)> {
        self.lookup.get().and_then(|f| f(session, db))
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<CollUi>();
        // Ctrl+Z undoes the newest write (the grids leave it unhandled).
        let me = self.clone();
        g.on_table_event(move |e| gb::route(View::Table, e.clone()) || me.undo_key(&e) || me.escape_key(&e));
        let me = self.clone();
        g.on_tree_event(move |e| gb::route(View::Tree, e.clone()) || me.undo_key(&e) || me.escape_key(&e));
        let me = self.clone();
        g.on_json_event(move |e| gb::route(View::Json, e.clone()) || me.undo_key(&e) || me.escape_key(&e));
        if let Some(u) = undo::get() {
            u.wire(ui);
        }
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
        on_tab!(on_cancel_load, |me, id| me.cancel_load(id));
        super::grid_menu::wire(ui);
        on!(on_menu_action, |me, a| {
            if !super::grid_menu::dispatch(a.as_str()) {
                me.menu_action(a.as_str());
            }
        });
        on!(on_menu_closed, |me| {
            super::grid_menu::closed();
            lock(&me.st).menu = None;
        });
        on_tab!(on_draft_changed, |me, id, kind, text| me.draft_changed(id, kind.as_str(), text.to_string()));
        on_tab!(on_run, |me, id| me.run(id));
        on_tab!(on_remove_chip, |me, id, i| me.remove_chip(id, i.max(0) as usize));
        on_tab!(on_open_history, |me, id, x, y| me.open_history(id, x, y));
        on_tab!(on_views_open, |me, id| me.push_views(id));
        on_tab!(on_view_apply, |me, id, i| me.apply_view(id, i.max(0) as usize));
        on_tab!(on_view_delete, |me, id, i| me.delete_view(id, i.max(0) as usize));
        // The query results reuse the edit dialog with their own handler.
        on!(on_edit_commit, |me, t| {
            if !super::grid_menu::dispatch_edit(t.as_str()) {
                me.edit_commit(t.as_str());
            }
        });
        g.on_edit_blur_save(|| super::grid_menu::answer_blur(true));
        g.on_edit_blur_discard(|| super::grid_menu::answer_blur(false));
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
        LOADING_OWNER.with(|o| *o.borrow_mut() = Arc::downgrade(self));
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

    /// Shows the Data view of `t` (`None`: the Data view is not on screen; cached views stay). A new
    /// view loads its first page; switching collection in a session evicts its previous view.
    pub fn show(self: &Arc<Self>, t: Option<DataTarget>) {
        let Some(t) = t else {
            let changed = lock(&self.st).shown.take().is_some();
            if changed {
                self.b.with_ui(|ui| self.push(ui));
            }
            return;
        };
        let (id, created, evicted, pending_filter, focus, edit_gone) = {
            let mut st = lock(&self.st);
            let (id, created, evicted) = st.cache.get_or_create(&t.session, &t.db, &t.coll, t.version);
            st.views.retain(|v| !evicted.contains(&v.id));
            if st.menu.as_ref().is_some_and(|m| evicted.contains(&m.tab)) {
                st.menu = None;
            }
            // An open cell editor of the evicted view is cancelled, nothing is written.
            let edit_gone = st.edit.as_ref().is_some_and(|e| evicted.contains(&e.tab));
            if edit_gone {
                st.edit = None;
            }
            // The grid takes focus only when it is new on screen (not on every navigation event).
            let focus = created || st.shown != Some(id);
            if created {
                let ns = layout_ns(&t.session, &t.db, &t.coll);
                let saved = load_layout(self.prefs.get(LAYOUT_KEY).as_deref(), &ns).unwrap_or_default();
                let seeded = st.seeded.take(&t.session, &t.db, &t.coll).unwrap_or_default();
                st.views.push(CollView {
                    id,
                    session: t.session.clone(),
                    db: t.db.clone(),
                    coll: t.coll.clone(),
                    view: View::from_mode(&saved.mode),
                    sort: saved.sort.clone(),
                    drafts: Drafts {
                        filter: seeded,
                        sort: tb::sort_text(&saved.sort),
                        projection: tb::projection_text(&saved.hidden),
                        ..Drafts::default()
                    },
                    saved,
                    toolbar_error: "",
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
                    all_pending: false,
                    progress: 0,
                    load_error: None,
                    loaded: None,
                    last_ms: None,
                    last_skip: 0,
                    generation: 0,
                    loading: false,
                    load_task: None,
                });
            }
            st.shown = Some(id);
            let pending_filter = st.pending_filters.take(&t.session, &t.db, &t.coll);
            (id, created, evicted, pending_filter, focus, edit_gone)
        };
        if edit_gone {
            self.b.with_ui(close_edit_dialogs);
        }
        for old in evicted {
            gb::end_inline_edit(old);
            gb::remove(old);
        }
        if created {
            let (saved, sort, pending) = {
                let mut st = lock(&self.st);
                let pending = st.edits.list(&t.session, &t.db, &t.coll).to_vec();
                st.tab(id).map(|v| (v.saved.clone(), v.sort.clone(), pending)).unwrap_or_default()
            };
            self.create_views(id, &saved, sort);
            gb::set_pending(id, &pending);
        }
        self.b.with_ui(|ui| {
            self.push(ui);
            if focus {
                ui.invoke_focus_view();
            }
        });
        // The Views dropdown and its count follow the namespace on screen (presets are in memory).
        if focus {
            self.push_views(id);
        }
        match pending_filter {
            // A pending filter is typed and applied (a new view starts filtered).
            Some(f) => {
                if let Some(v) = lock(&self.st).tab(id) {
                    v.drafts.filter = f;
                }
                self.run(id);
                if created {
                    self.load_indexed(id);
                }
            }
            None if created => {
                self.load(id, true);
                self.load_indexed(id);
            }
            None => {}
        }
    }

    /// The session closed: its cached view and staged edits go.
    pub fn evict_session(&self, s: &str) {
        let (removed, edit_gone) = {
            let mut st = lock(&self.st);
            let removed = st.cache.dispose_session(s);
            st.views.retain(|v| !removed.contains(&v.id));
            st.edits.drop_session(s);
            if st.shown.is_some_and(|id| removed.contains(&id)) {
                st.shown = None;
            }
            let edit_gone = st.edit.as_ref().is_some_and(|e| removed.contains(&e.tab));
            if edit_gone {
                st.edit = None;
            }
            (removed, edit_gone)
        };
        if edit_gone {
            self.b.with_ui(close_edit_dialogs);
        }
        for id in removed {
            gb::remove(id);
        }
        self.b.with_ui(|ui| self.push(ui));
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
            st.views.iter().map(|t| t.id).collect()
        };
        self.prefs.set(DEPTH_KEY, &depth_value(depth));
        for id in ids {
            gb::set_depth(id, depth);
        }
    }

    /// Writes the tab's layout to prefs (0.6.0 format + `order`).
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
            GridAction::CommitEdit { row, path, text, advance } => self.inline_commit(id, row, &path, &text, advance),
            GridAction::CancelEdit => self.inline_cancelled(id),
            GridAction::EditBlurred { row, path, text } => self.inline_blurred(id, row, path, text),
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

    /// Pushes the shown view's state to the window. UI thread only.
    fn push(&self, ui: &AppWindow) {
        gb::set_row_height(row_height(ui.global::<Theme>().get_font_size()));
        let st = lock(&self.st);
        let g = ui.global::<CollUi>();
        let Some(t) = st.current_tab() else {
            g.set_busy(false);
            g.set_loading_all(false);
            drop(st);
            sync_loading_timer(false);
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
        g.set_loading_all(t.all_pending);
        g.set_load_done(clamp(t.progress as usize));
        g.set_load_error(t.load_error.as_deref().map_or_else(Msg::default, |e| msg("app_query_failed", &[e])));
        g.set_query_time(t.last_ms.map(|ms| lumio_domain::timing::format_duration(ms as f64)).unwrap_or_default().into());
        g.set_deep_page(t.last_skip > DEEP_SKIP_HINT_THRESHOLD);
        g.set_filter_text(t.drafts.filter.as_str().into());
        g.set_sort_text(t.drafts.sort.as_str().into());
        g.set_projection_text(t.drafts.projection.as_str().into());
        g.set_search_text(t.drafts.search.as_str().into());
        g.set_search_invalid(!t.drafts.search.is_empty() && compile_search(&t.drafts.search).is_none());
        g.set_toolbar_error(if t.toolbar_error.is_empty() { Msg::default() } else { msg(t.toolbar_error, &[]) });
        g.set_pending_count(clamp(st.pending_of(t).len()));
        g.set_undo_available(undo::get().is_some_and(|u| !u.is_empty()));
        g.set_first_loading(t.loading && !t.loaded_once);
        g.set_loading_seconds(t.load_started.map_or(0, |s| s.elapsed().as_secs().min(i32::MAX as u64) as i32));
        sync_loading_timer(loading_timer_needed(true, t.loading, t.loaded_once));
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
            g.set_peek_draft(t.peek.draft_text.as_str().into());
        }
        gb::show(ui, Some(id), view);
    }
}

/// The edit dialog / blur question of a cancelled editor go away (0.6.0 cleared `editing` on navigation).
fn close_edit_dialogs(ui: &AppWindow) {
    let g = ui.global::<CollUi>();
    g.set_edit_open(false);
    g.set_edit_blur_pending(false);
    g.set_edit_error(Msg::default());
    super::grid_menu::forget_blur();
}

/// Whether the 1 s "still loading" timer has work: the shown view waits for its first page.
fn loading_timer_needed(shown: bool, loading: bool, loaded_once: bool) -> bool {
    shown && loading && !loaded_once
}

thread_local! {
    static LOADING_TIMER: slint::Timer = slint::Timer::default();
    static LOADING_OWNER: std::cell::RefCell<std::sync::Weak<CollectionTabs>> = const { std::cell::RefCell::new(std::sync::Weak::new()) };
}

/// Once a second, while the shown tab waits for its first page, the placeholder's "still loading
/// after Ns" (0.6.0 LoadingState: after 3 s). Started / stopped by `push`. UI thread.
fn sync_loading_timer(needed: bool) {
    LOADING_TIMER.with(|t| {
        if !needed {
            t.stop();
        } else if !t.running() {
            t.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(1), || {
                let Some(me) = LOADING_OWNER.with(|o| o.borrow().upgrade()) else { return };
                let secs = {
                    let st = lock(&me.st);
                    st.current_tab().filter(|t| t.loading && !t.loaded_once).and_then(|t| t.load_started).map(|s| s.elapsed().as_secs())
                };
                if let (Some(s), Some(ui)) = (secs, me.b.ui.upgrade()) {
                    ui.global::<CollUi>().set_loading_seconds(s.min(i32::MAX as u64) as i32);
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::SharedString;

    #[test]
    fn loading_timer_runs_only_while_the_first_page_loads() {
        assert!(loading_timer_needed(true, true, false));
        assert!(!loading_timer_needed(true, true, true), "later pages show no placeholder");
        assert!(!loading_timer_needed(true, false, false), "load failed or not started");
        assert!(!loading_timer_needed(false, true, false), "hidden view");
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
        assert_eq!(row_height(13.0), 28.0);
        assert_eq!(tree_row_height(row_height(13.0)), 24.0);
        assert!(row_height(16.0) > row_height(13.0));
    }
}

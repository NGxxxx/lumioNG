//! Navigation state ported from 0.6.0 (`navigation.svelte.ts`, `sessionManager.svelte.ts`, `TabBar`,
//! `AppShell`, `appContext`): per-session tree selection plus one destination tab and the work tabs.
//! Plain data, no Slint, no Bridge.

use std::collections::HashMap;

use lumio_domain::queryseq::next_query_seq;
use lumio_domain::toolbar_layout::ViewKey;

use crate::msg::{msg, raw};
use crate::Msg;

/// Which page the (single, non-closable) destination tab shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Host,
    Database,
    Collection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectionView {
    Data,
    Schema,
    Indexes,
    Info,
}

impl CollectionView {
    pub fn key(self) -> &'static str {
        match self {
            Self::Data => "data",
            Self::Schema => "schema",
            Self::Indexes => "indexes",
            Self::Info => "info",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "data" => Self::Data,
            "schema" => Self::Schema,
            "indexes" => Self::Indexes,
            "info" => Self::Info,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostSection {
    Info,
    CurrentOps,
    Topology,
    Users,
    Roles,
}

impl HostSection {
    pub fn key(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::CurrentOps => "currentOps",
            Self::Topology => "topology",
            Self::Users => "users",
            Self::Roles => "roles",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "info" => Self::Info,
            "currentOps" => Self::CurrentOps,
            "topology" => Self::Topology,
            "users" => Self::Users,
            "roles" => Self::Roles,
            _ => return None,
        })
    }
}

#[allow(dead_code)] // read once the sidebar / palette use the selection depth
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    None,
    Db,
    Coll,
}

/// Per-session tree selection and which destination page / view is shown.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionNav {
    sel_db: Option<String>,
    sel_coll: Option<String>,
    connected: bool,
    /// Explicit host choice; otherwise the page follows the selection depth.
    host_chosen: bool,
    collection_view: CollectionView,
    host_section: HostSection,
    versions: HashMap<String, u64>,
}

impl Default for SessionNav {
    fn default() -> Self {
        Self::new()
    }
}

fn ns_key(db: &str, coll: &str) -> String {
    format!("{db}.{coll}")
}

impl SessionNav {
    pub fn new() -> Self {
        Self {
            sel_db: None,
            sel_coll: None,
            connected: false,
            host_chosen: true,
            collection_view: CollectionView::Data,
            host_section: HostSection::Info,
            versions: HashMap::new(),
        }
    }

    pub fn selection(&self) -> Option<(&str, Option<&str>)> {
        self.sel_db.as_deref().map(|db| (db, self.sel_coll.as_deref()))
    }

    #[allow(dead_code)]
    pub fn level(&self) -> Level {
        if self.sel_coll.is_some() {
            Level::Coll
        } else if self.sel_db.is_some() {
            Level::Db
        } else {
            Level::None
        }
    }

    pub fn page(&self) -> Option<Page> {
        if !self.connected {
            None
        } else if self.host_chosen || self.sel_db.is_none() {
            Some(Page::Host)
        } else if self.sel_coll.is_some() {
            Some(Page::Collection)
        } else {
            Some(Page::Database)
        }
    }

    pub fn collection_view(&self) -> CollectionView {
        self.collection_view
    }

    pub fn host_section(&self) -> HostSection {
        self.host_section
    }

    pub fn select_host(&mut self) {
        self.host_chosen = true;
    }

    pub fn select_database(&mut self, db: &str) {
        self.sel_db = Some(db.into());
        self.sel_coll = None;
        self.host_chosen = false;
    }

    pub fn select_collection(&mut self, db: &str, coll: &str) {
        self.sel_db = Some(db.into());
        self.sel_coll = Some(coll.into());
        self.host_chosen = false;
        self.collection_view = CollectionView::Data;
    }

    /// Also shows the collection page (e.g. Mod+4 from the host overview).
    pub fn set_collection_view(&mut self, v: CollectionView) {
        self.collection_view = v;
        if self.sel_coll.is_some() {
            self.host_chosen = false;
        }
    }

    pub fn set_host_section(&mut self, s: HostSection) {
        self.host_section = s;
    }

    pub fn set_connected(&mut self, v: bool) {
        self.connected = v;
        self.host_chosen = true;
        if !v {
            self.sel_db = None;
            self.sel_coll = None;
        }
    }

    pub fn clear_collection(&mut self) {
        self.sel_coll = None;
    }

    pub fn clear_selection(&mut self) {
        self.sel_db = None;
        self.sel_coll = None;
        self.host_chosen = true;
    }

    pub fn set_sel_coll(&mut self, coll: Option<String>) {
        self.sel_coll = coll;
    }

    pub fn collection_version(&self, db: &str, coll: &str) -> u64 {
        self.versions.get(&ns_key(db, coll)).copied().unwrap_or(0)
    }

    pub fn bump_collection(&mut self, db: &str, coll: &str) {
        *self.versions.entry(ns_key(db, coll)).or_insert(0) += 1;
    }
}

pub type WorkId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocMode {
    Insert,
    Edit,
}

#[derive(Debug, Clone, PartialEq)]
pub enum WorkKind {
    Query { seq: u32, saved_id: Option<u32> },
    Document { db: String, coll: String, mode: DocMode, id_text: Option<String> },
    /// A collection, a database (`coll` None), the whole deployment (both None) or one document (`id_text`).
    Watch { db: Option<String>, coll: Option<String>, id_text: Option<String> },
    Compare { db: String, coll: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkTab {
    pub id: WorkId,
    pub session: String,
    pub kind: WorkKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    Destination,
    Work(WorkId),
}

#[derive(Default, Clone)]
pub struct NavState {
    order: Vec<String>,
    navs: HashMap<String, SessionNav>,
    active: Option<String>,
    work: Vec<WorkTab>,
    zone: Option<Zone>,
    next_id: WorkId,
}

impl NavState {
    /// `focusOrOpen` on a new session.
    pub fn add_session(&mut self, id: &str) {
        if !self.navs.contains_key(id) {
            self.navs.insert(id.into(), SessionNav::new());
            self.order.push(id.into());
        }
        self.active = Some(id.into());
    }

    /// `focusOrOpen` on an open session.
    pub fn focus_existing(&mut self, id: &str) {
        if self.navs.contains_key(id) {
            self.active = Some(id.into());
        }
    }

    pub fn connected(&mut self, id: &str) {
        if let Some(n) = self.navs.get_mut(id) {
            n.set_connected(true);
        }
        if self.active.as_deref() == Some(id) && !matches!(self.zone, Some(Zone::Work(_))) {
            self.zone = Some(Zone::Destination);
        }
    }

    /// Focusing another session re-binds the shown Query tab (only) to follow it.
    pub fn focus_session(&mut self, id: &str) {
        if !self.navs.contains_key(id) {
            return;
        }
        self.active = Some(id.into());
        if let Some(Zone::Work(w)) = self.zone {
            if let Some(t) = self.work.iter_mut().find(|t| t.id == w) {
                if matches!(t.kind, WorkKind::Query { .. }) && t.session != id {
                    t.session = id.into();
                }
            }
        }
    }

    /// Removes the session and its tabs (returned for disposal).
    pub fn close_session(&mut self, id: &str) -> Vec<WorkTab> {
        let shown_idx = match self.zone {
            Some(Zone::Work(w)) => self.work.iter().position(|t| t.id == w),
            _ => None,
        };
        let shown_removed = shown_idx.is_some_and(|i| self.work[i].session == id);
        // The first surviving tab at or left of the shown tab's old position.
        let neighbour = shown_idx.filter(|_| shown_removed).and_then(|i| self.work[..=i].iter().rev().find(|t| t.session != id).map(|t| t.id));
        let (removed, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.work).into_iter().partition(|t| t.session == id);
        self.work = kept;
        self.navs.remove(id);
        self.order.retain(|s| s != id);
        if self.active.as_deref() == Some(id) {
            self.active = self.order.last().cloned();
        }
        if self.active.is_none() {
            self.zone = None;
        } else if shown_removed {
            self.zone = Some(neighbour.map_or(Zone::Destination, Zone::Work));
            if let Some(nid) = neighbour {
                self.active = self.work.iter().find(|t| t.id == nid).map(|t| t.session.clone());
            }
        }
        removed
    }

    fn alloc(&mut self) -> WorkId {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn known(&self, session: Option<&str>) -> Option<String> {
        let sid = session.or(self.active.as_deref())?;
        self.navs.contains_key(sid).then(|| sid.to_string())
    }

    fn push_work(&mut self, session: String, kind: WorkKind) -> WorkId {
        let id = self.alloc();
        self.work.push(WorkTab { id, session, kind });
        self.zone = Some(Zone::Work(id));
        id
    }

    pub fn open_query(&mut self, session: Option<&str>, saved_id: Option<u32>) -> Option<WorkId> {
        let sid = self.known(session)?;
        let used: Vec<u32> = self
            .work
            .iter()
            .filter_map(|t| match t.kind {
                WorkKind::Query { seq, .. } => Some(seq),
                _ => None,
            })
            .collect();
        let seq = next_query_seq(&used);
        self.active = Some(sid.clone());
        Some(self.push_work(sid, WorkKind::Query { seq, saved_id }))
    }

    pub fn associate_query(&mut self, id: WorkId, saved_id: u32) {
        if let Some(WorkTab { kind: WorkKind::Query { saved_id: s, .. }, .. }) = self.work.iter_mut().find(|t| t.id == id) {
            *s = Some(saved_id);
        }
    }

    /// `(id, created)`; an Edit of an already open document focuses that tab.
    pub fn open_document(&mut self, session: Option<&str>, db: &str, coll: &str, mode: DocMode, id_text: Option<String>) -> Option<(WorkId, bool)> {
        let sid = self.known(session)?;
        self.active = Some(sid.clone());
        if mode == DocMode::Edit {
            let dup = self.work.iter().find(|t| {
                t.session == sid
                    && matches!(&t.kind, WorkKind::Document { db: d, coll: c, mode: DocMode::Edit, id_text: i }
                        if d == db && c == coll && *i == id_text)
            });
            if let Some(t) = dup {
                let id = t.id;
                self.zone = Some(Zone::Work(id));
                return Some((id, false));
            }
        }
        let kind = WorkKind::Document { db: db.into(), coll: coll.into(), mode, id_text };
        Some((self.push_work(sid, kind), true))
    }

    /// `(id, created)`; the same target on the same session is focused, not duplicated.
    pub fn open_watch(&mut self, session: Option<&str>, db: Option<String>, coll: Option<String>, id_text: Option<String>) -> Option<(WorkId, bool)> {
        let sid = self.known(session)?;
        self.active = Some(sid.clone());
        let dup = self.work.iter().find(|t| {
            t.session == sid && matches!(&t.kind, WorkKind::Watch { db: d, coll: c, id_text: i } if *d == db && *c == coll && *i == id_text)
        });
        if let Some(t) = dup {
            let id = t.id;
            self.zone = Some(Zone::Work(id));
            return Some((id, false));
        }
        Some((self.push_work(sid, WorkKind::Watch { db, coll, id_text }), true))
    }

    pub fn open_compare(&mut self, session: Option<&str>, db: &str, coll: &str) -> Option<WorkId> {
        let sid = self.known(session)?;
        self.active = Some(sid.clone());
        Some(self.push_work(sid, WorkKind::Compare { db: db.into(), coll: coll.into() }))
    }

    pub fn activate_work(&mut self, id: WorkId) {
        if let Some(t) = self.work.iter().find(|t| t.id == id) {
            self.active = Some(t.session.clone());
            self.zone = Some(Zone::Work(id));
        }
    }

    /// Closing the shown tab shows its left neighbour, else the right one, else the destination.
    pub fn close_work(&mut self, id: WorkId) -> Option<WorkTab> {
        let idx = self.work.iter().position(|t| t.id == id)?;
        let was_shown = self.zone == Some(Zone::Work(id));
        let tab = self.work.remove(idx);
        if was_shown {
            let neighbour = idx.checked_sub(1).and_then(|i| self.work.get(i)).or_else(|| self.work.get(idx));
            match neighbour {
                Some(n) => {
                    self.active = Some(n.session.clone());
                    self.zone = Some(Zone::Work(n.id));
                }
                None => self.zone = self.active.as_ref().map(|_| Zone::Destination),
            }
        }
        Some(tab)
    }

    pub fn show_destination(&mut self) {
        self.zone = Some(Zone::Destination);
    }

    /// Go to > Next/Previous tab: cycles the work tabs, wrapping.
    pub fn cycle_work(&mut self, dir: i32) {
        let n = self.work.len() as i32;
        if n == 0 {
            return;
        }
        let cur = match self.zone {
            Some(Zone::Work(w)) => self.work.iter().position(|t| t.id == w).map(|i| i as i32),
            _ => None,
        };
        let next = cur.map_or(0, |i| (i + dir).rem_euclid(n));
        self.activate_work(self.work[next as usize].id);
    }

    fn close_matching(&mut self, session: &str, pred: impl Fn(&WorkKind) -> bool) -> Vec<WorkTab> {
        let ids: Vec<WorkId> = self.work.iter().filter(|t| t.session == session && pred(&t.kind)).map(|t| t.id).collect();
        ids.into_iter().filter_map(|id| self.close_work(id)).collect()
    }

    fn show_if_on_screen(&mut self, session: &str) {
        if self.active.as_deref() == Some(session) && !matches!(self.zone, Some(Zone::Work(_))) {
            self.zone = Some(Zone::Destination);
        }
    }

    pub fn close_for_collection(&mut self, session: &str, db: &str, coll: &str) -> Vec<WorkTab> {
        let closed = self.close_matching(session, |k| matches!(k, WorkKind::Document { db: d, coll: c, .. } if d == db && c == coll));
        if let Some(n) = self.navs.get_mut(session) {
            if n.selection() == Some((db, Some(coll))) {
                n.clear_collection();
                self.show_if_on_screen(session);
            }
        }
        closed
    }

    pub fn close_for_database(&mut self, session: &str, db: &str) -> Vec<WorkTab> {
        let closed = self.close_matching(session, |k| matches!(k, WorkKind::Document { db: d, .. } if d == db));
        if let Some(n) = self.navs.get_mut(session) {
            if n.selection().is_some_and(|(d, _)| d == db) {
                n.clear_selection();
                self.show_if_on_screen(session);
            }
        }
        closed
    }

    pub fn rename_collection(&mut self, session: &str, db: &str, old: &str, new: &str) {
        let mut affected = false;
        for t in self.work.iter_mut().filter(|t| t.session == session) {
            if let WorkKind::Document { db: d, coll: c, .. } = &mut t.kind {
                if d == db && c == old {
                    *c = new.into();
                    affected = true;
                }
            }
        }
        if let Some(n) = self.navs.get_mut(session) {
            if n.selection() == Some((db, Some(old))) {
                n.set_sel_coll(Some(new.into()));
            }
            if affected {
                n.bump_collection(db, new);
            }
        }
    }

    pub fn nav(&self, s: &str) -> Option<&SessionNav> {
        self.navs.get(s)
    }

    pub fn nav_mut(&mut self, s: &str) -> Option<&mut SessionNav> {
        self.navs.get_mut(s)
    }

    /// Open sessions in opening order.
    pub fn sessions(&self) -> &[String] {
        &self.order
    }

    pub fn active(&self) -> Option<&str> {
        self.active.as_deref()
    }

    pub fn zone(&self) -> Option<Zone> {
        self.zone
    }

    pub fn work(&self) -> &[WorkTab] {
        &self.work
    }

    pub fn shown_work(&self) -> Option<&WorkTab> {
        match self.zone {
            Some(Zone::Work(w)) => self.work.iter().find(|t| t.id == w),
            _ => None,
        }
    }

    pub fn on_destination(&self) -> bool {
        self.zone == Some(Zone::Destination)
    }

    /// The active session's page.
    pub fn page(&self) -> Option<Page> {
        self.active.as_deref().and_then(|a| self.navs.get(a)).and_then(SessionNav::page)
    }

    pub fn data_view_active(&self) -> bool {
        self.on_destination()
            && self.page() == Some(Page::Collection)
            && self.active_nav().is_some_and(|n| n.collection_view() == CollectionView::Data)
    }

    fn active_nav(&self) -> Option<&SessionNav> {
        self.active.as_deref().and_then(|a| self.navs.get(a))
    }

    /// AppShell `viewKey`: which toolbar the shown view uses.
    pub fn view_key(&self) -> Option<ViewKey> {
        if let Some(Zone::Work(_)) = self.zone {
            return self.shown_work().map(|t| match t.kind {
                WorkKind::Query { .. } => ViewKey::Query,
                WorkKind::Watch { .. } => ViewKey::Watch,
                WorkKind::Compare { .. } => ViewKey::Compare,
                WorkKind::Document { .. } => ViewKey::Document,
            });
        }
        if !self.on_destination() {
            return None;
        }
        Some(match self.page()? {
            Page::Host => ViewKey::Host,
            Page::Database => ViewKey::Database,
            Page::Collection => match self.active_nav()?.collection_view() {
                CollectionView::Data => ViewKey::CollectionData,
                CollectionView::Schema => ViewKey::CollectionSchema,
                CollectionView::Indexes => ViewKey::CollectionIndexes,
                CollectionView::Info => ViewKey::CollectionInfo,
            },
        })
    }

    pub fn db_for_session(&self, s: &str) -> Option<String> {
        self.navs.get(s)?.sel_db.clone()
    }
}

/// The destination tab names what it shows: `db.coll`, `db`, or the connection for the host page.
pub fn destination_label(page: Page, sel: Option<(&str, Option<&str>)>, session_label: &str) -> String {
    match (page, sel) {
        (Page::Collection, Some((db, Some(coll)))) => format!("{db}.{coll}"),
        (Page::Database, Some((db, _))) => db.to_string(),
        _ => session_label.to_string(),
    }
}

/// AppShell `toolbarCrumb`.
pub fn crumb(state: &NavState, session_label: &str) -> Vec<String> {
    if matches!(state.zone, Some(Zone::Work(_))) {
        return match state.shown_work().map(|t| &t.kind) {
            Some(WorkKind::Document { db, coll, .. }) => vec![db.clone(), coll.clone()],
            _ => vec![],
        };
    }
    if state.page() == Some(Page::Host) {
        return vec![session_label.to_string()];
    }
    match state.active_nav().and_then(SessionNav::selection) {
        Some((db, coll)) => std::iter::once(db).chain(coll).map(String::from).collect(),
        None => vec![],
    }
}

/// More than 14 chars become the first 12 plus an ellipsis.
pub fn shorten(s: &str) -> String {
    if s.chars().count() > 14 {
        s.chars().take(12).collect::<String>() + "…"
    } else {
        s.to_string()
    }
}

/// TabBar `workTitle`; `saved_name` is the saved query's library name, if it still exists.
pub fn work_title(t: &WorkTab, saved_name: Option<&str>) -> Msg {
    match &t.kind {
        WorkKind::Query { seq, saved_id } => match saved_name.filter(|_| saved_id.is_some()) {
            Some(name) => raw(name),
            None => msg("tab_bar_query_title", &[&seq.to_string()]),
        },
        WorkKind::Compare { coll, .. } => msg("compare_tab_title", &[coll]),
        WorkKind::Watch { db, coll, id_text } => match (id_text, coll, db) {
            (Some(id), coll, _) => msg("tab_bar_watch_title", &[&format!("{} / {}", coll.as_deref().unwrap_or_default(), shorten(id))]),
            (None, Some(target), _) | (None, None, Some(target)) => msg("tab_bar_watch_title", &[target]),
            (None, None, None) => msg("app_tab_watch_deployment", &[]),
        },
        WorkKind::Document { coll, mode: DocMode::Insert, .. } => msg("tab_bar_doc_new", &[coll]),
        WorkKind::Document { coll, id_text, .. } => raw(format!("{coll} / {}", id_text.as_deref().map_or_else(|| "?".to_string(), shorten))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected_nav() -> SessionNav {
        let mut n = SessionNav::new();
        n.set_connected(true);
        n
    }

    fn state(ids: &[&str]) -> NavState {
        let mut n = NavState::default();
        for id in ids {
            n.add_session(id);
            n.connected(id);
        }
        n
    }

    fn ids(n: &NavState) -> Vec<WorkId> {
        n.work().iter().map(|t| t.id).collect()
    }

    fn kind_key(m: &Msg) -> (&str, &str) {
        (m.key.as_str(), m.arg.as_str())
    }

    // --- navigation.test.ts ---

    #[test]
    fn initial_state_is_empty() {
        let n = SessionNav::new();
        assert_eq!(n.selection(), None);
        assert_eq!(n.level(), Level::None);
        assert_eq!(n.page(), None);
    }

    #[test]
    fn page_is_none_until_connected_host_after_connect() {
        let mut n = SessionNav::new();
        assert_eq!(n.page(), None);
        n.set_connected(true);
        assert_eq!(n.page(), Some(Page::Host));
    }

    #[test]
    fn select_database_opens_the_database_page() {
        let mut n = connected_nav();
        n.select_database("shop");
        assert_eq!(n.selection(), Some(("shop", None)));
        assert_eq!(n.level(), Level::Db);
        assert_eq!(n.page(), Some(Page::Database));
    }

    #[test]
    fn select_collection_opens_the_collection_page_on_the_data_view() {
        let mut n = connected_nav();
        n.set_collection_view(CollectionView::Indexes);
        n.select_collection("shop", "orders");
        assert_eq!(n.selection(), Some(("shop", Some("orders"))));
        assert_eq!(n.level(), Level::Coll);
        assert_eq!(n.page(), Some(Page::Collection));
        assert_eq!(n.collection_view(), CollectionView::Data);
    }

    #[test]
    fn set_collection_view_switches_the_view() {
        let mut n = connected_nav();
        n.select_collection("shop", "orders");
        n.set_collection_view(CollectionView::Schema);
        assert_eq!(n.collection_view(), CollectionView::Schema);
        assert_eq!(n.page(), Some(Page::Collection));
    }

    #[test]
    fn switching_view_from_the_host_page_opens_the_collection_page() {
        let mut n = connected_nav();
        n.select_collection("shop", "orders");
        n.select_host();
        assert_eq!(n.page(), Some(Page::Host));
        n.set_collection_view(CollectionView::Indexes);
        assert_eq!(n.page(), Some(Page::Collection));
        assert_eq!(n.collection_view(), CollectionView::Indexes);
    }

    #[test]
    fn select_host_keeps_the_tree_selection() {
        let mut n = connected_nav();
        n.select_collection("shop", "orders");
        n.select_host();
        assert_eq!(n.page(), Some(Page::Host));
        assert_eq!(n.selection(), Some(("shop", Some("orders"))));
    }

    #[test]
    fn clear_collection_falls_back_to_database_clear_selection_to_host() {
        let mut n = connected_nav();
        n.select_collection("shop", "orders");
        n.clear_collection();
        assert_eq!(n.page(), Some(Page::Database));
        assert_eq!(n.selection(), Some(("shop", None)));
        n.clear_selection();
        assert_eq!(n.page(), Some(Page::Host));
        assert_eq!(n.selection(), None);
    }

    #[test]
    fn disconnect_clears_selection_and_page() {
        let mut n = connected_nav();
        n.select_collection("shop", "orders");
        n.set_connected(false);
        assert_eq!(n.page(), None);
        assert_eq!(n.selection(), None);
    }

    #[test]
    fn versions_are_tracked_per_namespace() {
        let mut n = SessionNav::new();
        assert_eq!(n.collection_version("shop", "orders"), 0);
        n.bump_collection("shop", "orders");
        n.bump_collection("shop", "orders");
        assert_eq!(n.collection_version("shop", "orders"), 2);
    }

    #[test]
    fn versions_are_independent() {
        let mut n = SessionNav::new();
        n.bump_collection("shop", "orders");
        assert_eq!(n.collection_version("shop", "users"), 0);
        assert_eq!(n.collection_version("other", "orders"), 0);
    }

    #[test]
    fn host_section_defaults_to_info() {
        let mut n = SessionNav::new();
        assert_eq!(n.host_section(), HostSection::Info);
        n.set_host_section(HostSection::Users);
        assert_eq!(n.host_section(), HostSection::Users);
    }

    #[test]
    fn view_and_section_keys() {
        assert_eq!(CollectionView::Indexes.key(), "indexes");
        assert_eq!(CollectionView::parse("info"), Some(CollectionView::Info));
        assert_eq!(CollectionView::parse("x"), None);
        assert_eq!(HostSection::CurrentOps.key(), "currentOps");
    }

    // --- sessionManager.test.ts ---

    #[test]
    fn tags_work_tabs_with_the_active_session_and_activate_switches_active() {
        let mut n = state(&["conn:1"]);
        let (d1, _) = n.open_document(None, "db", "c", DocMode::Insert, None).unwrap();
        n.add_session("conn:2");
        n.connected("conn:2");
        let (d2, _) = n.open_document(None, "db", "c", DocMode::Insert, None).unwrap();
        assert_eq!(n.work()[0].session, "conn:1");
        assert_eq!(n.work()[1].session, "conn:2");
        n.activate_work(d1);
        assert_eq!(n.active(), Some("conn:1"));
        n.activate_work(d2);
        assert_eq!(n.active(), Some("conn:2"));
    }

    #[test]
    fn focus_session_rebinds_only_the_shown_query_tab() {
        let mut n = state(&["conn:1"]);
        let q = n.open_query(None, None).unwrap();
        n.add_session("conn:2");
        n.connected("conn:2");
        n.activate_work(q);
        n.focus_session("conn:2");
        assert_eq!(n.active(), Some("conn:2"));
        assert_eq!(n.work()[0].session, "conn:2");

        // Destination shown: unchanged.
        n.show_destination();
        n.focus_session("conn:1");
        assert_eq!(n.active(), Some("conn:1"));
        assert_eq!(n.work()[0].session, "conn:2");

        // A document tab is never rebound.
        let (d, _) = n.open_document(None, "db", "c", DocMode::Insert, None).unwrap();
        n.focus_session("conn:2");
        assert_eq!(n.work().iter().find(|t| t.id == d).unwrap().session, "conn:1");

        // Unknown session: ignored.
        n.focus_session("conn:9");
        assert_eq!(n.active(), Some("conn:2"));
    }

    #[test]
    fn open_watch_focuses_an_existing_watch_of_the_same_target() {
        let mut n = state(&["conn:1"]);
        let (a, created) = n.open_watch(None, Some("db".into()), Some("c".into()), None).unwrap();
        assert!(created);
        n.show_destination();
        assert_eq!(n.open_watch(None, Some("db".into()), Some("c".into()), None), Some((a, false)));
        assert_eq!(n.zone(), Some(Zone::Work(a)));
        let (b, created) = n.open_watch(None, Some("db".into()), None, None).unwrap();
        assert!(created && b != a);
        assert_eq!(n.work().len(), 2);
    }

    #[test]
    fn closing_a_session_drops_its_tabs() {
        let mut n = state(&["conn:1", "conn:2"]);
        n.open_query(Some("conn:1"), None).unwrap();
        n.open_query(Some("conn:2"), None).unwrap();
        let removed = n.close_session("conn:1");
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].session, "conn:1");
        assert_eq!(n.work().len(), 1);
        assert_eq!(n.work()[0].session, "conn:2");
        assert!(n.nav("conn:1").is_none());
        assert_eq!(n.active(), Some("conn:2"));
    }

    #[test]
    fn cross_session_ddl_only_closes_the_owning_sessions_tabs() {
        let mut n = state(&["conn:1"]);
        n.open_document(None, "db", "c", DocMode::Insert, None).unwrap();
        n.add_session("conn:2");
        n.connected("conn:2");
        n.open_document(None, "db", "c", DocMode::Insert, None).unwrap();
        let closed = n.close_for_collection("conn:1", "db", "c");
        assert_eq!(closed.len(), 1);
        assert_eq!(n.work().len(), 1);
        assert_eq!(n.work()[0].session, "conn:2");
        let closed = n.close_for_database("conn:1", "db");
        assert!(closed.is_empty());
        assert_eq!(n.work().len(), 1);
    }

    #[test]
    fn open_query_defaults_saved_id_to_none() {
        let mut n = state(&["conn:1"]);
        let q = n.open_query(None, None).unwrap();
        assert_eq!(n.work().iter().find(|t| t.id == q).unwrap().kind, WorkKind::Query { seq: 1, saved_id: None });
    }

    #[test]
    fn open_query_without_a_known_session_does_nothing() {
        let mut n = NavState::default();
        assert_eq!(n.open_query(None, None), None);
        let mut n = state(&["conn:1"]);
        assert_eq!(n.open_query(Some("conn:9"), None), None);
        assert_eq!(n.open_document(None, "d", "c", DocMode::Insert, None).map(|_| ()), Some(()));
    }

    #[test]
    fn associate_query_sets_saved_id() {
        let mut n = state(&["conn:1"]);
        let q = n.open_query(None, None).unwrap();
        n.associate_query(q, 7);
        assert_eq!(n.work()[0].kind, WorkKind::Query { seq: 1, saved_id: Some(7) });
    }

    #[test]
    fn insert_document_always_opens_a_new_tab() {
        let mut n = state(&["conn:1"]);
        let (a, _) = n.open_document(None, "db", "c", DocMode::Insert, None).unwrap();
        let (b, created) = n.open_document(None, "db", "c", DocMode::Insert, None).unwrap();
        assert!(created && a != b);
        assert_eq!(n.work().len(), 2);
    }

    #[test]
    fn edit_document_dedupes_by_id_text_within_the_active_session() {
        let mut n = state(&["conn:1"]);
        let (a, _) = n.open_document(None, "db", "c", DocMode::Edit, Some("1".into())).unwrap();
        let (b, _) = n.open_document(None, "db", "c", DocMode::Edit, Some("2".into())).unwrap();
        assert_ne!(a, b);
        n.show_destination();
        assert_eq!(n.open_document(None, "db", "c", DocMode::Edit, Some("1".into())), Some((a, false)));
        assert_eq!(n.zone(), Some(Zone::Work(a)));
        n.add_session("conn:2");
        n.connected("conn:2");
        let (c, created) = n.open_document(None, "db", "c", DocMode::Edit, Some("1".into())).unwrap();
        assert!(created && c != a);
        assert_eq!(n.work().len(), 3);
    }

    #[test]
    fn activate_work_changes_the_shown_tab() {
        let mut n = state(&["conn:1"]);
        let a = n.open_query(None, None).unwrap();
        let b = n.open_query(None, None).unwrap();
        assert_eq!(n.zone(), Some(Zone::Work(b)));
        n.activate_work(a);
        assert_eq!(n.zone(), Some(Zone::Work(a)));
        assert_eq!(n.shown_work().map(|t| t.id), Some(a));
    }

    #[test]
    fn close_work_on_the_shown_tab_falls_back_to_the_adjacent_tab() {
        let mut n = state(&["conn:1"]);
        let a = n.open_query(None, None).unwrap();
        let b = n.open_query(None, None).unwrap();
        let c = n.open_query(None, None).unwrap();
        n.activate_work(b);
        assert_eq!(n.close_work(b).map(|t| t.id), Some(b));
        assert_eq!(n.zone(), Some(Zone::Work(a)));
        n.close_work(a);
        assert_eq!(n.zone(), Some(Zone::Work(c)));
    }

    #[test]
    fn closing_the_last_work_tab_returns_to_the_destination() {
        let mut n = state(&["conn:1"]);
        let a = n.open_query(None, None).unwrap();
        n.close_work(a);
        assert_eq!(n.zone(), Some(Zone::Destination));
        assert!(n.close_work(a).is_none());
    }

    #[test]
    fn a_successful_connect_shows_the_destination() {
        let mut n = NavState::default();
        n.add_session("conn:1");
        assert_eq!(n.zone(), None);
        n.connected("conn:1");
        assert_eq!(n.zone(), Some(Zone::Destination));
        assert_eq!(n.page(), Some(Page::Host));
    }

    #[test]
    fn a_connect_does_not_steal_the_shown_work_tab() {
        let mut n = state(&["conn:1"]);
        let q = n.open_query(None, None).unwrap();
        n.add_session("conn:2");
        n.activate_work(q);
        n.focus_existing("conn:1");
        n.connected("conn:1");
        assert_eq!(n.zone(), Some(Zone::Work(q)));
    }

    #[test]
    fn show_destination_activates_the_destination() {
        let mut n = state(&["conn:1"]);
        n.open_query(None, None).unwrap();
        assert!(!n.on_destination());
        n.show_destination();
        assert!(n.on_destination());
    }

    #[test]
    fn close_work_on_a_hidden_tab_keeps_the_zone() {
        let mut n = state(&["conn:1"]);
        let a = n.open_query(None, None).unwrap();
        let b = n.open_query(None, None).unwrap();
        n.close_work(a);
        assert_eq!(n.zone(), Some(Zone::Work(b)));
    }

    #[test]
    fn open_query_numbers_1_2() {
        let mut n = state(&["conn:1"]);
        n.open_query(None, None).unwrap();
        n.open_query(None, None).unwrap();
        let seqs: Vec<_> = n.work().iter().map(|t| t.kind.clone()).collect();
        assert_eq!(seqs, [WorkKind::Query { seq: 1, saved_id: None }, WorkKind::Query { seq: 2, saved_id: None }]);
    }

    #[test]
    fn reuses_the_lowest_free_query_number() {
        let mut n = state(&["conn:1"]);
        let a = n.open_query(None, None).unwrap();
        n.open_query(None, None).unwrap();
        n.close_work(a);
        let c = n.open_query(None, None).unwrap();
        assert_eq!(n.work().iter().find(|t| t.id == c).unwrap().kind, WorkKind::Query { seq: 1, saved_id: None });
    }

    #[test]
    fn close_for_collection_closes_matching_tabs_and_demotes_to_db() {
        let mut n = state(&["conn:1"]);
        n.nav_mut("conn:1").unwrap().select_collection("db", "c");
        n.open_document(None, "db", "c", DocMode::Insert, None).unwrap();
        n.open_document(None, "db", "other", DocMode::Insert, None).unwrap();
        let q = n.open_query(None, None).unwrap();
        let closed = n.close_for_collection("conn:1", "db", "c");
        assert_eq!(closed.len(), 1);
        assert_eq!(n.work().len(), 2);
        assert!(n.work().iter().any(|t| t.id == q));
        assert_eq!(n.nav("conn:1").unwrap().selection(), Some(("db", None)));
    }

    #[test]
    fn close_for_collection_on_the_shown_view_falls_back_to_the_database_page() {
        let mut n = state(&["conn:1"]);
        n.nav_mut("conn:1").unwrap().select_collection("db", "c");
        n.show_destination();
        n.close_for_collection("conn:1", "db", "c");
        assert_eq!(n.page(), Some(Page::Database));
        assert!(n.on_destination());
    }

    #[test]
    fn close_for_collection_on_another_session_keeps_the_zone() {
        let mut n = state(&["conn:1", "conn:2"]);
        n.nav_mut("conn:1").unwrap().select_collection("db", "c");
        let q = n.open_query(Some("conn:2"), None).unwrap();
        n.close_for_collection("conn:1", "db", "c");
        assert_eq!(n.zone(), Some(Zone::Work(q)));
        assert_eq!(n.nav("conn:1").unwrap().selection(), Some(("db", None)));
    }

    #[test]
    fn close_for_collection_with_another_selection_changes_nothing() {
        let mut n = state(&["conn:1"]);
        n.nav_mut("conn:1").unwrap().select_collection("db", "other");
        let before = n.nav("conn:1").unwrap().clone();
        n.close_for_collection("conn:1", "db", "c");
        assert_eq!(n.nav("conn:1").unwrap(), &before);
    }

    #[test]
    fn close_for_database_closes_its_tabs_and_clears_the_selection() {
        let mut n = state(&["conn:1"]);
        n.nav_mut("conn:1").unwrap().select_collection("db", "c");
        n.open_document(None, "db", "a", DocMode::Insert, None).unwrap();
        n.open_document(None, "db", "b", DocMode::Insert, None).unwrap();
        n.open_document(None, "keep", "b", DocMode::Insert, None).unwrap();
        let closed = n.close_for_database("conn:1", "db");
        assert_eq!(closed.len(), 2);
        assert_eq!(n.work().len(), 1);
        assert_eq!(n.nav("conn:1").unwrap().selection(), None);
        assert_eq!(n.nav("conn:1").unwrap().page(), Some(Page::Host));
    }

    #[test]
    fn rename_updates_tabs_selection_and_bumps_version() {
        let mut n = state(&["conn:1"]);
        n.nav_mut("conn:1").unwrap().select_collection("db", "old");
        n.open_document(None, "db", "old", DocMode::Insert, None).unwrap();
        n.rename_collection("conn:1", "db", "old", "new");
        assert!(matches!(&n.work()[0].kind, WorkKind::Document { coll, .. } if coll == "new"));
        let nav = n.nav("conn:1").unwrap();
        assert_eq!(nav.selection(), Some(("db", Some("new"))));
        assert_eq!(nav.collection_version("db", "new"), 1);
    }

    #[test]
    fn close_session_of_the_shown_work_tab_shows_a_neighbour_else_the_destination() {
        // A(c1) B(c2) C(c1) D(c2): closing c2 while D is shown -> C (left neighbour that survives).
        let mut n = state(&["conn:1", "conn:2"]);
        let a = n.open_query(Some("conn:1"), None).unwrap();
        let _b = n.open_query(Some("conn:2"), None).unwrap();
        let c = n.open_query(Some("conn:1"), None).unwrap();
        let d = n.open_query(Some("conn:2"), None).unwrap();
        assert_eq!(n.zone(), Some(Zone::Work(d)));
        n.close_session("conn:2");
        assert_eq!(n.zone(), Some(Zone::Work(c)));
        assert_eq!(n.active(), Some("conn:1"));
        assert_eq!(ids(&n), [a, c]);

        // Nothing at or left of it survives: the destination of the remaining session.
        let mut n = state(&["conn:1", "conn:2"]);
        n.open_query(Some("conn:1"), None).unwrap();
        n.activate_work(n.work()[0].id);
        n.close_session("conn:1");
        assert_eq!(n.zone(), Some(Zone::Destination));
        assert_eq!(n.active(), Some("conn:2"));

        // The last session: nothing is shown.
        n.close_session("conn:2");
        assert_eq!(n.zone(), None);
        assert_eq!(n.active(), None);
    }

    #[test]
    fn close_session_keeps_another_sessions_shown_tab() {
        let mut n = state(&["conn:1", "conn:2"]);
        n.open_query(Some("conn:1"), None).unwrap();
        let q = n.open_query(Some("conn:2"), None).unwrap();
        n.close_session("conn:1");
        assert_eq!(n.zone(), Some(Zone::Work(q)));
        assert_eq!(n.active(), Some("conn:2"));
    }

    // --- TabBar / AppShell / appContext ---

    #[test]
    fn work_titles() {
        let t = |kind| WorkTab { id: 0, session: "s".into(), kind };
        let q = t(WorkKind::Query { seq: 3, saved_id: Some(1) });
        assert_eq!(kind_key(&work_title(&q, None)), ("tab_bar_query_title", "3"));
        assert_eq!(kind_key(&work_title(&q, Some("Daily"))), ("", "Daily"));
        let q = t(WorkKind::Query { seq: 3, saved_id: None });
        assert_eq!(kind_key(&work_title(&q, Some("Daily"))), ("tab_bar_query_title", "3"));
        let w = t(WorkKind::Watch { db: Some("d".into()), coll: Some("orders".into()), id_text: Some("0123456789abcdef".into()) });
        assert_eq!(kind_key(&work_title(&w, None)), ("tab_bar_watch_title", "orders / 0123456789ab…"));
        let w = t(WorkKind::Watch { db: Some("d".into()), coll: None, id_text: None });
        assert_eq!(kind_key(&work_title(&w, None)), ("tab_bar_watch_title", "d"));
        let w = t(WorkKind::Watch { db: None, coll: None, id_text: None });
        assert_eq!(work_title(&w, None).key.as_str(), "app_tab_watch_deployment");
        let c = t(WorkKind::Compare { db: "d".into(), coll: "orders".into() });
        assert_eq!(kind_key(&work_title(&c, None)), ("compare_tab_title", "orders"));
        let d = t(WorkKind::Document { db: "d".into(), coll: "orders".into(), mode: DocMode::Insert, id_text: None });
        assert_eq!(kind_key(&work_title(&d, None)), ("tab_bar_doc_new", "orders"));
        let d = t(WorkKind::Document { db: "d".into(), coll: "orders".into(), mode: DocMode::Edit, id_text: Some("0123456789abcdef".into()) });
        assert_eq!(kind_key(&work_title(&d, None)), ("", "orders / 0123456789ab…"));
        let d = t(WorkKind::Document { db: "d".into(), coll: "orders".into(), mode: DocMode::Edit, id_text: None });
        assert_eq!(kind_key(&work_title(&d, None)), ("", "orders / ?"));
    }

    #[test]
    fn shorten_cuts_after_14_chars() {
        assert_eq!(shorten("12345678901234"), "12345678901234");
        assert_eq!(shorten("123456789012345"), "123456789012…");
    }

    #[test]
    fn view_key_follows_the_shown_view() {
        let mut n = NavState::default();
        assert_eq!(n.view_key(), None);
        n.add_session("conn:1");
        n.connected("conn:1");
        assert_eq!(n.view_key(), Some(ViewKey::Host));
        n.nav_mut("conn:1").unwrap().select_database("db");
        assert_eq!(n.view_key(), Some(ViewKey::Database));
        n.nav_mut("conn:1").unwrap().select_collection("db", "c");
        assert_eq!(n.view_key(), Some(ViewKey::CollectionData));
        assert!(n.data_view_active());
        n.nav_mut("conn:1").unwrap().set_collection_view(CollectionView::Indexes);
        assert_eq!(n.view_key(), Some(ViewKey::CollectionIndexes));
        assert!(!n.data_view_active());
        n.open_query(None, None).unwrap();
        assert_eq!(n.view_key(), Some(ViewKey::Query));
        assert!(!n.data_view_active());
        n.open_watch(None, None, None, None).unwrap();
        assert_eq!(n.view_key(), Some(ViewKey::Watch));
        n.open_compare(None, "db", "c").unwrap();
        assert_eq!(n.view_key(), Some(ViewKey::Compare));
        n.open_document(None, "db", "c", DocMode::Insert, None).unwrap();
        assert_eq!(n.view_key(), Some(ViewKey::Document));
    }

    #[test]
    fn destination_label_names_the_page() {
        assert_eq!(destination_label(Page::Collection, Some(("shop", Some("orders"))), "Local"), "shop.orders");
        assert_eq!(destination_label(Page::Database, Some(("shop", None)), "Local"), "shop");
        assert_eq!(destination_label(Page::Host, Some(("shop", Some("orders"))), "Local"), "Local");
    }

    #[test]
    fn crumb_matches_0_6_0() {
        let mut n = state(&["conn:1"]);
        assert_eq!(crumb(&n, "Local"), ["Local"]);
        n.nav_mut("conn:1").unwrap().select_collection("db", "c");
        assert_eq!(crumb(&n, "Local"), ["db", "c"]);
        n.nav_mut("conn:1").unwrap().select_database("db");
        assert_eq!(crumb(&n, "Local"), ["db"]);
        n.open_document(None, "shop", "orders", DocMode::Insert, None).unwrap();
        assert_eq!(crumb(&n, "Local"), ["shop", "orders"]);
        n.open_query(None, None).unwrap();
        assert!(crumb(&n, "Local").is_empty());
    }

    #[test]
    fn cycle_work_wraps() {
        let mut n = state(&["conn:1"]);
        n.cycle_work(1);
        assert_eq!(n.zone(), Some(Zone::Destination));
        let a = n.open_query(None, None).unwrap();
        let b = n.open_query(None, None).unwrap();
        let c = n.open_query(None, None).unwrap();
        n.cycle_work(1);
        assert_eq!(n.zone(), Some(Zone::Work(a)));
        n.cycle_work(-1);
        assert_eq!(n.zone(), Some(Zone::Work(c)));
        n.show_destination();
        n.cycle_work(-1);
        assert_eq!(n.zone(), Some(Zone::Work(a)));
        n.activate_work(b);
        n.cycle_work(1);
        assert_eq!(n.zone(), Some(Zone::Work(c)));
    }
}

//! Server / admin tabs (Phase 8): their own strip next to the collection tabs, one tab per session
//! and kind. Showing a server tab covers the collection / Welcome content; showing a collection tab
//! (strip click, sidebar, palette) hides the server tab again (`ServerUi.deactivate`).
//! A 1-second timer drives the Overview polling and the status-bar host text, and closes the tabs
//! of sessions that were closed.

pub mod confirm;
pub mod gridfs;
pub mod host;
pub mod poller;
pub mod users;
#[cfg(test)]
pub mod ui_tests;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::bridge::{lock, Bridge};
use crate::controllers::sessions::{parse_color, Sessions};
use crate::prefs::Prefs;
use crate::{AppWindow, ServerTab, ServerUi};

use confirm::Confirm;
use gridfs::{Bucket, Gridfs};
use host::Host;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Host,
    Gridfs { db: String, bucket: String },
}

impl Kind {
    fn key(&self) -> &'static str {
        match self {
            Kind::Host => "host",
            Kind::Gridfs { .. } => "gridfs",
        }
    }

    /// What the tab title adds after the session label.
    fn detail(&self) -> String {
        match self {
            Kind::Host => String::new(),
            Kind::Gridfs { db, bucket } => format!(" · {db}.{bucket}"),
        }
    }
}

fn bucket_of(t: &Tab) -> Option<Bucket> {
    match &t.kind {
        Kind::Gridfs { db, bucket } => Some(Bucket { session: t.session.clone(), db: db.clone(), bucket: bucket.clone() }),
        Kind::Host => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tab {
    kind: Kind,
    session: String,
}

#[derive(Default)]
struct State {
    tabs: Vec<Tab>,
    /// Index into `tabs` of the shown server tab.
    active: Option<usize>,
}

/// The shown tab after closing `closed` while `active` was shown (`remaining` tabs left): like the
/// collection strip, the right neighbour, else the left one, else none (back to the collection tabs).
pub fn active_after_close(active: Option<usize>, closed: usize, remaining: usize) -> Option<usize> {
    use std::cmp::Ordering::*;
    let a = active?;
    match closed.cmp(&a) {
        Less => Some(a - 1),
        Greater => Some(a),
        Equal if remaining == 0 => None,
        Equal => Some(closed.min(remaining - 1)),
    }
}

pub struct ServerTabs {
    b: Bridge,
    sessions: Arc<Sessions>,
    pub host: Arc<Host>,
    pub gridfs: Arc<Gridfs>,
    pub confirm: Arc<Confirm>,
    st: Mutex<State>,
}

impl ServerTabs {
    pub fn new(b: Bridge, sessions: Arc<Sessions>, prefs: Arc<Prefs>) -> Arc<ServerTabs> {
        let confirm = Confirm::new();
        let host = Host::new(b.clone(), sessions.clone(), prefs, confirm.clone());
        let gridfs = Gridfs::new(b.clone());
        Arc::new(ServerTabs { b, sessions, host, gridfs, confirm, st: Mutex::new(State::default()) })
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        self.confirm.wire(ui);
        self.host.wire(ui);
        self.gridfs.wire(ui);
        let g = ui.global::<ServerUi>();
        let me = self.clone();
        g.on_select(move |i| me.select(i.max(0) as usize));
        let me = self.clone();
        g.on_close(move |i| me.close(i.max(0) as usize));
        let me = self.clone();
        g.on_deactivate(move || me.deactivate());
        let me = self.clone();
        self.sessions.set_on_server_view(move |view, id, db, bucket| match view {
            "gridfs" => me.open(Kind::Gridfs { db: db.to_string(), bucket: bucket.to_string() }, id),
            _ => me.open(Kind::Host, id),
        });

        let timer = slint::Timer::default();
        let me = self.clone();
        timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || me.tick());
        std::mem::forget(timer); // lives as long as the app
        self.push(ui);
    }

    /// Shows the `kind` tab of `session`, opening it if needed. UI thread only.
    pub fn open(self: &Arc<Self>, kind: Kind, session: &str) {
        {
            let mut st = lock(&self.st);
            let i = match st.tabs.iter().position(|t| t.kind == kind && t.session == session) {
                Some(i) => i,
                None => {
                    st.tabs.push(Tab { kind: kind.clone(), session: session.to_string() });
                    st.tabs.len() - 1
                }
            };
            st.active = Some(i);
        }
        let tab = Tab { kind, session: session.to_string() };
        match bucket_of(&tab) {
            Some(b) => self.gridfs.open(b),
            None => self.host.open(session),
        }
        self.refresh();
    }

    fn select(self: &Arc<Self>, i: usize) {
        {
            let mut st = lock(&self.st);
            if i >= st.tabs.len() {
                return;
            }
            st.active = Some(i);
        }
        self.refresh();
    }

    fn close(self: &Arc<Self>, i: usize) {
        let closed = {
            let mut st = lock(&self.st);
            if i >= st.tabs.len() {
                return;
            }
            let t = st.tabs.remove(i);
            st.active = active_after_close(st.active, i, st.tabs.len());
            t
        };
        match bucket_of(&closed) {
            Some(b) => self.gridfs.close(&b),
            None => self.host.close(&closed.session),
        }
        self.refresh();
    }

    fn deactivate(self: &Arc<Self>) {
        let changed = lock(&self.st).active.take().is_some();
        if changed {
            self.refresh();
        }
    }

    /// Tells the kind controllers what is on screen, then pushes the window.
    fn refresh(self: &Arc<Self>) {
        let shown = {
            let st = lock(&self.st);
            st.active.and_then(|i| st.tabs.get(i)).cloned()
        };
        self.gridfs.show(shown.as_ref().and_then(bucket_of));
        self.host.show(shown.filter(|t| t.kind == Kind::Host).map(|t| t.session));
        self.b.with_ui(|ui| self.push(ui));
    }

    fn tick(self: &Arc<Self>) {
        // Tabs of closed sessions go away with their session.
        let gone: Vec<usize> = {
            let st = lock(&self.st);
            st.tabs.iter().enumerate().filter(|(_, t)| self.sessions.session_info(&t.session).is_none()).map(|(i, _)| i).collect()
        };
        if !gone.is_empty() {
            for i in gone.into_iter().rev() {
                self.close(i);
            }
        }
        self.host.tick(Instant::now());
    }

    fn push(&self, ui: &AppWindow) {
        let (tabs, active) = {
            let st = lock(&self.st);
            (st.tabs.clone(), st.active)
        };
        let items: Vec<ServerTab> = tabs
            .iter()
            .map(|t| {
                let info = self.sessions.session_info(&t.session);
                ServerTab {
                    kind: t.kind.key().into(),
                    title: format!("{}{}", info.as_ref().map(|i| i.label.as_str()).unwrap_or_default(), t.kind.detail()).into(),
                    color: info.and_then(|i| parse_color(&i.color)).unwrap_or_default(),
                }
            })
            .collect();
        let g = ui.global::<ServerUi>();
        g.set_tabs(ModelRc::new(VecModel::from(items)));
        g.set_active(active.map_or(-1, |i| i as i32));
        let kind = active.and_then(|i| tabs.get(i)).map(|t| t.kind.key()).unwrap_or("");
        g.set_kind(kind.into());
        match kind {
            "host" => self.host.push(ui),
            "gridfs" => self.gridfs.push(ui),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_the_shown_tab_shows_a_neighbour_or_none() {
        assert_eq!(active_after_close(Some(1), 1, 2), Some(1), "right neighbour moved into its place");
        assert_eq!(active_after_close(Some(2), 2, 2), Some(1), "was last: left neighbour");
        assert_eq!(active_after_close(Some(0), 0, 0), None, "none left: the collection tabs show");
        assert_eq!(active_after_close(Some(2), 0, 2), Some(1));
        assert_eq!(active_after_close(Some(0), 1, 1), Some(0));
        assert_eq!(active_after_close(None, 0, 1), None);
    }
}

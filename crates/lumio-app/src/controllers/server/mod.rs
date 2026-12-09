//! Server screens: Host (the host page), GridFS (a bucket's Data view), Watch and Compare (work tabs)
//! plus the app-wide tools (command log, jobs, MCP, audit, Atlas, CSFLE). `Nav::apply` says what is on
//! screen through [`ServerTabs::show`]. A 1-second timer drives the Overview polling, jobs and the
//! status-bar host text.

pub mod atlas;
pub mod audit;
pub mod cmdlog;
pub mod compare;
pub mod confirm;
pub mod csfle;
pub mod gridfs;
pub mod host;
pub mod jobs;
pub mod poller;
pub mod tools;
pub mod users;
pub mod users_json;
pub mod watch;
#[cfg(test)]
pub mod ui_tests;

use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use slint::ComponentHandle;

use crate::bridge::Bridge;
use crate::controllers::nav::WorkId;
use crate::controllers::sessions::Sessions;
use crate::prefs::Prefs;
use crate::AppWindow;
use crate::ServerUi;

use atlas::Atlas;
use audit::Audit;
use cmdlog::CommandLog;
use compare::Compare;
use confirm::Confirm;
use csfle::Csfle;
use gridfs::{Bucket, Gridfs};
use host::Host;
use jobs::Jobs;
use tools::Tools;
use watch::{Scope, Watch};

/// Whether the 1 s tick has work: the host overview polls, a job is listed (running, or finished and
/// awaiting expiry) or the MCP server is starting / running (its session list follows the live sessions).
pub fn needs_tick(host_shown: bool, jobs: usize, mcp_busy: bool) -> bool {
    host_shown || jobs > 0 || mcp_busy
}

thread_local! {
    static TICK: slint::Timer = slint::Timer::default();
}

pub struct ServerTabs {
    b: Bridge,
    pub host: Arc<Host>,
    pub gridfs: Arc<Gridfs>,
    pub watch: Arc<Watch>,
    pub compare: Arc<Compare>,
    pub confirm: Arc<Confirm>,
    pub jobs: Arc<Jobs>,
    pub cmdlog: Arc<CommandLog>,
    pub tools: Arc<Tools>,
    pub audit: Arc<Audit>,
    pub atlas: Arc<Atlas>,
    pub csfle: Arc<Csfle>,
    nav: OnceLock<Weak<crate::controllers::nav_ctl::Nav>>,
}

impl ServerTabs {
    pub fn new(b: Bridge, sessions: Arc<Sessions>, prefs: Arc<Prefs>) -> Arc<ServerTabs> {
        let confirm = Confirm::new();
        let jobs = Jobs::new(b.clone());
        let cmdlog = CommandLog::new(b.clone(), sessions.clone(), prefs.clone(), confirm.clone());
        let host = Host::new(b.clone(), sessions.clone(), prefs.clone(), confirm.clone());
        let gridfs = Gridfs::new(b.clone(), jobs.clone());
        let watch = Watch::new(b.clone(), confirm.clone());
        let compare = Compare::new(b.clone(), sessions.clone(), confirm.clone(), jobs.clone());
        let tools = Tools::new(b.clone(), sessions.clone(), prefs.clone(), confirm.clone());
        let audit = Audit::new(b.clone(), prefs.clone(), confirm.clone());
        let atlas = Atlas::new(b.clone(), prefs);
        let csfle = Csfle::new(b.clone(), sessions, confirm.clone());
        // The command log records what these screens run.
        let log = cmdlog.clone();
        watch.set_log(move |s, cmd, ms| log.record(s, cmd, ms));
        let log = cmdlog.clone();
        host.users.set_log(move |s, cmd, ms| log.record(s, cmd, ms));
        Arc::new(ServerTabs { b, host, gridfs, watch, compare, confirm, jobs, cmdlog, tools, audit, atlas, csfle, nav: OnceLock::new() })
    }

    pub fn set_nav(&self, nav: Weak<crate::controllers::nav_ctl::Nav>) {
        // A Watch recording starting / stopping redraws the strip's dot.
        let n = nav.clone();
        self.watch.set_on_live_changed(move || {
            if let Some(nav) = n.upgrade() {
                nav.refresh_strip();
            }
        });
        let _ = self.nav.set(nav);
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        self.confirm.wire(ui);
        self.host.wire(ui);
        self.gridfs.wire(ui);
        self.watch.wire(ui);
        self.compare.wire(ui);
        self.jobs.wire(ui);
        self.cmdlog.wire(ui);
        self.tools.wire(ui);
        self.audit.wire(ui);
        self.atlas.wire(ui);
        self.csfle.wire(ui);
        let me = self.clone();
        ui.global::<ServerUi>().on_command(move |c| me.command(c.as_str()));

        // Jobs / MCP state changes (re)start the tick; it stops itself when idle.
        let w = Arc::downgrade(self);
        let hook = move || {
            if let Some(me) = w.upgrade() {
                me.ensure_ticking();
            }
        };
        self.jobs.set_on_change(hook.clone());
        self.tools.set_on_change(hook);
        self.push_tools(ui);
    }

    /// What is on screen: the host page `(session, section)`, the GridFS bucket of the Data view, the
    /// shown Watch / Compare work tab. Opens their state the first time, then pushes them.
    pub fn show(self: &Arc<Self>, host: Option<(String, &'static str)>, gridfs: Option<Bucket>, watch: Option<Scope>, compare: Option<WorkId>) {
        if let Some((s, _)) = &host {
            self.host.open(s);
        }
        if let Some(b) = &gridfs {
            self.gridfs.open(b.clone());
        }
        self.gridfs.show(gridfs.clone());
        self.watch.show(watch.clone());
        self.compare.show(compare);
        self.host.show_section(host.clone());
        if host.as_ref().is_some_and(|(_, sec)| *sec != "overview") {
            self.host.tick(Instant::now()); // leaving Overview stops its poller
        }
        self.b.with_ui(|ui| {
            if host.is_some() {
                self.host.push(ui);
            }
            if gridfs.is_some() {
                self.gridfs.push(ui);
            }
            if watch.is_some() {
                self.watch.push(ui);
            }
            if compare.is_some() {
                self.compare.push(ui);
            }
            self.push_tools(ui);
        });
        self.ensure_ticking();
    }

    fn needs_tick(&self) -> bool {
        needs_tick(self.host.overview_shown(), self.jobs.len(), self.tools.mcp_busy())
    }

    /// Starts the 1 s tick when something needs it. UI thread.
    pub fn ensure_ticking(self: &Arc<Self>) {
        if !self.needs_tick() {
            return self.stop_when_idle();
        }
        TICK.with(|t| {
            if t.running() {
                return;
            }
            let me = Arc::downgrade(self);
            t.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
                if let Some(me) = me.upgrade() {
                    me.tick();
                }
            });
        });
    }

    /// Stops the tick when nothing needs it any more.
    pub fn stop_when_idle(&self) {
        if !self.needs_tick() {
            TICK.with(|t| t.stop());
        }
    }

    /// A closed session's host page and GridFS views go.
    pub fn forget_session(&self, s: &str) {
        self.host.close(s);
        self.gridfs.close_session(s);
    }

    /// App-wide screens of the menu bar / palette (MCP, diagnostics).
    pub fn command(self: &Arc<Self>, cmd: &str) {
        match cmd {
            "mcp" => self.tools.open_mcp(),
            "toggle-mcp" => self.tools.toggle_mcp(),
            "diagnostics" => self.tools.export_diagnostics(),
            _ => {}
        }
    }

    fn tick(self: &Arc<Self>) {
        let now = Instant::now();
        self.host.tick(now);
        self.jobs.tick(now);
        self.tools.tick(now);
        self.stop_when_idle();
    }

    fn push_tools(&self, ui: &AppWindow) {
        self.tools.push(ui);
        self.jobs.push(ui);
    }
}

#[cfg(test)]
mod tick_tests {
    use super::needs_tick;

    #[test]
    fn tick_stops_when_nothing_needs_it() {
        assert!(!needs_tick(false, 0, false));
        assert!(needs_tick(true, 0, false), "overview polling");
        assert!(needs_tick(false, 1, false), "a job listed");
        assert!(needs_tick(false, 0, true), "MCP starting / running");
    }
}

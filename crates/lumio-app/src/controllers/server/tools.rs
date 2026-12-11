//! App-level tools: core events (decrypt banner, port of `DecryptBanner.svelte` / `csfle.svelte.ts`),
//! the crash report shown at startup and the diagnostics bundle (`CrashReportDialog.svelte`,
//! `diagnostics.svelte.ts`), and the built-in MCP server dialog (`McpDialog.svelte`, `mcp.svelte.ts`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use lumio_core::logging::CrashReport;
use lumio_core::mcp::tools::ExposedSession;
use lumio_core::mcp::Activity;
use lumio_core::services::csfle::{DECRYPT_EVENT, DECRYPT_OK_EVENT};
use lumio_core::services::mcp::{mcp_set_sessions, mcp_start, mcp_stop, McpServer};
use lumio_core::services::{connection, diagnostics};
use lumio_core::{CoreEvent, Sink};
use lumio_domain::csfle::decrypt_reason_key;
use lumio_domain::mcp::{
    client_snippets, endpoint_url, fields_from_text, fields_to_text, generate_token, is_valid_port, is_valid_token, parse_redact_fields, push_activity,
    McpActivity, DEFAULT_MCP_PORT, MAX_ACTIVITY,
};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use super::confirm::Confirm;
use super::host::row;
use crate::bridge::{lock, Bridge};
use crate::controllers::sessions::Sessions;
use crate::controllers::toasts;
use crate::msg::{error_msg, msg, raw};
use crate::prefs::Prefs;
use crate::{AppWindow, Msg, TableRow, ToastLevel, ToolsUi};

// 0.6.0 prefs keys (kept: users upgrade from 0.6.0).
const MCP_ENABLED_KEY: &str = "mcp-enabled";
const MCP_PORT_KEY: &str = "mcp-port";
const MCP_WRITES_KEY: &str = "mcp-allow-writes";
const MCP_TOKEN_KEY: &str = "mcp-token";
const MCP_REDACT_KEY: &str = "mcp-redact-fields";
const MCP_AUDIT_READS_KEY: &str = "mcp-audit-reads";

type Handler = Box<dyn Fn(CoreEvent) + Send + Sync>;

fn relay() -> &'static Mutex<Option<Handler>> {
    static RELAY: OnceLock<Mutex<Option<Handler>>> = OnceLock::new();
    RELAY.get_or_init(|| Mutex::new(None))
}

/// The core's event sink (`Core::new` in `main`): forwards events to the tools once they are wired.
/// Events arriving before that are dropped (nothing reads data before the window exists).
pub fn on_core_event(e: CoreEvent) {
    if let Some(h) = lock(relay()).as_ref() {
        h(e);
    }
}

/// `(session id, reason)` of a `csfle-decrypt-unavailable` event, or the session id of a
/// `csfle-decrypt-ok` (reason `None`).
pub fn decrypt_event(e: &CoreEvent) -> Option<(String, Option<String>)> {
    let sid = e.payload.get("sessionId")?.as_str()?.to_string();
    match e.name.as_str() {
        DECRYPT_EVENT => Some((sid, Some(e.payload.get("reason").and_then(|r| r.as_str()).unwrap_or_default().to_string()))),
        DECRYPT_OK_EVENT => Some((sid, None)),
        _ => None,
    }
}

/// "Copy report" text: each report's file, else its summary line, joined
/// by a `----` separator.
pub fn crash_report_text(reports: &[CrashReport], read: impl Fn(&str) -> Option<String>) -> String {
    reports.iter().map(|r| read(&r.file).unwrap_or_else(|| r.summary.clone())).collect::<Vec<_>>().join("\n\n----\n\n")
}

/// 24 random bytes from the OS for an MCP token.
pub fn random_token() -> String {
    let mut bytes = [0u8; 24];
    if getrandom::fill(&mut bytes).is_err() {
        // No OS randomness: an empty token is refused by the core (start fails visibly).
        return String::new();
    }
    generate_token(bytes)
}

struct Mcp {
    enabled: bool,
    port: u16,
    writes: bool,
    token: String,
    redact: Vec<String>,
    audit_reads: bool,
    state: &'static str,
    error: Option<Msg>,
    activity: Vec<McpActivity>,
    connections: usize,
    seq: u64,
}

#[derive(Default)]
struct State {
    /// Session → reason message key.
    decrypt: HashMap<String, &'static str>,
    crash: Vec<CrashReport>,
    mcp: Option<Mcp>,
    mcp_open: bool,
}

pub struct Tools {
    b: Bridge,
    sessions: Arc<Sessions>,
    prefs: Arc<Prefs>,
    confirm: Arc<Confirm>,
    st: Mutex<State>,
    on_change: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>,
}

impl Tools {
    pub fn new(b: Bridge, sessions: Arc<Sessions>, prefs: Arc<Prefs>, confirm: Arc<Confirm>) -> Arc<Tools> {
        Arc::new(Tools { b, sessions, prefs, confirm, st: Mutex::new(State::default()), on_change: std::sync::OnceLock::new() })
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<ToolsUi>();
        let me = self.clone();
        g.on_dismiss_decrypt(move || {
            if let Some(s) = me.sessions.active_session() {
                lock(&me.st).decrypt.remove(&s.id);
            }
            me.b.with_ui(|ui| me.push(ui));
        });
        let me = self.clone();
        g.on_crash_dismiss(move || {
            lock(&me.st).crash.clear();
            me.b.with_ui(|ui| me.push(ui));
        });
        g.on_crash_open_folder(|| {
            let _ = diagnostics::open_crash_folder();
        });
        let me = self.clone();
        g.on_crash_copy(move || {
            let text = crash_report_text(&lock(&me.st).crash, |f| std::fs::read_to_string(f).ok());
            me.b.with_ui(|ui| {
                ui.invoke_copy_text(text.into());
                ui.global::<ToolsUi>().set_crash_copied(true);
                let weak = ui.as_weak();
                slint::Timer::single_shot(std::time::Duration::from_millis(1500), move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.global::<ToolsUi>().set_crash_copied(false);
                    }
                });
            });
        });
        let me = self.clone();
        g.on_export_diagnostics(move || me.export_diagnostics());

        let me = self.clone();
        g.on_mcp_set_enabled(move |on| me.mcp_set_enabled(on));
        let me = self.clone();
        g.on_mcp_apply(move || me.mcp_apply());
        let me = self.clone();
        g.on_mcp_regenerate(move || {
            let token = random_token();
            me.prefs.set(MCP_TOKEN_KEY, &token);
            let running = {
                let mut st = lock(&me.st);
                let m = me.mcp(&mut st);
                m.token = token;
                m.enabled
            };
            if running {
                me.mcp_start();
            }
            me.b.with_ui(|ui| me.push(ui));
        });
        let me = self.clone();
        g.on_mcp_clear(move || {
            if let Some(m) = lock(&me.st).mcp.as_mut() {
                m.activity.clear();
            }
            me.b.with_ui(|ui| me.push(ui));
        });
        let me = self.clone();
        g.on_mcp_close(move || {
            lock(&me.st).mcp_open = false;
            me.b.with_ui(|ui| me.push(ui));
        });
        // Copy of a client setup snippet ("Copied" for 1.5 s).
        let weak = ui.as_weak();
        g.on_mcp_copy(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let g = ui.global::<ToolsUi>();
            let Some(text) = g.get_mcp_snippets().row_data(usize::try_from(i).unwrap_or(usize::MAX)) else { return };
            ui.invoke_copy_text(text);
            g.set_mcp_copied(i);
            let weak = ui.as_weak();
            slint::Timer::single_shot(std::time::Duration::from_millis(1500), move || {
                if let Some(ui) = weak.upgrade() {
                    let g = ui.global::<ToolsUi>();
                    if g.get_mcp_copied() == i {
                        g.set_mcp_copied(-1);
                    }
                }
            });
        });

        // Core events reach the UI thread through the relay.
        let weak = ui.as_weak();
        let me = self.clone();
        *lock(relay()) = Some(Box::new(move |e: CoreEvent| {
            let Some((sid, reason)) = decrypt_event(&e) else { return };
            {
                let mut st = lock(&me.st);
                match reason {
                    Some(r) => st.decrypt.insert(sid, decrypt_reason_key(&r)),
                    None => st.decrypt.remove(&sid),
                };
            }
            let me = me.clone();
            let _ = weak.upgrade_in_event_loop(move |ui| me.push(&ui));
        }));

        // Startup: crash reports of the previous run; the MCP server if it was left on.
        // (Not in tests: taking the reports moves this machine's real crash files to `seen/`.)
        if !cfg!(test) {
            if let Ok(reports) = diagnostics::take_crash_reports() {
                lock(&self.st).crash = reports;
            }
        }
        let on = {
            let mut st = lock(&self.st);
            self.mcp(&mut st).enabled
        };
        if on {
            self.mcp_start();
        }
        self.push(ui);
    }

    fn mcp<'a>(&self, st: &'a mut State) -> &'a mut Mcp {
        st.mcp.get_or_insert_with(|| {
            let token = match self.prefs.get(MCP_TOKEN_KEY) {
                Some(t) if is_valid_token(&t) => t,
                _ => {
                    let t = random_token();
                    self.prefs.set(MCP_TOKEN_KEY, &t);
                    t
                }
            };
            let port = self.prefs.get(MCP_PORT_KEY).and_then(|p| p.parse::<u32>().ok()).filter(|p| is_valid_port(*p)).map_or(DEFAULT_MCP_PORT, |p| p as u16);
            Mcp {
                enabled: self.prefs.get(MCP_ENABLED_KEY).as_deref() == Some("true"),
                port,
                writes: self.prefs.get(MCP_WRITES_KEY).as_deref() == Some("true"),
                token,
                redact: parse_redact_fields(self.prefs.get(MCP_REDACT_KEY).as_deref()),
                audit_reads: self.prefs.get(MCP_AUDIT_READS_KEY).as_deref() == Some("true"),
                state: "off",
                error: None,
                activity: Vec::new(),
                connections: 0,
                seq: 0,
            }
        })
    }

    /// Opens the MCP dialog.
    pub fn open_mcp(self: &Arc<Self>) {
        {
            let mut st = lock(&self.st);
            self.mcp(&mut st);
            st.mcp_open = true;
        }
        self.b.with_ui(|ui| {
            let g = ui.global::<ToolsUi>();
            let st = lock(&self.st);
            if let Some(m) = st.mcp.as_ref() {
                g.set_mcp_port(m.port.to_string().into());
                g.set_mcp_writes(m.writes);
                g.set_mcp_redact(fields_to_text(&m.redact).into());
                g.set_mcp_audit_reads(m.audit_reads);
                g.set_mcp_token_shown(false);
            }
            drop(st);
            self.push(ui);
        });
    }

    /// Palette "Toggle MCP server".
    pub fn toggle_mcp(self: &Arc<Self>) {
        let on = {
            let mut st = lock(&self.st);
            !self.mcp(&mut st).enabled
        };
        self.mcp_set_enabled(on);
    }

    fn mcp_set_enabled(self: &Arc<Self>, on: bool) {
        {
            let mut st = lock(&self.st);
            self.mcp(&mut st).enabled = on;
        }
        self.prefs.set(MCP_ENABLED_KEY, if on { "true" } else { "false" });
        if on {
            self.mcp_start();
        } else {
            let (core, me) = (self.b.core.clone(), self.clone());
            {
                let mut st = lock(&self.st);
                let m = self.mcp(&mut st);
                m.seq += 1;
                m.state = "off";
                m.error = None;
            }
            self.b.run(async move { mcp_stop(core.state::<McpServer>()).await }, move |ui, _| me.push(ui));
        }
        self.b.with_ui(|ui| self.push(ui));
    }

    /// Saves the dialog's fields (port, writes, hidden fields, audit reads) and restarts if on.
    fn mcp_apply(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<ToolsUi>();
        let port = g.get_mcp_port().trim().parse::<u32>().ok().filter(|p| is_valid_port(*p));
        let Some(port) = port else {
            if let Some(m) = lock(&self.st).mcp.as_mut() {
                m.error = Some(msg("mcp_port_invalid", &[]));
            }
            self.push(&ui);
            return;
        };
        let redact = fields_from_text(&g.get_mcp_redact());
        let on = {
            let mut st = lock(&self.st);
            let m = self.mcp(&mut st);
            m.port = port as u16;
            m.writes = g.get_mcp_writes();
            m.redact = redact.clone();
            m.audit_reads = g.get_mcp_audit_reads();
            m.error = None;
            self.prefs.set(MCP_PORT_KEY, &m.port.to_string());
            self.prefs.set(MCP_WRITES_KEY, if m.writes { "true" } else { "false" });
            self.prefs.set(MCP_REDACT_KEY, &serde_json::to_string(&redact).unwrap_or_default());
            self.prefs.set(MCP_AUDIT_READS_KEY, if m.audit_reads { "true" } else { "false" });
            m.enabled
        };
        if on {
            self.mcp_start();
        }
        self.push(&ui);
    }

    /// The open sessions MCP clients may see, with each saved connection's MCP access.
    async fn exposed(core: lumio_core::Core, live: Vec<crate::controllers::sessions::SessionInfo>) -> Vec<ExposedSession> {
        let saved = connection::list_connections(core).await.unwrap_or_default();
        live.into_iter()
            .filter(|s| s.live)
            .map(|s| {
                let access = s.conn_id.and_then(|id| saved.iter().find(|c| c.id == id)).map(|c| c.mcp_access.clone()).unwrap_or_else(|| "read".into());
                ExposedSession { id: s.id, label: s.label, environment: s.environment, read_only: s.read_only, access }
            })
            .collect()
    }

    fn mcp_start(self: &Arc<Self>) {
        let (seq, port, token, writes, redact, audit_reads) = {
            let mut st = lock(&self.st);
            let m = self.mcp(&mut st);
            m.seq += 1;
            m.state = "starting";
            m.error = None;
            (m.seq, m.port, m.token.clone(), m.writes, m.redact.clone(), m.audit_reads)
        };
        let me = self.clone();
        let on_activity = Sink::new(move |a: Activity| {
            let me = me.clone();
            let _ = me.b.ui.clone().upgrade_in_event_loop(move |ui| {
                if let Some(m) = lock(&me.st).mcp.as_mut() {
                    let act = McpActivity { tool: a.tool, connection: a.connection, ok: a.ok, ms: a.ms as f64, error: a.error };
                    m.activity = push_activity(&m.activity, act, MAX_ACTIVITY);
                }
                me.push(&ui);
            });
        });
        let live = self.live_sessions();
        let (core, me) = (self.b.core.clone(), self.clone());
        self.b.run(
            async move {
                let sessions = Tools::exposed(core.clone(), live).await;
                let n = sessions.len();
                mcp_set_sessions(sessions, core.state::<McpServer>()).await?;
                let status = mcp_start(core.clone(), port, token, writes, on_activity, Some(redact), Some(audit_reads), core.state::<McpServer>()).await?;
                Ok::<_, lumio_core::error::AppError>((status, n))
            },
            move |ui, res| {
                if let Some(m) = lock(&me.st).mcp.as_mut() {
                    if m.seq != seq {
                        return; // superseded
                    }
                    match res {
                        Ok((s, n)) => {
                            m.state = if s.running { "running" } else { "off" };
                            if let Some(p) = s.port {
                                m.port = p;
                            }
                            m.connections = n;
                        }
                        Err(e) => {
                            m.state = "error";
                            m.error = Some(error_msg(&e));
                        }
                    }
                }
                me.push(ui);
            },
        );
    }

    fn live_sessions(&self) -> Vec<crate::controllers::sessions::SessionInfo> {
        self.sessions.all_sessions().into_iter().filter(|s| s.live).collect()
    }

    /// Keeps the MCP server's session list in step with the open sessions (called every second;
    /// only sends when the list changed).
    pub fn tick(self: &Arc<Self>, _now: Instant) {
        let running = lock(&self.st).mcp.as_ref().is_some_and(|m| m.state == "running");
        if !running {
            return;
        }
        let live = self.live_sessions();
        let key: String = live.iter().map(|s| format!("{}|{}|{}|{};", s.id, s.label, s.environment, s.live)).collect();
        thread_local! { static LAST: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) }; }
        if LAST.with(|l| *l.borrow() == key) {
            return;
        }
        LAST.with(|l| *l.borrow_mut() = key);
        let (core, me) = (self.b.core.clone(), self.clone());
        self.b.run(
            async move {
                let sessions = Tools::exposed(core.clone(), live).await;
                let n = sessions.len();
                let _ = mcp_set_sessions(sessions, core.state::<McpServer>()).await;
                n
            },
            move |ui, n| {
                if let Some(m) = lock(&me.st).mcp.as_mut() {
                    m.connections = n;
                }
                me.push(ui);
            },
        );
    }

    pub fn export_diagnostics(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let initial = super::gridfs::default_download_path(&format!("lumiong-diagnostics-{stamp}.zip"));
        let me = self.clone();
        self.confirm.ask_path(&ui, msg("menu_export_diagnostics", &[]), initial, move |_, path| {
            let (core, keys) = (me.b.core.clone(), me.prefs.keys());
            let p = path.clone();
            me.b.run(async move { diagnostics::export_diagnostics(core, p, keys) }, move |ui, res| match res {
                Ok(()) => toasts::push(ui, ToastLevel::Info, msg("gridfs_download_done", &[&path])),
                Err(e) => toasts::push(ui, ToastLevel::Error, raw(crate::msg::raw_error_text(&e))),
            });
        });
    }

    /// Called at every push (the MCP state may have changed); starts / stops the server tick.
    pub fn set_on_change(&self, f: impl Fn() + Send + Sync + 'static) {
        let _ = self.on_change.set(Box::new(f));
    }

    /// The MCP server is starting or running (its session list follows the live sessions each tick).
    pub fn mcp_busy(&self) -> bool {
        lock(&self.st).mcp.as_ref().is_some_and(|m| matches!(m.state, "starting" | "running"))
    }

    pub fn push(&self, ui: &AppWindow) {
        if let Some(f) = self.on_change.get() {
            f();
        }
        let g = ui.global::<ToolsUi>();
        let st = lock(&self.st);
        let active = self.sessions.active_session().map(|s| s.id);
        let reason = active.and_then(|id| st.decrypt.get(&id).copied()).unwrap_or("");
        g.set_decrypt_reason(reason.into());
        g.set_crash_open(!st.crash.is_empty());
        let lines: Vec<SharedString> = st
            .crash
            .iter()
            .map(|r| {
                let when = chrono::DateTime::from_timestamp_millis(r.created_ms as i64).map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default();
                format!("{when}  {}", r.summary).into()
            })
            .collect();
        g.set_crash_lines(ModelRc::new(VecModel::from(lines)));
        g.set_mcp_open(st.mcp_open);
        if let Some(m) = st.mcp.as_ref() {
            g.set_mcp_enabled(m.enabled);
            g.set_mcp_state(m.state.into());
            g.set_mcp_url(endpoint_url(m.port).into());
            g.set_mcp_error(m.error.clone().unwrap_or_default());
            g.set_mcp_token(m.token.as_str().into());
            g.set_mcp_connections(m.connections as i32);
            let snippets = client_snippets(m.port, &m.token);
            let strings = |f: &dyn Fn(&lumio_domain::mcp::McpSnippet) -> String| {
                ModelRc::new(VecModel::from(snippets.iter().map(|s| SharedString::from(f(s))).collect::<Vec<_>>()))
            };
            g.set_mcp_clients(strings(&|s| s.label.to_string()));
            g.set_mcp_snippets(strings(&|s| s.text.clone()));
            g.set_mcp_snippets_masked(strings(&|s| mask_token(&s.text, &m.token)));
            let rows: Vec<TableRow> = m
                .activity
                .iter()
                .map(|a| {
                    let tool = if a.ok { a.tool.clone() } else { format!("× {} {}", a.tool, a.error.clone().unwrap_or_default()) };
                    row(vec![tool, a.connection.clone().unwrap_or_default(), format!("{}", a.ms as u64)], false, false, false)
                })
                .collect();
            g.set_mcp_activity(ModelRc::new(VecModel::from(rows)));
        }
    }
}

/// A setup snippet with every occurrence of the access token replaced by 12 "•".
pub fn mask_token(text: &str, token: &str) -> String {
    if token.is_empty() {
        return text.to_string();
    }
    text.replace(token, &"•".repeat(12))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn snippets_hide_the_token_until_shown() {
        assert_eq!(mask_token("Bearer abc123 x abc123", "abc123"), "Bearer •••••••••••• x ••••••••••••");
        assert_eq!(mask_token("Bearer x", ""), "Bearer x");
    }

    #[test]
    fn crash_report_text_reads_each_file_or_falls_back_to_its_summary() {
        let r = |file: &str, summary: &str| CrashReport { file: file.into(), created_ms: 0, summary: summary.into() };
        let reports = [r("a.txt", "boom A"), r("missing.txt", "boom B")];
        let text = crash_report_text(&reports, |f| (f == "a.txt").then(|| "full A".to_string()));
        assert_eq!(text, "full A\n\n----\n\nboom B");
        assert_eq!(crash_report_text(&[], |_| None), "");
    }

    #[test]
    fn decrypt_events_raise_and_clear_the_banner() {
        let ev = |name: &str, payload| CoreEvent { name: name.into(), payload };
        assert_eq!(
            decrypt_event(&ev("csfle-decrypt-unavailable", json!({ "sessionId": "s1", "reason": "key not found" }))),
            Some(("s1".into(), Some("key not found".into())))
        );
        assert_eq!(decrypt_event(&ev("csfle-decrypt-ok", json!({ "sessionId": "s1" }))), Some(("s1".into(), None)));
        assert_eq!(decrypt_event(&ev("other", json!({ "sessionId": "s1" }))), None);
        assert_eq!(decrypt_event(&ev("csfle-decrypt-ok", json!({}))), None);
    }

    #[test]
    fn tokens_come_from_os_randomness_and_are_valid() {
        let a = random_token();
        assert!(is_valid_token(&a), "{a}");
        assert_ne!(a, random_token());
    }
}

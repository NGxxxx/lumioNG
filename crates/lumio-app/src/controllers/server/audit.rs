//! Audit log dialog (port of `audit.svelte.ts` + `AuditLogView.svelte`): which environments are audited
//! (pushed to the core at startup and on change, prefs key `audit-scope`), the entries of a
//! period / environment, the hash-chain check and the export to a typed path. Opened from
//! Tools > Audit log (`ShellUi.modal == "audit"`); nothing is kept while it is closed.

use std::sync::{Arc, Mutex};

use lumio_core::audit::{AuditEntry, AuditScope as CoreScope};
use lumio_core::services::audit::{audit_export, audit_query, audit_set_scope, audit_verify};
use lumio_core::state::AppState;
use lumio_domain::audit::{connection_labels, filter_by_connection, filter_text, parse_audit_scope, range_bounds, AuditRange, AuditScope, AUDIT_RANGES, AUDIT_SCOPES};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::confirm::Confirm;
use super::host::row;
use crate::bridge::{lock, Bridge};
use crate::controllers::now_ms;
use crate::controllers::toasts;
use crate::msg::{error_msg, msg, raw_error_text};
use crate::prefs::Prefs;
use crate::{AppWindow, AuditUi, Msg, TableRow, ToastLevel};

const SCOPE_KEY: &str = "audit-scope";
/// Environment filter choices (index 0 = any).
const ENVS: [&str; 4] = ["", "prod", "staging", "dev"];

pub fn core_scope(s: AuditScope) -> CoreScope {
    match s {
        AuditScope::Prod => CoreScope::Prod,
        AuditScope::StagingProd => CoreScope::StagingProd,
        AuditScope::All => CoreScope::All,
    }
}

fn local(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default()
}

/// One table row of an entry.
pub fn entry_cells(e: &AuditEntry) -> Vec<String> {
    let result = if e.ok { "OK".to_string() } else { format!("× {}", e.error.clone().unwrap_or_default()) };
    vec![
        local(e.ts),
        e.os_user.clone(),
        e.session_label.clone(),
        e.op.clone(),
        e.ns.clone(),
        filter_text(e.filter_redacted.as_ref()),
        e.count.map(|c| c.to_string()).unwrap_or_default(),
        result,
        e.source.clone(),
    ]
}

struct State {
    scope: AuditScope,
    range: AuditRange,
    env: usize,
    /// Connection label filter ("" = all connections).
    connection: String,
    entries: Vec<AuditEntry>,
    loading: bool,
    error: Option<Msg>,
    verify: Option<(Msg, bool)>,
    generation: u64,
}

pub struct Audit {
    b: Bridge,
    prefs: Arc<Prefs>,
    confirm: Arc<Confirm>,
    st: Mutex<State>,
}

impl Audit {
    pub fn new(b: Bridge, prefs: Arc<Prefs>, confirm: Arc<Confirm>) -> Arc<Audit> {
        let scope = parse_audit_scope(prefs.get(SCOPE_KEY).as_deref());
        let st = State { scope, range: AuditRange::Week, env: 0, connection: String::new(), entries: Vec::new(), loading: false, error: None, verify: None, generation: 0 };
        Arc::new(Audit { b, prefs, confirm, st: Mutex::new(st) })
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<AuditUi>();
        let me = self.clone();
        g.on_set_scope(move |i| {
            let s = AUDIT_SCOPES[i.clamp(0, 2) as usize];
            lock(&me.st).scope = s;
            me.prefs.set(SCOPE_KEY, s.as_str());
            me.push_scope();
            me.b.with_ui(|ui| me.push(ui));
        });
        let me = self.clone();
        g.on_set_range(move |i| {
            lock(&me.st).range = AUDIT_RANGES[i.clamp(0, 3) as usize];
            me.load();
        });
        let me = self.clone();
        g.on_set_env(move |i| {
            lock(&me.st).env = i.clamp(0, 3) as usize;
            me.load();
        });
        let me = self.clone();
        g.on_set_connection(move |i| {
            {
                let mut st = lock(&me.st);
                let labels = connection_labels(&st.entries, |e| e.session_label.as_str());
                st.connection = usize::try_from(i - 1).ok().and_then(|i| labels.get(i).cloned()).unwrap_or_default();
            }
            me.b.with_ui(|ui| me.push(ui));
        });
        let me = self.clone();
        g.on_opened(move || me.open_dialog());
        let me = self.clone();
        g.on_closed(move || me.close());
        let me = self.clone();
        g.on_refresh(move || me.load());
        let me = self.clone();
        g.on_verify_chain(move || me.verify());
        let me = self.clone();
        g.on_export(move || me.export());
        // The core audits PROD only until told otherwise.
        self.push_scope();
    }

    fn push_scope(&self) {
        let scope = core_scope(lock(&self.st).scope);
        let _ = audit_set_scope(scope, self.b.core.state::<AppState>());
    }

    /// The dialog opened: loads the period chosen last (0.6.0 loads on mount).
    pub fn open_dialog(self: &Arc<Self>) {
        lock(&self.st).verify = None;
        self.load();
    }

    /// The dialog was dismissed: drops the entries and ignores a load still in flight.
    pub fn close(&self) {
        {
            let mut st = lock(&self.st);
            st.generation += 1;
            st.loading = false;
            st.entries = Vec::new();
            st.error = None;
            st.verify = None;
        }
        self.b.with_ui(|ui| self.push(ui));
    }

    fn load(self: &Arc<Self>) {
        let (from, to, env, generation) = {
            let mut st = lock(&self.st);
            st.loading = true;
            st.error = None;
            st.generation += 1;
            let (from, to) = range_bounds(st.range, now_ms());
            (from, to, ENVS[st.env], st.generation)
        };
        self.b.with_ui(|ui| self.push(ui));
        let (core, me) = (self.b.core.clone(), self.clone());
        let env = (!env.is_empty()).then(|| env.to_string());
        self.b.run(async move { audit_query(from, to, env, core.state::<AppState>()).await }, move |ui, res| {
            {
                let mut st = lock(&me.st);
                if st.generation != generation {
                    return;
                }
                st.loading = false;
                match res {
                    Ok(e) => st.entries = e,
                    Err(e) => st.error = Some(error_msg(&e)),
                }
            }
            me.push(ui);
        });
    }

    fn verify(self: &Arc<Self>) {
        let (core, me) = (self.b.core.clone(), self.clone());
        self.b.run(async move { audit_verify(core.state::<AppState>()).await }, move |ui, res| {
            let v = match res {
                // Half-written lines left by a crash are not tampering: reported instead of the count.
                Ok(r) if r.ok && !r.torn.is_empty() => (msg("audit_verify_torn", &[&r.torn.len().to_string()]), true),
                Ok(r) if r.ok => (msg("audit_verify_ok", &[&r.lines.to_string(), &r.files.to_string()]), true),
                Ok(r) => (msg("audit_verify_broken", &[r.broken_file.as_deref().unwrap_or_default(), &r.broken_line.map(|l| l.to_string()).unwrap_or_default()]), false),
                Err(e) => (error_msg(&e), false),
            };
            lock(&me.st).verify = Some(v);
            me.push(ui);
        });
    }

    fn export(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let stamp = chrono::Local::now().format("%Y%m%d");
        let initial = super::gridfs::default_download_path(&format!("lumiong-audit-{stamp}.jsonl"));
        let me = self.clone();
        self.confirm.ask_path(&ui, msg("audit_export", &[]), initial, move |_, path| {
            let core = me.b.core.clone();
            me.b.run(async move { audit_export(path, core.state::<AppState>()).await }, |ui, res| match res {
                Ok(n) => toasts::push(ui, ToastLevel::Info, msg("audit_exported", &[&n.to_string()])),
                Err(e) => toasts::push(ui, ToastLevel::Error, msg("audit_export_failed", &[&raw_error_text(&e)])),
            });
        });
    }

    pub fn push(&self, ui: &AppWindow) {
        let g = ui.global::<AuditUi>();
        let st = lock(&self.st);
        g.set_scope(AUDIT_SCOPES.iter().position(|s| *s == st.scope).unwrap_or(0) as i32);
        g.set_range(AUDIT_RANGES.iter().position(|r| *r == st.range).unwrap_or(1) as i32);
        g.set_env(st.env as i32);
        g.set_loading(st.loading);
        g.set_error(st.error.clone().unwrap_or_default());
        let (v, ok) = st.verify.clone().unwrap_or_default();
        g.set_verify(v);
        g.set_verify_ok(ok);
        let labels = connection_labels(&st.entries, |e| e.session_label.as_str());
        let mut choices: Vec<SharedString> = vec![crate::msg::text_now(&ui.get_language_key(), "audit_connection_any", &[]).into()];
        choices.extend(labels.iter().map(|l| SharedString::from(l.as_str())));
        g.set_connections(ModelRc::new(VecModel::from(choices)));
        g.set_connection(labels.iter().position(|l| *l == st.connection).map_or(0, |i| i as i32 + 1));
        let rows: Vec<TableRow> = filter_by_connection(&st.entries, &st.connection, |e| e.session_label.as_str()).into_iter().map(|e| row(entry_cells(e), !e.ok, false, false)).collect();
        g.set_rows(ModelRc::new(VecModel::from(rows)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_map_one_to_one_onto_the_core() {
        assert_eq!(core_scope(AuditScope::Prod), CoreScope::Prod);
        assert_eq!(core_scope(AuditScope::StagingProd), CoreScope::StagingProd);
        assert_eq!(core_scope(AuditScope::All), CoreScope::All);
    }

    #[test]
    fn entry_rows_show_failures_and_redacted_filters() {
        let mut e = AuditEntry::new("ui", "deleteMany", "shop.orders");
        e.filter_redacted = Some(serde_json::json!({ "name": "<str:4>" }));
        e.count = Some(3);
        e.ok = false;
        e.error = Some("denied".into());
        let c = entry_cells(&e);
        assert_eq!(c[3], "deleteMany");
        assert!(c[5].contains("<str:4>"));
        assert_eq!(c[6], "3");
        assert_eq!(c[7], "× denied");
    }
}

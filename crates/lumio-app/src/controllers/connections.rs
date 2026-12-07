//! Saved connections, the session manager and the Welcome tab (port of
//! `legacy/web/src/lib/stores/connections.svelte.ts`, `SessionManager.svelte`, `SessionList.svelte`,
//! `WelcomePane.svelte`, `TestConnectionDialog.svelte`). The form values live in `ConnUi.form`
//! (`crate::conn_form` reads and writes them); this controller owns the saved list and the flows:
//! connect, save (with the vault retry), duplicate, delete, test + diagnosis, paste-to-fill.

use std::sync::{Arc, Mutex};

use lumio_core::error::AppError;
use lumio_core::registry::{ConnectionInput, SavedConnection};
use lumio_core::services::{connection, diagnose};
use lumio_domain::connection_diag::{describe_diag_step, diagnosis_verdict, DiagStep};
use lumio_domain::connuri::{parse_uri, AuthMethod};
use lumio_domain::environment::suggest_environment;
use lumio_domain::recency::{relative_parts, sort_by_recency, RelativeUnit};
use lumio_domain::secret::obfuscate;
use lumio_domain::vault::{vault_refusal, VaultRefusal};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::sessions::{parse_color, Sessions};
use super::toasts;
use super::vault::Vault;
use crate::bridge::{lock, Bridge};
use crate::conn_form::{self, ConnectRequest};
use crate::msg::{error_msg, friendly_msg, msg, raw};
use crate::{AppWindow, ConnForm, ConnUi, DiagRow, Msg, SavedRow, ToastLevel};

/// Recent connections on the Welcome tab.
const RECENT_LIMIT: usize = 6;

/// "Last connected" as a message (legacy used `Intl.RelativeTimeFormat`, which has no Slint
/// counterpart: short unit forms avoid plural rules; a future time — clock skew — reads "just now").
pub fn last_connected_msg(at: Option<i64>, now: i64) -> Msg {
    let Some(at) = at else { return msg("session_manager_last_never", &[]) };
    let p = relative_parts(at, now);
    let n = (-p.value).to_string();
    if p.value >= 0 {
        return msg("app_rel_now", &[]);
    }
    match p.unit {
        RelativeUnit::Second => msg("app_rel_now", &[]),
        RelativeUnit::Minute => msg("app_rel_minutes", &[&n]),
        RelativeUnit::Hour => msg("app_rel_hours", &[&n]),
        RelativeUnit::Day => msg("app_rel_days", &[&n]),
        RelativeUnit::Month => msg("app_rel_months", &[&n]),
        RelativeUnit::Year => msg("app_rel_years", &[&n]),
    }
}

/// Legacy SessionList filter: case-insensitive substring of label or host.
pub fn matches_filter(c: &SavedConnection, filter: &str) -> bool {
    let f = filter.trim().to_lowercase();
    f.is_empty() || c.label.to_lowercase().contains(&f) || c.host.to_lowercase().contains(&f)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

pub fn saved_row(c: &SavedConnection, now: i64) -> SavedRow {
    let color = parse_color(&c.color);
    SavedRow {
        id: c.id as i32,
        label: c.label.as_str().into(),
        host: if c.ssh_enabled { format!("{} ⇢ ssh {}", c.host, c.ssh_host).into() } else { c.host.as_str().into() },
        env: c.environment.as_str().into(),
        color: color.unwrap_or_default(),
        has_color: color.is_some(),
        last: last_connected_msg(c.last_connected_at, now),
    }
}

/// A saved entry of the pre-structured format (raw `uri`, no host) as a structured input
/// (legacy lazy migration in `load()`).
fn migrated_input(c: &SavedConnection, uri: &str) -> ConnectionInput {
    let parsed = parse_uri(uri);
    let p = parsed.profile;
    let pw = matches!(p.auth_method, AuthMethod::Password | AuthMethod::Ldap | AuthMethod::Aws);
    ConnectionInput {
        label: c.label.clone(),
        scheme: p.scheme.as_str().into(),
        host: p.host.clone(),
        port: p.port.and_then(|v| u16::try_from(v).ok()),
        auth_method: p.auth_method.as_str().into(),
        user: p.user.clone(),
        password_enc: if pw { obfuscate(&parsed.password) } else { String::new() },
        auth_source: p.auth_source.clone(),
        replica_set: p.replica_set.clone(),
        tls: p.tls,
        extra_options: p.extra_options.clone(),
        read_only: false,
        tls_certificate_key_file: p.tls_certificate_key_file.clone(),
        tls_certificate_key_file_password_enc: obfuscate(&parsed.cert_key_password),
        ssh_enabled: false,
        ssh_host: String::new(),
        ssh_port: 22,
        ssh_user: String::new(),
        ssh_auth_method: "password".into(),
        ssh_password_enc: String::new(),
        ssh_private_key_path: String::new(),
        ssh_passphrase_enc: String::new(),
        ssh_local_port: None,
        environment: String::new(),
        color: String::new(),
        mcp_access: lumio_core::registry::MCP_ACCESS_READ.into(),
        proxy_type: "none".into(),
        proxy_host: String::new(),
        proxy_port: None,
        proxy_user: String::new(),
        proxy_password_enc: String::new(),
        aws_session_token_enc: String::new(),
        gssapi_service_name: String::new(),
        gssapi_service_realm: String::new(),
        gssapi_canonicalize: String::new(),
        oidc_mode: p.oidc_mode.map(|m| m.as_str().to_string()).unwrap_or_default(),
        oidc_environment: p.oidc_environment.map(|m| m.as_str().to_string()).unwrap_or_default(),
        oidc_token_resource: p.oidc_token_resource.clone().unwrap_or_default(),
    }
}

#[derive(Default)]
struct State {
    /// Sorted by recency (legacy `sortedList`).
    list: Vec<SavedConnection>,
    filter: String,
    selected: Option<u32>,
    editing: Option<u32>,
    /// Form before the last paste-to-fill, for Undo.
    before_fill: Option<ConnForm>,
    generation: i32,
    /// Ignores a diagnosis that finished after its dialog was closed and reopened.
    test_run: u64,
}

pub struct Connections {
    b: Bridge,
    sessions: Arc<Sessions>,
    vault: Arc<Vault>,
    st: Mutex<State>,
}

fn none_if_negative(id: i32) -> Option<u32> {
    u32::try_from(id).ok()
}

impl Connections {
    pub fn new(b: Bridge, sessions: Arc<Sessions>, vault: Arc<Vault>) -> Arc<Connections> {
        Arc::new(Connections { b, sessions, vault, st: Mutex::new(State::default()) })
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<ConnUi>();
        g.set_form(conn_form::cleared());
        g.set_secret_storage(connection::secret_storage().into());

        macro_rules! on {
            ($setter:ident, |$me:ident $(, $arg:ident)*| $body:expr) => {{
                let $me = self.clone();
                g.$setter(move |$($arg),*| $body);
            }};
        }
        on!(on_filter_changed, |me, f| me.set_filter(f.to_string()));
        on!(on_select, |me, id| me.select(none_if_negative(id)));
        on!(on_open_row, |me, id| {
            me.select(none_if_negative(id));
            me.open();
        });
        on!(on_new_connection, |me| me.select(None));
        on!(on_save, |me| me.save(false, 0));
        on!(on_save_without_password, |me| me.save(true, 0));
        on!(on_duplicate, |me, label| me.duplicate(label));
        on!(on_delete_selected, |me| me.ask_delete());
        on!(on_confirm_delete, |me| me.confirm_delete());
        on!(on_test, |me| me.test());
        on!(on_diagnose, |me| me.diagnose());
        on!(on_open, |me| me.open());
        on!(on_close_manager, |me| me.close_manager());
        on!(on_apply_uri, |me, text| me.apply_uri(&text));
        on!(on_undo_fill, |me| me.undo_fill());
        on!(on_forget_host_key, |me| me.forget_host_key());
        on!(on_uri_copied, |me| me.b.with_ui(|ui| toasts::push(ui, ToastLevel::Info, msg("conn_uri_copied", &[]))));
        on!(on_welcome_connect_saved, |me, id| me.welcome_connect_saved(none_if_negative(id)));
        on!(on_welcome_connect_uri, |me, text| me.welcome_connect_uri(text.to_string()));
        let weak = ui.as_weak();
        g.on_form_uri(move |with_password| {
            weak.upgrade().map(|ui| conn_form::form_uri(&ui.global::<ConnUi>().get_form(), with_password).into()).unwrap_or_default()
        });
        g.on_suggest_env(|label, host| suggest_environment(&label, &host).map(|e| e.as_str()).unwrap_or_default().into());

        // A saved connection was connected: stamp it (non-critical; never blocks the connect).
        let me = self.clone();
        self.sessions.set_on_connected(move |_, id| {
            let (core, me2) = (me.b.core.clone(), me.clone());
            me.b.run(async move { connection::touch_connection(core, id).await }, move |ui, res| {
                if let Ok(list) = res {
                    me2.set_list(ui, list);
                }
            });
        });
        // Unlocking (or erasing) the vault changes which passwords the saved connections carry.
        let me = self.clone();
        self.vault.on_changed(move |_| me.load());

        self.push(ui);
        self.load();
    }

    // ---- list ---------------------------------------------------------------------------------

    /// Reads the saved connections, migrating entries of the pre-structured format.
    pub fn load(self: &Arc<Self>) {
        let (core, me) = (self.b.core.clone(), self.clone());
        self.b.run(
            async move {
                let fetched = connection::list_connections(core.clone()).await?;
                let mut result = fetched.clone();
                let mut need_password = Vec::new();
                let mut error = None;
                for c in &fetched {
                    let Some(uri) = c.uri.as_deref().filter(|_| c.host.is_empty()) else { continue };
                    let input = migrated_input(c, uri);
                    match connection::save_connection(core.clone(), Some(c.id), input.clone(), None).await {
                        Ok(list) => result = list,
                        Err(e) if is_vault_refusal(&e).is_some() => {
                            // No usable vault for the password parsed from the URI: keep the connection, drop the password.
                            match connection::save_connection(core.clone(), Some(c.id), conn_form::without_secrets(&input), None).await {
                                Ok(list) => {
                                    result = list;
                                    need_password.push(c.label.clone());
                                }
                                Err(e2) => error = Some(error_msg(&e2)),
                            }
                        }
                        Err(e) => error = Some(error_msg(&e)),
                    }
                }
                Ok::<_, AppError>((result, need_password, error))
            },
            move |ui, res| match res {
                Ok((list, need_password, error)) => {
                    me.set_list(ui, list);
                    if let Some(e) = error {
                        ui.global::<ConnUi>().set_error(e);
                    }
                    if !need_password.is_empty() {
                        toasts::push(ui, ToastLevel::Error, msg("vault_migration_reenter", &[&need_password.join(", ")]));
                    }
                }
                Err(e) => ui.global::<ConnUi>().set_error(msg("app_saved_load_failed", &[&error_msg(&e).arg])),
            },
        );
    }

    pub(crate) fn set_list(&self, ui: &AppWindow, list: Vec<SavedConnection>) {
        lock(&self.st).list = sort_by_recency(&list, |c| c.last_connected_at);
        self.push(ui);
    }

    fn set_filter(&self, f: String) {
        lock(&self.st).filter = f;
        self.b.with_ui(|ui| self.push(ui));
    }

    /// Pushes the manager rows, the Welcome recent list and the selection. UI thread only.
    fn push(&self, ui: &AppWindow) {
        let st = lock(&self.st);
        let now = now_ms();
        let rows: Vec<SavedRow> = st.list.iter().filter(|c| matches_filter(c, &st.filter)).map(|c| saved_row(c, now)).collect();
        let recent: Vec<SavedRow> = st.list.iter().take(RECENT_LIMIT).map(|c| saved_row(c, now)).collect();
        let g = ui.global::<ConnUi>();
        g.set_rows(ModelRc::new(VecModel::from(rows)));
        g.set_recent(ModelRc::new(VecModel::from(recent)));
        g.set_list_empty(st.list.is_empty());
        g.set_selected_id(st.selected.map_or(-1, |i| i as i32));
        g.set_editing_id(st.editing.map_or(-1, |i| i as i32));
    }

    // ---- form ---------------------------------------------------------------------------------

    /// Loads `form` as a different connection: resets the paste note, errors and local form state.
    fn show_form(&self, ui: &AppWindow, form: ConnForm) {
        let generation = {
            let mut st = lock(&self.st);
            st.before_fill = None;
            st.generation += 1;
            st.generation
        };
        let g = ui.global::<ConnUi>();
        g.set_form(form);
        g.set_form_generation(generation);
        g.set_form_error(Msg::default());
        g.set_error(Msg::default());
        g.set_connect_error(Msg::default());
        g.set_offer_save_without_password(false);
        g.set_filled(-1);
        g.set_uri_error(false);
        g.set_forgot_host_key(false);
        self.push(ui);
    }

    /// Selects a saved connection (its values fill the form) or, with `None`, starts a new one.
    fn select(&self, id: Option<u32>) {
        let form = {
            let mut st = lock(&self.st);
            let saved = id.and_then(|id| st.list.iter().find(|c| c.id == id).cloned());
            st.selected = saved.as_ref().map(|c| c.id);
            st.editing = st.selected;
            saved.map(|c| conn_form::from_saved(&c)).unwrap_or_else(conn_form::cleared)
        };
        self.b.with_ui(|ui| self.show_form(ui, form));
    }

    fn apply_uri(&self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        self.b.with_ui(|ui| {
            let g = ui.global::<ConnUi>();
            let mut form = g.get_form();
            let before = form.clone();
            match conn_form::fill_from_uri(&mut form, text) {
                Some(n) => {
                    lock(&self.st).before_fill = Some(before);
                    g.set_form(form);
                    g.set_uri_error(false);
                    g.set_filled(n as i32);
                }
                None => {
                    g.set_uri_error(true);
                    g.set_filled(-1);
                }
            }
        });
    }

    /// Restores what the last paste changed: label, connection fields and URI secrets.
    fn undo_fill(&self) {
        let Some(before) = lock(&self.st).before_fill.take() else { return };
        self.b.with_ui(|ui| {
            let g = ui.global::<ConnUi>();
            let mut f = g.get_form();
            f.label = before.label.clone();
            conn_form::load_profile(&mut f, &conn_form::profile(&before));
            f.port = before.port.clone();
            f.proxy_port = before.proxy_port.clone();
            f.password = before.password.clone();
            f.tls_cert_password = before.tls_cert_password.clone();
            f.proxy_password = before.proxy_password.clone();
            f.aws_session_token = before.aws_session_token.clone();
            g.set_form(f);
            g.set_filled(-1);
        });
    }

    /// "Duplicate": the form becomes a new, unsaved connection labelled `label` (the window builds
    /// "{label} (copy)" in the UI language); Save stores it.
    fn duplicate(&self, label: SharedString) {
        if lock(&self.st).selected.is_none() {
            return;
        }
        self.b.with_ui(|ui| {
            let mut form = ui.global::<ConnUi>().get_form();
            form.label = label;
            {
                let mut st = lock(&self.st);
                st.selected = None;
                st.editing = None;
            }
            self.show_form(ui, form);
        });
    }

    fn forget_host_key(&self) {
        let form = self.b.ui.upgrade().map(|ui| ui.global::<ConnUi>().get_form());
        let Some(form) = form else { return };
        let port = conn_form::parse_port(&form.ssh_port).and_then(|p| u16::try_from(p).ok()).unwrap_or(22);
        let (core, host) = (self.b.core.clone(), form.ssh_host.to_string());
        self.b.run(async move { connection::forget_ssh_host_key(core, host, port) }, |ui, res| {
            let g = ui.global::<ConnUi>();
            match res {
                Ok(()) => g.set_forgot_host_key(true),
                Err(e) => g.set_error(error_msg(&e)),
            }
        });
    }

    // ---- save / delete ------------------------------------------------------------------------

    /// Legacy `doSave`. Without a keychain core refuses a secret the vault cannot seal: set the vault
    /// up / unlock it, then retry (at most twice); if the user backs out, offer saving without password.
    fn save(self: &Arc<Self>, without_password: bool, attempt: u32) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<ConnUi>();
        let form = g.get_form();
        if let Err(e) = conn_form::validate_save(&form, without_password) {
            g.set_form_error(conn_form::plan_error_msg(&e));
            return;
        }
        g.set_form_error(Msg::default());
        g.set_error(Msg::default());
        g.set_offer_save_without_password(false);
        let input = if without_password { conn_form::without_secrets(&conn_form::to_input(&form)) } else { conn_form::to_input(&form) };
        let (editing, previous): (Option<u32>, Vec<u32>) = {
            let st = lock(&self.st);
            (st.editing, st.list.iter().map(|c| c.id).collect())
        };
        let saved_label = if form.label.trim().is_empty() { input.label.clone() } else { form.label.trim().to_string() };
        let (core, me) = (self.b.core.clone(), self.clone());
        self.b.run(
            async move { connection::save_connection(core, editing, input, Some(without_password)).await },
            move |ui, res| {
                let g = ui.global::<ConnUi>();
                match res {
                    Ok(list) => {
                        {
                            let mut st = lock(&me.st);
                            if st.editing.is_none() {
                                st.editing = list.iter().find(|c| !previous.contains(&c.id)).map(|c| c.id);
                            }
                            st.selected = st.editing;
                        }
                        me.set_list(ui, list);
                        if without_password {
                            let mut f = g.get_form();
                            conn_form::clear_secrets(&mut f);
                            g.set_form(f);
                        }
                        toasts::push(ui, ToastLevel::Info, msg("session_manager_saved", &[&saved_label]));
                        if without_password {
                            toasts::push(ui, ToastLevel::Info, msg("vault_saved_without_password", &[]));
                        }
                    }
                    Err(e) => {
                        let Some(refusal) = is_vault_refusal(&e) else {
                            g.set_error(error_msg(&e));
                            return;
                        };
                        if refusal != VaultRefusal::VaultSealFailed && attempt < 2 && !without_password {
                            let me2 = me.clone();
                            me.vault.ensure(ui, refusal == VaultRefusal::VaultUninitialized, move |ui, ok| {
                                if ok {
                                    me2.save(false, attempt + 1);
                                } else {
                                    let g = ui.global::<ConnUi>();
                                    g.set_error(msg("vault_save_refused", &[]));
                                    g.set_offer_save_without_password(true);
                                }
                            });
                            return;
                        }
                        g.set_error(msg("vault_save_refused", &[]));
                        g.set_offer_save_without_password(!without_password);
                    }
                }
            },
        );
    }

    fn ask_delete(&self) {
        let label = {
            let st = lock(&self.st);
            st.selected.and_then(|id| st.list.iter().find(|c| c.id == id)).map(|c| c.label.clone())
        };
        let Some(label) = label else { return };
        self.b.with_ui(|ui| {
            let g = ui.global::<ConnUi>();
            g.set_confirm_delete_label(label.into());
            g.set_confirm_delete_open(true);
        });
    }

    fn confirm_delete(self: &Arc<Self>) {
        self.b.with_ui(|ui| ui.global::<ConnUi>().set_confirm_delete_open(false));
        let Some(id) = lock(&self.st).selected else { return };
        let (core, me) = (self.b.core.clone(), self.clone());
        self.b.run(async move { connection::delete_connection(core, id).await }, move |ui, res| match res {
            Ok(list) => {
                me.set_list(ui, list);
                if lock(&me.st).selected == Some(id) {
                    me.select(None);
                }
            }
            Err(e) => ui.global::<ConnUi>().set_error(error_msg(&e)),
        });
    }

    // ---- test / diagnose ----------------------------------------------------------------------

    fn test(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<ConnUi>();
        let form = g.get_form();
        let run = {
            let mut st = lock(&self.st);
            st.test_run += 1;
            st.test_run
        };
        g.set_diag_running(false);
        g.set_diag_finished(false);
        g.set_diag_error(Msg::default());
        g.set_diag_steps(ModelRc::default());
        if let Err(e) = conn_form::validate_connect(&form) {
            g.set_test_ok(false);
            g.set_test_message(conn_form::plan_error_msg(&e));
            g.set_can_diagnose(false);
            g.set_test_open(true);
            return;
        }
        g.set_testing(true);
        let editing = lock(&self.st).editing;
        let (uri, ssh, proxy) = (conn_form::current_uri(&form), conn_form::ssh_config(&form), conn_form::http_proxy(&form));
        let (core, me) = (self.b.core.clone(), self.clone());
        self.b.run(async move { connection::test_connection(core, uri, ssh, proxy, editing).await }, move |ui, res| {
            let g = ui.global::<ConnUi>();
            g.set_testing(false);
            if lock(&me.st).test_run != run {
                return;
            }
            match res {
                Ok(()) => {
                    g.set_test_ok(true);
                    g.set_test_message(msg("session_manager_test_ok", &[]));
                    g.set_can_diagnose(false);
                }
                Err(e) => {
                    let message = serde_json::to_value(&e).ok().and_then(|v| v.get("message").and_then(|m| m.as_str()).map(str::to_owned));
                    let message = message.unwrap_or_else(|| error_msg(&e).arg.to_string());
                    let key = if matches!(e, AppError::SshTunnel(_)) { "session_manager_test_fail_ssh" } else { "session_manager_test_fail_mongo" };
                    g.set_test_ok(false);
                    g.set_test_message(msg(key, &[&message]));
                    g.set_can_diagnose(true);
                }
            }
            g.set_test_open(true);
        });
    }

    /// Step-by-step diagnosis of the form's connection (after a failed test).
    fn diagnose(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<ConnUi>();
        let form = g.get_form();
        g.set_diag_running(true);
        g.set_diag_finished(false);
        g.set_diag_error(Msg::default());
        let run = lock(&self.st).test_run;
        let (uri, ssh, proxy) = (conn_form::current_uri(&form), conn_form::ssh_config(&form), conn_form::any_proxy(&form));
        let (core, me) = (self.b.core.clone(), self.clone());
        self.b.run(async move { diagnose::diagnose_connection(core, uri, ssh, proxy).await }, move |ui, res| {
            if lock(&me.st).test_run != run {
                return;
            }
            let g = ui.global::<ConnUi>();
            g.set_diag_running(false);
            match res {
                Ok(steps) => {
                    let steps: Vec<DiagStep> = steps.into_iter().map(|s| DiagStep { step: s.step, ok: s.ok, ms: s.ms, detail: s.detail }).collect();
                    g.set_diag_steps(ModelRc::new(VecModel::from(diag_rows(&steps))));
                    g.set_diag_all_passed(diagnosis_verdict(&steps).is_none());
                    g.set_diag_finished(true);
                }
                Err(e) => g.set_diag_error(error_msg(&e)),
            }
        });
    }

    // ---- connect ------------------------------------------------------------------------------

    /// Legacy `onConnected`: a saved connection's secrets are sealed while the vault is locked, so ask
    /// for the master password first.
    fn connect(&self, req: ConnectRequest, done: impl FnOnce(&AppWindow, bool) + Send + 'static) {
        if req.conn_id.is_some() {
            if let Some(ui) = self.b.ui.upgrade() {
                if self.vault.blocks_connect(&ui) {
                    done(&ui, false);
                    return;
                }
            }
        }
        self.sessions.focus_or_open(req, done);
    }

    /// The session manager's Open (and double-click on a row).
    fn open(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<ConnUi>();
        let form = g.get_form();
        if form.host.trim().is_empty() {
            return;
        }
        let editing = lock(&self.st).editing;
        let req = match conn_form::connect_request(&form, editing) {
            Ok(r) => r,
            Err(e) => {
                g.set_error(conn_form::plan_error_msg(&e));
                return;
            }
        };
        g.set_error(Msg::default());
        g.set_connect_error(Msg::default());
        g.set_connecting(true);
        self.connect(req, |ui, ok| {
            let g = ui.global::<ConnUi>();
            g.set_connecting(false);
            if ok {
                g.set_manager_open(false);
            } else {
                g.set_connect_error(msg("session_manager_connect_failed", &[]));
            }
        });
    }

    fn close_manager(&self) {
        self.b.with_ui(|ui| ui.global::<ConnUi>().set_manager_open(false));
    }

    fn welcome_connect_saved(self: &Arc<Self>, id: Option<u32>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<ConnUi>();
        if g.get_welcome_busy() != -1 {
            return;
        }
        let saved = id.and_then(|id| lock(&self.st).list.iter().find(|c| c.id == id).cloned());
        let Some(c) = saved else { return };
        match conn_form::saved_request(&c) {
            Ok(req) => self.welcome_connect(req, c.id as i32),
            Err(e) => g.set_welcome_error(conn_form::plan_error_msg(&e)),
        }
    }

    fn welcome_connect_uri(self: &Arc<Self>, text: String) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<ConnUi>();
        if g.get_welcome_busy() != -1 || text.trim().is_empty() {
            return;
        }
        let mut form = conn_form::cleared();
        if conn_form::fill_from_uri(&mut form, &text).is_none() {
            g.set_welcome_error(msg("welcome_paste_invalid", &[]));
            return;
        }
        match conn_form::connect_request(&form, None) {
            Ok(req) => self.welcome_connect(req, -2),
            Err(e) => g.set_welcome_error(conn_form::plan_error_msg(&e)),
        }
    }

    fn welcome_connect(&self, req: ConnectRequest, busy: i32) {
        self.b.with_ui(|ui| {
            let g = ui.global::<ConnUi>();
            g.set_welcome_error(Msg::default());
            g.set_welcome_busy(busy);
        });
        self.connect(req, |ui, ok| {
            let g = ui.global::<ConnUi>();
            g.set_welcome_busy(-1);
            if !ok {
                g.set_welcome_error(msg("session_manager_connect_failed", &[]));
            }
        });
    }
}

fn is_vault_refusal(e: &AppError) -> Option<VaultRefusal> {
    serde_json::to_value(e).ok().and_then(|v| vault_refusal(&v))
}

/// Diagnosis steps as dialog rows: each step's name, and for a failed one the friendly explanation
/// with the raw detail under it.
pub fn diag_rows(steps: &[DiagStep]) -> Vec<DiagRow> {
    steps
        .iter()
        .map(|s| {
            let d = describe_diag_step(s);
            let (text, raw_detail) = if s.ok {
                (if s.detail.is_empty() { Msg::default() } else { raw(s.detail.as_str()) }, String::new())
            } else {
                match &d.friendly {
                    Some(f) => (friendly_msg(f), d.detail.clone()),
                    None => (raw(d.detail.as_str()), String::new()),
                }
            };
            DiagRow { ok: s.ok, name: msg(&d.label_key, &[]), ms: s.ms.min(i32::MAX as u64) as i32, text, raw: raw_detail.into() }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(id: u32, label: &str, host: &str, last: Option<i64>) -> SavedConnection {
        serde_json::from_value(serde_json::json!({ "id": id, "label": label, "host": host, "lastConnectedAt": last })).unwrap()
    }

    #[test]
    fn last_connected_reads_in_short_units() {
        let now = 1_000_000_000_000;
        assert_eq!(last_connected_msg(None, now).key, "session_manager_last_never");
        assert_eq!(last_connected_msg(Some(now - 5_000), now).key, "app_rel_now");
        let m = last_connected_msg(Some(now - 3 * 3_600_000), now);
        assert_eq!((m.key.as_str(), m.arg.as_str()), ("app_rel_hours", "3"));
        let m = last_connected_msg(Some(now - 2 * 86_400_000), now);
        assert_eq!((m.key.as_str(), m.arg.as_str()), ("app_rel_days", "2"));
        assert_eq!(last_connected_msg(Some(now + 60_000), now).key, "app_rel_now", "clock skew");
    }

    #[test]
    fn the_list_filter_matches_label_or_host_case_insensitively() {
        let c = saved(1, "Prod Orders", "db1.example.com", None);
        assert!(matches_filter(&c, "orders"));
        assert!(matches_filter(&c, "EXAMPLE"));
        assert!(matches_filter(&c, "  "));
        assert!(!matches_filter(&c, "staging"));
    }

    #[test]
    fn rows_show_the_ssh_hop_and_the_colour() {
        let mut c = saved(1, "A", "10.0.0.5", None);
        c.ssh_enabled = true;
        c.ssh_host = "bastion".into();
        c.color = "#22c55e".into();
        let r = saved_row(&c, 0);
        assert_eq!(r.host, "10.0.0.5 ⇢ ssh bastion");
        assert!(r.has_color);
    }

    #[test]
    fn a_failed_step_gets_a_friendly_text_and_keeps_the_raw_detail() {
        let steps = vec![
            DiagStep { step: "parse".into(), ok: true, ms: 0, detail: String::new() },
            DiagStep { step: "dns".into(), ok: false, ms: 4, detail: "x: failed to lookup address information".into() },
        ];
        let rows = diag_rows(&steps);
        assert_eq!(rows[0].name.key, "diag_step_parse");
        assert_eq!(rows[1].text.key, "err_conn_dns");
        assert!(rows[1].raw.contains("lookup"));
    }

    #[test]
    fn legacy_uri_entries_migrate_to_structured_fields() {
        let c = saved(3, "Old", "", None);
        let i = migrated_input(&c, "mongodb://u:p@h:27018/?authSource=admin");
        assert_eq!(i.host, "h");
        assert_eq!(i.port, Some(27018));
        assert_eq!(i.auth_method, "password");
        assert_eq!(lumio_domain::secret::deobfuscate(&i.password_enc).unwrap(), "p");
    }
}

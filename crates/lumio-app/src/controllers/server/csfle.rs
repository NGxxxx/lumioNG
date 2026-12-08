//! Encryption tab of a session (port of the live-session half of `csfleEncrypt.svelte.ts` +
//! `EncryptValueDialog.svelte`): whether the session decrypts, its data keys, creating a key (a write
//! to the key vault: destructive confirm on PROD, refused on read-only by the core) and encrypting a
//! value to Extended JSON ready to paste into a document. The create-key form shows the chosen
//! provider's masterKey fields. The per-connection settings (KMS credentials)
//! are in the connection form (`controllers::csfle_settings`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use lumio_core::csfle::DataKeyInfo;
use lumio_core::services::csfle::{csfle_create_data_key, csfle_encrypt, csfle_list_keys, csfle_session_enabled};
use lumio_core::state::AppState;
use lumio_domain::confirm_policy::DestructiveOp;
use lumio_domain::csfle::{master_fields, master_key_json, KMS_PROVIDERS};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::confirm::{Ask, Confirm};
use super::host::row;
use crate::bridge::{lock, Bridge};
use crate::controllers::sessions::Sessions;
use crate::msg::{error_msg, msg};
use crate::{AppWindow, CsfleUi, Msg, TableRow};

/// The selected provider's masterKey description as JSON from the values typed
/// in the provider's fields, in `master_fields` order; `None` for `local`.
pub fn master_key_for(provider: &str, typed: &[String]) -> Option<String> {
    let fields = master_fields(provider);
    master_key_json(provider, |key| fields.iter().position(|f| f.key == key).and_then(|i| typed.get(i).cloned()))
}

fn master_values(g: &CsfleUi) -> Vec<String> {
    [g.get_mk0(), g.get_mk1(), g.get_mk2(), g.get_mk3(), g.get_mk4()].into_iter().map(|s| s.to_string()).collect()
}

/// Shows the fields of the chosen provider; the values are cleared (fields of another provider sit at
/// the same positions).
fn set_master_labels(g: &CsfleUi) {
    let provider = KMS_PROVIDERS.get(g.get_provider().max(0) as usize).copied().unwrap_or("local");
    let labels: Vec<Msg> = master_fields(provider).iter().map(|f| msg(f.label_key, &[])).collect();
    g.set_master_labels(ModelRc::new(VecModel::from(labels)));
    clear_master(g);
}

fn clear_master(g: &CsfleUi) {
    for set in [CsfleUi::set_mk0, CsfleUi::set_mk1, CsfleUi::set_mk2, CsfleUi::set_mk3, CsfleUi::set_mk4] {
        set(g, SharedString::new());
    }
}

/// The label of a data key in pickers: its first alternate name, else its id.
pub fn key_name(k: &DataKeyInfo) -> String {
    k.key_alt_names.first().cloned().unwrap_or_else(|| k.id.clone())
}

#[derive(Default)]
struct Tab {
    checking: bool,
    enabled: bool,
    keys: Vec<DataKeyInfo>,
    error: Option<Msg>,
    result: String,
    encrypt_error: Option<Msg>,
    busy: bool,
}

#[derive(Default)]
struct State {
    tabs: HashMap<String, Tab>,
    shown: Option<String>,
}

pub struct Csfle {
    b: Bridge,
    sessions: Arc<Sessions>,
    confirm: Arc<Confirm>,
    st: Mutex<State>,
}

impl Csfle {
    pub fn new(b: Bridge, sessions: Arc<Sessions>, confirm: Arc<Confirm>) -> Arc<Csfle> {
        Arc::new(Csfle { b, sessions, confirm, st: Mutex::new(State::default()) })
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<CsfleUi>();
        set_master_labels(&g);
        let weak = ui.as_weak();
        g.on_provider_changed(move || {
            if let Some(ui) = weak.upgrade() {
                set_master_labels(&ui.global::<CsfleUi>());
            }
        });
        let me = self.clone();
        g.on_refresh(move || {
            if let Some(s) = lock(&me.st).shown.clone() {
                me.load(s);
            }
        });
        let me = self.clone();
        g.on_create_key(move || me.ask_create_key());
        let me = self.clone();
        g.on_encrypt(move || me.encrypt());
    }

    pub fn open(self: &Arc<Self>, session: &str) {
        let new = !lock(&self.st).tabs.contains_key(session);
        if new {
            lock(&self.st).tabs.insert(session.to_string(), Tab::default());
            self.load(session.to_string());
        }
    }

    pub fn show(&self, session: Option<String>) {
        lock(&self.st).shown = session;
    }

    pub fn close(&self, session: &str) {
        let mut st = lock(&self.st);
        st.tabs.remove(session);
        if st.shown.as_deref() == Some(session) {
            st.shown = None;
        }
    }

    fn edit(&self, session: &str, f: impl FnOnce(&mut Tab)) {
        if let Some(t) = lock(&self.st).tabs.get_mut(session) {
            f(t);
        }
    }

    fn load(self: &Arc<Self>, session: String) {
        self.edit(&session, |t| {
            t.checking = true;
            t.error = None;
        });
        self.b.with_ui(|ui| self.push(ui));
        let (core, me, sid) = (self.b.core.clone(), self.clone(), session.clone());
        self.b.run(
            async move {
                let state = core.state::<AppState>();
                let enabled = csfle_session_enabled(sid.clone(), state.clone()).await.unwrap_or(false);
                let keys = if enabled { Some(csfle_list_keys(sid, state).await) } else { None };
                (enabled, keys)
            },
            move |ui, (enabled, keys)| {
                me.edit(&session, |t| {
                    t.checking = false;
                    t.enabled = enabled;
                    match keys {
                        Some(Ok(k)) => t.keys = k,
                        Some(Err(e)) => t.error = Some(error_msg(&e)),
                        // Not decrypting: the intro explains it is set up per connection.
                        None => t.keys.clear(),
                    }
                });
                me.push(ui);
            },
        );
    }

    fn ask_create_key(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let Some(session) = lock(&self.st).shown.clone() else { return };
        let g = ui.global::<CsfleUi>();
        let provider = KMS_PROVIDERS.get(g.get_provider().max(0) as usize).copied().unwrap_or("local").to_string();
        let alt = g.get_alt_name().trim().to_string();
        let master = master_key_for(&provider, &master_values(&g));
        let env = self.sessions.session_info(&session).map(|i| i.environment).unwrap_or_default();
        let (ask, skip) = Ask::policy(
            DestructiveOp::CreateDataKey,
            &env,
            &alt,
            msg("csfle_new_key", &[]),
            msg("csfle_create_key_btn", &[]),
            msg("csfle_create_key_btn", &[]),
        );
        let me = self.clone();
        let run = move |_: &AppWindow| me.create_key(session, provider, (!alt.is_empty()).then_some(alt), master);
        if skip {
            run(&ui);
        } else {
            self.confirm.ask(&ui, ask, run);
        }
    }

    fn create_key(self: &Arc<Self>, session: String, provider: String, alt: Option<String>, master: Option<String>) {
        self.edit(&session, |t| {
            t.busy = true;
            t.error = None;
        });
        self.b.with_ui(|ui| self.push(ui));
        let (core, me, sid) = (self.b.core.clone(), self.clone(), session.clone());
        self.b.run(async move { csfle_create_data_key(sid, provider, alt, master, core.state::<AppState>()).await }, move |ui, res| {
            me.edit(&session, |t| {
                t.busy = false;
                if let Err(e) = &res {
                    t.error = Some(error_msg(e));
                }
            });
            me.push(ui);
            if res.is_ok() {
                ui.global::<CsfleUi>().set_alt_name("".into());
                clear_master(&ui.global::<CsfleUi>());
                me.load(session);
            }
        });
    }

    fn encrypt(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let Some(session) = lock(&self.st).shown.clone() else { return };
        let g = ui.global::<CsfleUi>();
        let value = g.get_value().trim().to_string();
        let key = usize::try_from(g.get_key_index()).ok().and_then(|i| lock(&self.st).tabs.get(&session).and_then(|t| t.keys.get(i).cloned()));
        let Some(key) = key else { return };
        // A bare word is taken as a string (like typing into the editor's value field).
        let value = if serde_json::from_str::<serde_json::Value>(&value).is_ok() { value } else { serde_json::Value::String(value).to_string() };
        let algorithm = if g.get_deterministic() { "deterministic" } else { "random" }.to_string();
        let (key_id, alt) = match key.key_alt_names.first() {
            Some(a) => (None, Some(a.clone())),
            None => (Some(key.id.clone()), None),
        };
        self.edit(&session, |t| {
            t.busy = true;
            t.encrypt_error = None;
            t.result.clear();
        });
        self.push(&ui);
        let (core, me, sid) = (self.b.core.clone(), self.clone(), session.clone());
        self.b.run(async move { csfle_encrypt(sid, value, key_id, alt, algorithm, core.state::<AppState>()).await }, move |ui, res| {
            me.edit(&session, |t| {
                t.busy = false;
                match res {
                    Ok(r) => t.result = r,
                    Err(e) => t.encrypt_error = Some(error_msg(&e)),
                }
            });
            me.push(ui);
        });
    }

    pub fn push(&self, ui: &AppWindow) {
        let g = ui.global::<CsfleUi>();
        let st = lock(&self.st);
        let Some(s) = st.shown.as_ref() else { return };
        let Some(t) = st.tabs.get(s) else { return };
        g.set_session(self.sessions.session_info(s).map(|i| i.label).unwrap_or_default().into());
        g.set_checking(t.checking);
        g.set_enabled(t.enabled);
        g.set_error(t.error.clone().unwrap_or_default());
        let keys: Vec<TableRow> = t.keys.iter().map(|k| row(vec![key_name(k), k.provider.clone(), k.id.clone()], false, false, false)).collect();
        g.set_keys(ModelRc::new(VecModel::from(keys)));
        let names: Vec<SharedString> = t.keys.iter().map(|k| key_name(k).into()).collect();
        if g.get_key_index() >= names.len() as i32 {
            g.set_key_index(if names.is_empty() { -1 } else { 0 });
        } else if g.get_key_index() < 0 && !names.is_empty() {
            g.set_key_index(0);
        }
        g.set_key_names(ModelRc::new(VecModel::from(names)));
        g.set_result(t.result.as_str().into());
        g.set_encrypt_error(t.encrypt_error.clone().unwrap_or_default());
        g.set_busy(t.busy);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_named_by_their_alternate_name_else_their_id() {
        let k = DataKeyInfo { id: "AAAA".into(), key_alt_names: vec!["orders".into(), "x".into()], provider: "local".into() };
        assert_eq!(key_name(&k), "orders");
        let k = DataKeyInfo { key_alt_names: vec![], ..k };
        assert_eq!(key_name(&k), "AAAA");
    }

    #[test]
    fn master_key_comes_from_the_provider_fields_in_order() {
        let typed = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(master_key_for("local", &typed(&["x"])), None);
        let aws = master_key_for("aws", &typed(&[" us-east-1 ", "arn:aws:kms:k", "", "", ""])).unwrap();
        let v: serde_json::Value = serde_json::from_str(&aws).unwrap();
        assert_eq!(v, serde_json::json!({ "region": "us-east-1", "key": "arn:aws:kms:k" }), "blank optional fields are left out");
        let gcp = master_key_for("gcp", &typed(&["p", "global", "ring", "name", ""])).unwrap();
        let v: serde_json::Value = serde_json::from_str(&gcp).unwrap();
        assert_eq!(v["keyRing"], "ring");
        assert_eq!(v["keyName"], "name");
    }
}

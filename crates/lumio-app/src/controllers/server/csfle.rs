//! Create-key half of the document form's "Encrypt with key…" dialog (port of the key creation of
//! `EncryptValueDialog.svelte` + `csfleEncrypt.svelte.ts`): a write to the key vault (destructive
//! confirm on PROD, refused on read-only by the core). The form lists the keys and encrypts; this
//! creates a key for the form's session and tells the form to list again. The create form shows the
//! chosen provider's masterKey fields. The per-connection settings (KMS credentials) are in the
//! connection form (`controllers::csfle_settings`).

use std::sync::{Arc, Mutex};

use lumio_core::csfle::DataKeyInfo;
use lumio_core::services::csfle::csfle_create_data_key;
use lumio_core::state::AppState;
use lumio_domain::confirm_policy::DestructiveOp;
use lumio_domain::csfle::{master_fields, master_key_json, KMS_PROVIDERS};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::confirm::{Ask, Confirm};
use crate::bridge::{lock, Bridge};
use crate::controllers::sessions::Sessions;
use crate::msg::{error_msg, msg};
use crate::{AppWindow, CsfleUi, Msg};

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

type CreatedHook = Box<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct State {
    /// Session whose dialog is open (the document form's).
    session: Option<String>,
    busy: bool,
    error: Option<Msg>,
}

pub struct Csfle {
    b: Bridge,
    sessions: Arc<Sessions>,
    confirm: Arc<Confirm>,
    st: Mutex<State>,
    on_created: Mutex<Option<CreatedHook>>,
}

impl Csfle {
    pub fn new(b: Bridge, sessions: Arc<Sessions>, confirm: Arc<Confirm>) -> Arc<Csfle> {
        Arc::new(Csfle { b, sessions, confirm, st: Mutex::new(State::default()), on_created: Mutex::new(None) })
    }

    /// Called (UI thread) after a key was created: the form lists the keys again.
    pub fn set_on_created(&self, f: impl Fn() + Send + Sync + 'static) {
        *lock(&self.on_created) = Some(Box::new(f));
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
        g.on_create_key(move || me.ask_create_key());
    }

    /// The form's encrypt dialog opened for `session`: a fresh create-key form. UI thread only.
    pub fn open_for_form(&self, session: &str) {
        *lock(&self.st) = State { session: Some(session.to_string()), ..State::default() };
        self.b.with_ui(|ui| self.reset(ui));
    }

    /// The dialog closed.
    pub fn close_form(&self) {
        *lock(&self.st) = State::default();
        self.b.with_ui(|ui| self.reset(ui));
    }

    fn reset(&self, ui: &AppWindow) {
        let g = ui.global::<CsfleUi>();
        g.set_creating(false);
        g.set_alt_name("".into());
        g.set_provider(0);
        set_master_labels(&g);
        self.push(ui);
    }

    fn ask_create_key(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let Some(session) = lock(&self.st).session.clone() else { return };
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
        {
            let mut st = lock(&self.st);
            st.busy = true;
            st.error = None;
        }
        self.b.with_ui(|ui| self.push(ui));
        let (core, me, sid) = (self.b.core.clone(), self.clone(), session.clone());
        self.b.run(async move { csfle_create_data_key(sid, provider, alt, master, core.state::<AppState>()).await }, move |ui, res| {
            {
                let mut st = lock(&me.st);
                // The dialog was closed (or reopened for another session) meanwhile.
                if st.session.as_deref() != Some(session.as_str()) {
                    return;
                }
                st.busy = false;
                if let Err(e) = &res {
                    st.error = Some(error_msg(e));
                }
            }
            me.push(ui);
            if res.is_ok() {
                let g = ui.global::<CsfleUi>();
                g.set_creating(false);
                g.set_alt_name("".into());
                clear_master(&g);
                if let Some(f) = lock(&me.on_created).as_ref() {
                    f();
                }
            }
        });
    }

    pub fn push(&self, ui: &AppWindow) {
        let g = ui.global::<CsfleUi>();
        let st = lock(&self.st);
        g.set_busy(st.busy);
        g.set_error(st.error.clone().unwrap_or_default());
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

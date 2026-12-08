//! "Encryption" tab of a saved connection (port of `csfleSettings.svelte.ts` + `CsfleSettings.svelte`):
//! enable decryption, key vault namespace, KMS providers and their credentials, crypt_shared path.
//! Credentials are write-only: typed values go to `csfle_save` (keychain or vault) and the form only
//! learns which providers have stored credentials. The tab is shown only when this build has CSFLE
//! (`csfle_available`, the `csfle` cargo feature), as in 0.6.0.

use std::sync::Arc;

use lumio_core::csfle::{CsfleConfig as CoreConfig, CsfleView, KmsInput as CoreKms};
use lumio_core::services::csfle::{csfle_available, csfle_generate_local_key, csfle_get, csfle_save};
use lumio_core::vault::VaultSession;
use lumio_domain::csfle::{build_config, build_kms_input, settings_problem, CsfleConfig, KmsForm, KmsInput, SettingsProblem, DEFAULT_KEY_VAULT_NAMESPACE, KMS_PROVIDERS};
use serde_json::{json, Value};
use slint::ComponentHandle;

use crate::bridge::Bridge;
use crate::msg::{error_msg, msg};
use crate::{AppWindow, CsfleFormUi, Msg};

/// Message key of a settings problem (`csfle_problem_*`).
pub fn problem_key(p: Option<SettingsProblem>) -> &'static str {
    match p {
        None => "",
        Some(SettingsProblem::Namespace) => "csfle_problem_namespace",
        Some(SettingsProblem::Providers) => "csfle_problem_providers",
        Some(SettingsProblem::Credentials) => "csfle_problem_credentials",
    }
}

/// Message key of where a save put the credentials (`"keychain"` / `"vault"` / `""`).
pub fn saved_key(outcome: &str) -> &'static str {
    match outcome {
        "keychain" => "csfle_saved_keychain",
        "vault" => "csfle_saved_vault",
        _ => "csfle_saved",
    }
}

/// The backend payload of the typed credentials (the core's camelCase `KmsInput`).
pub fn kms_payload(k: &KmsInput) -> Value {
    let mut o = serde_json::Map::new();
    if let Some(f) = &k.local_key_file {
        o.insert("localKeyFile".into(), json!(f));
    }
    if let Some(a) = &k.aws {
        o.insert("aws".into(), json!({ "accessKeyId": a.access_key_id, "secretAccessKey": a.secret_access_key, "sessionToken": a.session_token }));
    }
    if let Some(a) = &k.azure {
        o.insert("azure".into(), json!({ "tenantId": a.tenant_id, "clientId": a.client_id, "clientSecret": a.client_secret }));
    }
    if let Some(g) = &k.gcp {
        o.insert("gcp".into(), json!({ "email": g.email, "privateKey": g.private_key }));
    }
    if let Some(m) = &k.kmip {
        o.insert("kmip".into(), json!({ "endpoint": m.endpoint, "caFile": m.ca_file, "clientCertFile": m.client_cert_file, "certPassword": m.cert_password }));
    }
    Value::Object(o)
}

fn core_config(c: CsfleConfig) -> CoreConfig {
    CoreConfig { enabled: c.enabled, key_vault_namespace: c.key_vault_namespace, providers: c.providers, crypt_shared_lib_path: c.crypt_shared_lib_path }
}

/// What the form holds (everything but the stored-provider flags).
struct Typed {
    enabled: bool,
    namespace: String,
    selected: Vec<&'static str>,
    stored: Vec<&'static str>,
    crypt: String,
    form: KmsForm,
}

fn read(g: &CsfleFormUi) -> Typed {
    let sel = [g.get_sel_local(), g.get_sel_aws(), g.get_sel_azure(), g.get_sel_gcp(), g.get_sel_kmip()];
    let stored = [g.get_stored_local(), g.get_stored_aws(), g.get_stored_azure(), g.get_stored_gcp(), g.get_stored_kmip()];
    let pick = |flags: [bool; 5]| KMS_PROVIDERS.iter().zip(flags).filter(|(_, on)| *on).map(|(p, _)| *p).collect::<Vec<_>>();
    Typed {
        enabled: g.get_enabled(),
        namespace: g.get_namespace().to_string(),
        selected: pick(sel),
        stored: pick(stored),
        crypt: g.get_crypt_shared().to_string(),
        form: KmsForm {
            local_key_file: g.get_local_key_file().into(),
            aws_access_key_id: g.get_aws_access_key_id().into(),
            aws_secret_access_key: g.get_aws_secret().into(),
            aws_session_token: g.get_aws_session_token().into(),
            azure_tenant_id: g.get_azure_tenant().into(),
            azure_client_id: g.get_azure_client_id().into(),
            azure_client_secret: g.get_azure_client_secret().into(),
            gcp_email: g.get_gcp_email().into(),
            gcp_private_key: g.get_gcp_private_key().into(),
            kmip_endpoint: g.get_kmip_endpoint().into(),
            kmip_ca_file: g.get_kmip_ca().into(),
            kmip_client_cert_file: g.get_kmip_client_cert().into(),
            kmip_cert_password: g.get_kmip_cert_password().into(),
        },
    }
}

fn clear_secrets(g: &CsfleFormUi) {
    for set in [
        CsfleFormUi::set_local_key_file,
        CsfleFormUi::set_aws_access_key_id,
        CsfleFormUi::set_aws_secret,
        CsfleFormUi::set_aws_session_token,
        CsfleFormUi::set_azure_tenant,
        CsfleFormUi::set_azure_client_id,
        CsfleFormUi::set_azure_client_secret,
        CsfleFormUi::set_gcp_email,
        CsfleFormUi::set_gcp_private_key,
        CsfleFormUi::set_kmip_endpoint,
        CsfleFormUi::set_kmip_ca,
        CsfleFormUi::set_kmip_client_cert,
        CsfleFormUi::set_kmip_cert_password,
    ] {
        set(g, "".into());
    }
}

/// Re-checks why the form cannot be saved (after every edit).
fn recheck(g: &CsfleFormUi) {
    let t = read(g);
    let p = settings_problem(t.enabled, &t.namespace, &t.selected, &t.stored, &build_kms_input(&t.form, &t.selected));
    let key = problem_key(p);
    g.set_problem(if key.is_empty() { Msg::default() } else { msg(key, &[]) });
}

fn apply_view(g: &CsfleFormUi, v: &CsfleView) {
    let has = |list: &[String], p: &str| list.iter().any(|x| x == p);
    let c = &v.config;
    g.set_enabled(c.enabled);
    g.set_namespace(if c.key_vault_namespace.is_empty() { DEFAULT_KEY_VAULT_NAMESPACE } else { &c.key_vault_namespace }.into());
    g.set_sel_local(has(&c.providers, "local"));
    g.set_sel_aws(has(&c.providers, "aws"));
    g.set_sel_azure(has(&c.providers, "azure"));
    g.set_sel_gcp(has(&c.providers, "gcp"));
    g.set_sel_kmip(has(&c.providers, "kmip"));
    let s = &v.stored_providers;
    g.set_stored_local(has(s, "local"));
    g.set_stored_aws(has(s, "aws"));
    g.set_stored_azure(has(s, "azure"));
    g.set_stored_gcp(has(s, "gcp"));
    g.set_stored_kmip(has(s, "kmip"));
    g.set_crypt_shared(c.crypt_shared_lib_path.as_str().into());
    clear_secrets(g);
}

pub struct CsfleSettings {
    b: Bridge,
}

impl CsfleSettings {
    pub fn new(b: Bridge) -> Arc<CsfleSettings> {
        Arc::new(CsfleSettings { b })
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<CsfleFormUi>();
        g.set_available(csfle_available());
        let me = self.clone();
        g.on_load(move |id| me.load(id));
        let weak = ui.as_weak();
        g.on_edited(move || {
            if let Some(ui) = weak.upgrade() {
                recheck(&ui.global::<CsfleFormUi>());
            }
        });
        let me = self.clone();
        g.on_save(move || me.save());
        let me = self.clone();
        g.on_choose_file(move |target| me.choose_file(target.to_string()));
        let me = self.clone();
        g.on_generate_local_key(move || me.generate_local_key());
    }

    /// Shows the settings of saved connection `id` (`< 0`: not saved yet — the tab says so).
    pub fn load(self: &Arc<Self>, id: i32) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<CsfleFormUi>();
        g.set_conn_id(id);
        g.set_error(Msg::default());
        g.set_saved(Msg::default());
        let Ok(id) = u32::try_from(id) else { return };
        g.set_loading(true);
        let core = self.b.core.clone();
        self.b.run(async move { csfle_get(core.clone(), core.state::<VaultSession>(), id) }, move |ui, res| {
            let g = ui.global::<CsfleFormUi>();
            if g.get_conn_id() != id as i32 {
                return; // another connection was put in the form meanwhile
            }
            g.set_loading(false);
            match res {
                Ok(v) => apply_view(&g, &v),
                Err(e) => g.set_error(error_msg(&e)),
            }
            recheck(&g);
        });
    }

    fn save(self: &Arc<Self>) {
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<CsfleFormUi>();
        let Ok(id) = u32::try_from(g.get_conn_id()) else { return };
        recheck(&g);
        if !g.get_problem().key.is_empty() || g.get_saving() {
            return;
        }
        let t = read(&g);
        let config = core_config(build_config(t.enabled, &t.namespace, &t.selected, &t.crypt));
        let kms: Result<CoreKms, _> = serde_json::from_value(kms_payload(&build_kms_input(&t.form, &t.selected)));
        let kms = match kms {
            Ok(k) => k,
            Err(e) => {
                g.set_error(crate::msg::raw(e.to_string()));
                return;
            }
        };
        g.set_saving(true);
        g.set_error(Msg::default());
        let (core, me) = (self.b.core.clone(), self.clone());
        self.b.run(async move { csfle_save(core.clone(), core.state::<VaultSession>(), id, config, kms) }, move |ui, res| {
            let g = ui.global::<CsfleFormUi>();
            g.set_saving(false);
            match res {
                Ok(outcome) => {
                    me.load(id as i32);
                    // `load` clears the outcome line: set it after.
                    g.set_saved(msg(saved_key(outcome), &[]));
                }
                Err(e) => g.set_error(error_msg(&e)),
            }
        });
    }

    fn choose_file(&self, target: String) {
        self.b.run(async move { rfd::AsyncFileDialog::new().pick_file().await.map(|f| f.path().to_string_lossy().into_owned()) }, move |ui, path| {
            let Some(path) = path else { return };
            let g = ui.global::<CsfleFormUi>();
            let path = path.into();
            match target.as_str() {
                "local-key-file" => g.set_local_key_file(path),
                "kmip-ca" => g.set_kmip_ca(path),
                "kmip-client-cert" => g.set_kmip_client_cert(path),
                "crypt-shared" => g.set_crypt_shared(path),
                _ => return,
            }
            recheck(&g);
        });
    }

    /// "Generate…": writes a new 96-byte local master key to a file the user picks (never overwrites).
    fn generate_local_key(&self) {
        self.b.run(
            async move {
                let f = rfd::AsyncFileDialog::new().set_file_name("lumiong-local-master.key").add_filter("KEY", &["key"]).save_file().await?;
                let path = f.path().to_string_lossy().into_owned();
                Some(csfle_generate_local_key(path.clone()).map(|_| path))
            },
            |ui, res| {
                let g = ui.global::<CsfleFormUi>();
                match res {
                    None => {}
                    Some(Ok(path)) => {
                        g.set_error(Msg::default());
                        g.set_local_key_file(path.into());
                        recheck(&g);
                    }
                    Some(Err(e)) => g.set_error(error_msg(&e)),
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumio_domain::csfle::{AwsInput, KmipInput};

    #[test]
    fn problems_and_outcomes_map_to_the_0_6_0_messages() {
        assert_eq!(problem_key(None), "");
        assert_eq!(problem_key(Some(SettingsProblem::Namespace)), "csfle_problem_namespace");
        assert_eq!(problem_key(Some(SettingsProblem::Providers)), "csfle_problem_providers");
        assert_eq!(problem_key(Some(SettingsProblem::Credentials)), "csfle_problem_credentials");
        assert_eq!(saved_key("keychain"), "csfle_saved_keychain");
        assert_eq!(saved_key("vault"), "csfle_saved_vault");
        assert_eq!(saved_key(""), "csfle_saved");
    }

    #[test]
    fn typed_credentials_reach_the_core_payload_and_absent_providers_stay_absent() {
        let k = KmsInput {
            local_key_file: Some("/k/master.key".into()),
            aws: Some(AwsInput { access_key_id: "AKIA".into(), secret_access_key: "s3cr3t".into(), session_token: String::new() }),
            kmip: Some(KmipInput { endpoint: "kmip:5696".into(), ca_file: String::new(), client_cert_file: String::new(), cert_password: String::new() }),
            ..KmsInput::default()
        };
        let v = kms_payload(&k);
        assert_eq!(v["localKeyFile"], "/k/master.key");
        assert_eq!(v["aws"]["accessKeyId"], "AKIA");
        assert!(v.get("azure").is_none() && v.get("gcp").is_none());
        let core: CoreKms = serde_json::from_value(v).expect("the core accepts the payload");
        assert_eq!(core.local_key_file.as_deref(), Some("/k/master.key"));
        assert!(core.aws.is_some() && core.kmip.is_some() && core.azure.is_none());
    }

    #[test]
    fn domain_config_maps_field_by_field() {
        let c = core_config(build_config(true, " db.keys ", &["aws"], " /lib/mongo_crypt_v1.so "));
        assert!(c.enabled);
        assert_eq!(c.key_vault_namespace, "db.keys");
        assert_eq!(c.providers, vec!["aws".to_string()]);
        assert_eq!(c.crypt_shared_lib_path, "/lib/mongo_crypt_v1.so");
    }
}

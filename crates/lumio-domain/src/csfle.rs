//! Client-side field level encryption (CSFLE) helpers: recognising encrypted values and turning
//! the settings form into the backend payload. Port of `csfle.ts`; `is_encrypted_binary` lives in
//! `extjson` and is re-exported here.
use std::sync::LazyLock;

use regex::{Regex, RegexBuilder};
use serde_json::{Map, Value};

pub use crate::extjson::is_encrypted_binary;
use crate::js::trim;
use crate::js_compat::stringify;

/// Non-secret encryption settings of one saved connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsfleConfig {
    pub enabled: bool,
    /// `database.collection` holding the data keys.
    pub key_vault_namespace: String,
    /// KMS providers that have stored credentials (names only).
    pub providers: Vec<String>,
    /// Path of the `mongo_crypt_v1` library, for Queryable Encryption.
    pub crypt_shared_lib_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsInput {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureInput {
    pub tenant_id: String,
    pub client_id: String,
    pub client_secret: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcpInput {
    pub email: String,
    pub private_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KmipInput {
    pub endpoint: String,
    pub ca_file: String,
    pub client_cert_file: String,
    pub cert_password: String,
}

/// Credentials typed in the dialog. A provider left out keeps what is stored.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KmsInput {
    pub local_key_file: Option<String>,
    pub aws: Option<AwsInput>,
    pub azure: Option<AzureInput>,
    pub gcp: Option<GcpInput>,
    pub kmip: Option<KmipInput>,
}

impl KmsInput {
    fn has(&self, provider: &str) -> bool {
        match provider {
            "local" => self.local_key_file.as_deref().is_some_and(|s| !s.is_empty()),
            "aws" => self.aws.is_some(),
            "azure" => self.azure.is_some(),
            "gcp" => self.gcp.is_some(),
            "kmip" => self.kmip.is_some(),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataKeyInfo {
    /// Base64 of the key's UUID.
    pub id: String,
    pub key_alt_names: Vec<String>,
    pub provider: String,
}

pub const KMS_PROVIDERS: [&str; 5] = ["local", "aws", "azure", "gcp", "kmip"];
pub const DEFAULT_KEY_VAULT_NAMESPACE: &str = "encryption.__keyVault";

/// Dotted paths (array elements by index) of every encrypted value inside a document.
pub fn ciphertext_paths(doc: &Value) -> Vec<String> {
    let mut out = Vec::new();
    walk(doc, "", &mut out);
    out
}

fn walk(v: &Value, prefix: &str, out: &mut Vec<String>) {
    if is_encrypted_binary(v) {
        if !prefix.is_empty() {
            out.push(prefix.to_string());
        }
        return;
    }
    let join = |k: &str| if prefix.is_empty() { k.to_string() } else { format!("{prefix}.{k}") };
    match v {
        Value::Object(o) => o.iter().for_each(|(k, x)| walk(x, &join(k), out)),
        Value::Array(a) => a.iter().enumerate().for_each(|(i, x)| walk(x, &join(&i.to_string()), out)),
        _ => {}
    }
}

/// `database.collection` with both parts non-empty (the backend re-checks).
pub fn is_valid_namespace(ns: &str) -> bool {
    let t = trim(ns);
    match t.find('.') {
        Some(i) if i > 0 && i < t.len() - 1 => !t[..i].chars().any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | '"' | '$')),
        _ => false,
    }
}

/// The settings form's text fields.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KmsForm {
    pub local_key_file: String,
    pub aws_access_key_id: String,
    pub aws_secret_access_key: String,
    pub aws_session_token: String,
    pub azure_tenant_id: String,
    pub azure_client_id: String,
    pub azure_client_secret: String,
    pub gcp_email: String,
    pub gcp_private_key: String,
    pub kmip_endpoint: String,
    pub kmip_ca_file: String,
    pub kmip_client_cert_file: String,
    pub kmip_cert_password: String,
}

fn filled(v: &[&str]) -> bool {
    v.iter().any(|s| !trim(s).is_empty())
}

/// The credentials to send: only providers the user typed something for and that are switched on.
pub fn build_kms_input<S: AsRef<str>>(f: &KmsForm, selected: &[S]) -> KmsInput {
    let on = |p: &str| selected.iter().any(|s| s.as_ref() == p);
    let t = |s: &str| trim(s).to_string();
    let mut out = KmsInput::default();
    if on("local") && !trim(&f.local_key_file).is_empty() {
        out.local_key_file = Some(t(&f.local_key_file));
    }
    if on("aws") && filled(&[&f.aws_access_key_id, &f.aws_secret_access_key, &f.aws_session_token]) {
        out.aws = Some(AwsInput {
            access_key_id: t(&f.aws_access_key_id),
            secret_access_key: f.aws_secret_access_key.clone(),
            session_token: f.aws_session_token.clone(),
        });
    }
    if on("azure") && filled(&[&f.azure_tenant_id, &f.azure_client_id, &f.azure_client_secret]) {
        out.azure = Some(AzureInput {
            tenant_id: t(&f.azure_tenant_id),
            client_id: t(&f.azure_client_id),
            client_secret: f.azure_client_secret.clone(),
        });
    }
    if on("gcp") && filled(&[&f.gcp_email, &f.gcp_private_key]) {
        out.gcp = Some(GcpInput { email: t(&f.gcp_email), private_key: f.gcp_private_key.clone() });
    }
    if on("kmip") && filled(&[&f.kmip_endpoint, &f.kmip_ca_file, &f.kmip_client_cert_file, &f.kmip_cert_password]) {
        out.kmip = Some(KmipInput {
            endpoint: t(&f.kmip_endpoint),
            ca_file: t(&f.kmip_ca_file),
            client_cert_file: t(&f.kmip_client_cert_file),
            cert_password: f.kmip_cert_password.clone(),
        });
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsProblem {
    Namespace,
    Providers,
    Credentials,
}

/// Why the form cannot be saved, or `None`. A selected provider needs stored or newly typed credentials.
pub fn settings_problem<S: AsRef<str>, T: AsRef<str>>(
    enabled: bool,
    namespace: &str,
    selected: &[S],
    stored: &[T],
    input: &KmsInput,
) -> Option<SettingsProblem> {
    if !is_valid_namespace(namespace) {
        return Some(SettingsProblem::Namespace);
    }
    if !enabled {
        return None;
    }
    if selected.is_empty() {
        return Some(SettingsProblem::Providers);
    }
    selected
        .iter()
        .map(AsRef::as_ref)
        .any(|p| !input.has(p) && !stored.iter().any(|s| s.as_ref() == p))
        .then_some(SettingsProblem::Credentials)
}

pub fn build_config<S: AsRef<str>>(enabled: bool, namespace: &str, selected: &[S], crypt_shared_lib_path: &str) -> CsfleConfig {
    let ns = trim(namespace);
    CsfleConfig {
        enabled,
        key_vault_namespace: if ns.is_empty() { DEFAULT_KEY_VAULT_NAMESPACE.into() } else { ns.into() },
        providers: selected.iter().map(|s| s.as_ref().to_string()).collect(),
        crypt_shared_lib_path: trim(crypt_shared_lib_path).into(),
    }
}

/// One master-key field a provider asks for when creating a data key (label is a message key).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MasterField {
    pub key: &'static str,
    pub label_key: &'static str,
}

const fn mf(key: &'static str, label_key: &'static str) -> MasterField {
    MasterField { key, label_key }
}

const MF_AWS: [MasterField; 3] = [mf("region", "csfle_mk_region"), mf("key", "csfle_mk_key_arn"), mf("endpoint", "csfle_mk_endpoint")];
const MF_AZURE: [MasterField; 3] =
    [mf("keyVaultEndpoint", "csfle_mk_kv_endpoint"), mf("keyName", "csfle_mk_key_name"), mf("keyVersion", "csfle_mk_key_version")];
const MF_GCP: [MasterField; 5] = [
    mf("projectId", "csfle_mk_project"),
    mf("location", "csfle_mk_location"),
    mf("keyRing", "csfle_mk_key_ring"),
    mf("keyName", "csfle_mk_key_name"),
    mf("keyVersion", "csfle_mk_key_version"),
];
const MF_KMIP: [MasterField; 2] = [mf("keyId", "csfle_mk_kmip_key_id"), mf("endpoint", "csfle_mk_endpoint")];

/// The master key fields of `provider` (empty for `local` / unknown).
pub fn master_fields(provider: &str) -> &'static [MasterField] {
    match provider {
        "aws" => &MF_AWS,
        "azure" => &MF_AZURE,
        "gcp" => &MF_GCP,
        "kmip" => &MF_KMIP,
        _ => &[],
    }
}

/// The provider-specific master key description as JSON text (`None` for local / unknown).
/// `get(key)` reads the typed form value.
pub fn master_key_json(provider: &str, get: impl Fn(&str) -> Option<String>) -> Option<String> {
    let fields = master_fields(provider);
    if fields.is_empty() {
        return None;
    }
    let m: Map<String, Value> = fields
        .iter()
        .filter_map(|f| {
            let v = trim(&get(f.key).unwrap_or_default()).to_string();
            (!v.is_empty()).then(|| (f.key.to_string(), Value::String(v)))
        })
        .collect();
    Some(stringify(&Value::Object(m)))
}

/// A readable name for a key in a picker: its alternate names, else a short id.
pub fn key_label(k: &DataKeyInfo) -> String {
    let names = if k.key_alt_names.is_empty() {
        format!("{}…", k.id.chars().take(8).collect::<String>())
    } else {
        k.key_alt_names.join(", ")
    };
    if k.provider.is_empty() {
        names
    } else {
        format!("{names} ({})", k.provider)
    }
}

static PLAINTEXT_REQUIRED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"csfle_plaintext_required:([^\s"]+)"#).unwrap());

/// The encrypted paths a rejected save wants confirmed as plain text, or `None` for other errors.
pub fn plaintext_required_paths(raw: &str) -> Option<Vec<String>> {
    let c = PLAINTEXT_REQUIRED.captures(raw)?;
    Some(c[1].split(',').filter(|s| !s.is_empty()).map(String::from).collect())
}

fn ci(p: &str) -> Regex {
    RegexBuilder::new(p).case_insensitive(true).build().expect("valid regex")
}
static KEY_MISSING: LazyLock<Regex> =
    LazyLock::new(|| ci(r"key (vault )?(document )?not found|no (data )?key|unable to find|not found in (the )?key"));
static KMS: LazyLock<Regex> =
    LazyLock::new(|| ci(r"kms|credential|access ?denied|unauthori[sz]ed|forbidden|timed out|connect|dns|tls|certificate|http"));

/// Message key for why decryption is unavailable, from the libmongocrypt text.
pub fn decrypt_reason_key(raw: &str) -> &'static str {
    if KEY_MISSING.is_match(raw) {
        "csfle_decrypt_key_missing"
    } else if KMS.is_match(raw) {
        "csfle_decrypt_kms"
    } else {
        "csfle_decrypt_generic"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extjson::{describe_value, BsonType};
    use serde_json::json;

    const NONE: [&str; 0] = [];

    #[test]
    fn recognises_subtype_6_only() {
        assert!(is_encrypted_binary(&json!({ "$binary": { "base64": "AAA=", "subType": "06" } })));
        assert!(is_encrypted_binary(&json!({ "$binary": { "base64": "AAA=", "subType": "6" } })));
        assert!(!is_encrypted_binary(&json!({ "$binary": { "base64": "AAA=", "subType": "00" } })));
        assert!(!is_encrypted_binary(&json!({ "$binary": { "base64": "AAA=", "subType": "04" } })));
        assert!(!is_encrypted_binary(&json!("06")));
        assert!(!is_encrypted_binary(&Value::Null));
        assert!(!is_encrypted_binary(&json!([{ "$binary": { "subType": "06" } }])));
    }

    #[test]
    fn grid_labels_encrypted_values() {
        let info = describe_value(&json!({ "$binary": { "base64": "AAAAAAAA", "subType": "06" } }));
        assert_eq!(info.ty, BsonType::Binary);
        assert!(info.display.contains("Encrypted"));
        assert!(describe_value(&json!({ "$binary": { "base64": "AAAA", "subType": "00" } })).display.contains("Binary"));
    }

    #[test]
    fn namespace_needs_db_and_collection() {
        assert!(is_valid_namespace("encryption.__keyVault"));
        assert!(is_valid_namespace("a.b.c"));
        for bad in ["", "nodot", ".c", "d.", "a b.c", "$d.c"] {
            assert!(!is_valid_namespace(bad), "{bad}");
        }
    }

    #[test]
    fn kms_input_only_typed_and_selected() {
        let f = KmsForm {
            aws_access_key_id: " AK ".into(),
            aws_secret_access_key: "sec".into(),
            azure_tenant_id: "t".into(),
            azure_client_id: "c".into(),
            azure_client_secret: "s".into(),
            ..KmsForm::default()
        };
        assert_eq!(
            build_kms_input(&f, &["aws"]),
            KmsInput {
                aws: Some(AwsInput { access_key_id: "AK".into(), secret_access_key: "sec".into(), session_token: String::new() }),
                ..KmsInput::default()
            }
        );
        assert_eq!(build_kms_input(&KmsForm::default(), &["aws", "local", "gcp"]), KmsInput::default());
    }

    #[test]
    fn kms_input_local_gcp_kmip() {
        let f = KmsForm {
            local_key_file: " /k.key ".into(),
            gcp_email: "sa@x".into(),
            gcp_private_key: "KEY".into(),
            kmip_endpoint: "h:5696".into(),
            kmip_cert_password: "pw".into(),
            ..KmsForm::default()
        };
        let out = build_kms_input(&f, &["local", "gcp", "kmip"]);
        assert_eq!(out.local_key_file.as_deref(), Some("/k.key"));
        assert_eq!(out.gcp, Some(GcpInput { email: "sa@x".into(), private_key: "KEY".into() }));
        assert_eq!(
            out.kmip,
            Some(KmipInput { endpoint: "h:5696".into(), ca_file: String::new(), client_cert_file: String::new(), cert_password: "pw".into() })
        );
    }

    #[test]
    fn settings_problems() {
        let none = KmsInput::default();
        assert_eq!(settings_problem(true, "bad", &["aws"], &NONE, &none), Some(SettingsProblem::Namespace));
        assert_eq!(settings_problem(true, "a.b", &NONE, &NONE, &none), Some(SettingsProblem::Providers));
        assert_eq!(settings_problem(true, "a.b", &["aws"], &NONE, &none), Some(SettingsProblem::Credentials));
        assert_eq!(settings_problem(true, "a.b", &["aws"], &["aws"], &none), None);
        let local = KmsInput { local_key_file: Some("/k".into()), ..KmsInput::default() };
        assert_eq!(settings_problem(true, "a.b", &["local"], &NONE, &local), None);
        assert_eq!(settings_problem(false, "a.b", &NONE, &NONE, &none), None);
    }

    #[test]
    fn config_defaults_and_trims() {
        assert_eq!(build_config(true, " ", &["local"], " /lib ").key_vault_namespace, DEFAULT_KEY_VAULT_NAMESPACE);
        assert_eq!(build_config(true, "a.b", &["local"], " /lib ").crypt_shared_lib_path, "/lib");
    }

    #[test]
    fn master_key_descriptions() {
        let form = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| pairs.iter().find(|(x, _)| *x == k).map(|(_, v)| (*v).to_string())
        };
        let parse = |s: Option<String>| serde_json::from_str::<Value>(&s.unwrap()).unwrap();
        assert_eq!(master_key_json("local", form(&[])), None);
        assert_eq!(master_key_json("nope", form(&[])), None);
        assert_eq!(parse(master_key_json("kmip", form(&[("keyId", " 1 "), ("endpoint", "")]))), json!({ "keyId": "1" }));
        assert_eq!(
            parse(master_key_json("aws", form(&[("region", "us-east-1"), ("key", "arn:aws:kms:x"), ("endpoint", "")]))),
            json!({ "region": "us-east-1", "key": "arn:aws:kms:x" })
        );
        assert_eq!(
            parse(master_key_json("gcp", form(&[("projectId", "p"), ("location", "global"), ("keyRing", "r"), ("keyName", "k")]))),
            json!({ "projectId": "p", "location": "global", "keyRing": "r", "keyName": "k" })
        );
    }

    #[test]
    fn key_labels() {
        let k = |names: &[&str], provider: &str| DataKeyInfo {
            id: "AAAAAAAAAAAAAAAAAAAAAA==".into(),
            key_alt_names: names.iter().map(|s| s.to_string()).collect(),
            provider: provider.into(),
        };
        assert_eq!(key_label(&k(&["pii"], "local")), "pii (local)");
        assert_eq!(key_label(&k(&[], "")), "AAAAAAAA…");
    }

    #[test]
    fn plaintext_required() {
        assert_eq!(plaintext_required_paths("Query: csfle_plaintext_required:ssn,a.b"), Some(vec!["ssn".into(), "a.b".into()]));
        assert_eq!(plaintext_required_paths("Query: Connection is read-only"), None);
    }

    #[test]
    fn decrypt_reasons() {
        assert_eq!(decrypt_reason_key("Encryption: key not found in key vault"), "csfle_decrypt_key_missing");
        assert_eq!(decrypt_reason_key("Encryption: KMS request failed: access denied"), "csfle_decrypt_kms");
        assert_eq!(decrypt_reason_key("Encryption: connection timed out"), "csfle_decrypt_kms");
        assert_eq!(decrypt_reason_key("Encryption: something odd"), "csfle_decrypt_generic");
    }

    #[test]
    fn ciphertext_path_listing() {
        let c = json!({ "$binary": { "base64": "AQID", "subType": "06" } });
        let d = json!({ "a": 1, "ssn": c, "n": { "x": c, "y": "p" }, "l": ["p", c], "bin": { "$binary": { "base64": "AA==", "subType": "00" } } });
        assert_eq!(ciphertext_paths(&d), ["ssn", "n.x", "l.1"]);
        assert!(ciphertext_paths(&json!({})).is_empty());
    }
}

//! The connection form (native counterpart of the form half of
//! `legacy/web/src/lib/stores/connections.svelte.ts`). The form values live in the Slint struct
//! `ConnForm` (two-way bound to the widgets); these functions read and write it. Pure: no I/O.
//!
//! Ports are text in the form. Empty means "not set"; anything that is not an integer is kept as an
//! out-of-range value so the port validators reject it (ruling: legacy `<input type=number>` could
//! not hold such text at all).

use lumio_core::proxy::ProxyConfig;
use lumio_core::registry::{clamp_mcp_access, ConnectionInput, SavedConnection, MCP_ACCESS_READ};
use lumio_core::ssh_tunnel::SshTunnelConfig;
use lumio_domain::connect_plan::{plan_connect, profile_from_saved, PlanError, SavedProfile};
use lumio_domain::connections::{aws_credential_problem, local_port_or_null, validate_profile, validate_proxy, validate_ssh, SshAuthMethod, SshFormFields};
use lumio_domain::connuri::{
    build_profile_uri, changed_field_count, normalize_for_tunnel, parse_uri, suggest_label_from_host, AuthMethod, ConnectionProfile, OidcEnvironment, OidcMode,
    ProxyType, Scheme, UriSecrets,
};
use lumio_domain::secret::{deobfuscate, obfuscate};
use slint::SharedString;

use crate::msg::msg;
use crate::{ConnForm, Msg};

/// Everything opening a session needs (legacy `ConnectRequest`).
#[derive(Clone)]
pub struct ConnectRequest {
    /// Saved connection id; `None` for an ad-hoc connection.
    pub conn_id: Option<u32>,
    pub label: String,
    /// Contains credentials: never log it unmasked.
    pub uri: String,
    pub read_only: bool,
    pub ssh: Option<SshTunnelConfig>,
    pub environment: String,
    pub color: String,
    pub mcp_access: String,
    /// HTTP CONNECT proxy (SOCKS5 travels in the URI).
    pub proxy: Option<ProxyConfig>,
}

fn s(v: impl Into<SharedString>) -> SharedString {
    v.into()
}

/// Form port text → number: "" = not set, junk = out of range (rejected by the validators).
pub fn parse_port(text: &str) -> Option<i64> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    Some(t.parse::<i64>().unwrap_or(-1))
}

fn port_text(p: Option<i64>) -> SharedString {
    p.map(|v| v.to_string()).unwrap_or_default().into()
}

fn u16_port(p: Option<i64>) -> Option<u16> {
    p.and_then(|v| u16::try_from(v).ok())
}

/// The empty form (legacy `clearForm`).
pub fn cleared() -> ConnForm {
    ConnForm {
        scheme: s("mongodb"),
        host: s("localhost"),
        port: s("27017"),
        auth_method: s("none"),
        mcp_access: s(MCP_ACCESS_READ),
        oidc_mode: s("workforce"),
        oidc_environment: s("azure"),
        proxy_type: s("none"),
        proxy_port: s("1080"),
        ssh_port: s("22"),
        ssh_auth_method: s("password"),
        ..Default::default()
    }
}

/// The structured profile the form describes.
pub fn profile(f: &ConnForm) -> ConnectionProfile {
    ConnectionProfile {
        scheme: Scheme::parse(&f.scheme).unwrap_or_default(),
        host: f.host.to_string(),
        port: parse_port(&f.port),
        auth_method: AuthMethod::parse(&f.auth_method).unwrap_or_default(),
        user: f.user.to_string(),
        auth_source: f.auth_source.to_string(),
        replica_set: f.replica_set.to_string(),
        tls: f.tls,
        extra_options: f.extra_options.to_string(),
        tls_certificate_key_file: f.tls_cert_file.to_string(),
        proxy_type: Some(ProxyType::parse(&f.proxy_type).unwrap_or(ProxyType::None)),
        proxy_host: Some(f.proxy_host.to_string()),
        proxy_port: parse_port(&f.proxy_port),
        proxy_user: Some(f.proxy_user.to_string()),
        gssapi_service_name: Some(f.gssapi_service_name.to_string()),
        gssapi_service_realm: Some(f.gssapi_service_realm.to_string()),
        gssapi_canonicalize: Some(f.gssapi_canonicalize.to_string()),
        oidc_mode: Some(OidcMode::parse(&f.oidc_mode).unwrap_or(OidcMode::Workforce)),
        oidc_environment: OidcEnvironment::parse(&f.oidc_environment),
        oidc_token_resource: Some(f.oidc_token_resource.to_string()),
    }
}

/// Legacy `loadProfile`: copies a profile into the form (secrets and metadata untouched).
pub fn load_profile(f: &mut ConnForm, p: &ConnectionProfile) {
    f.scheme = s(p.scheme.as_str());
    f.host = s(p.host.as_str());
    f.port = port_text(p.port);
    f.auth_method = s(p.auth_method.as_str());
    f.user = s(p.user.as_str());
    f.auth_source = s(p.auth_source.as_str());
    f.replica_set = s(p.replica_set.as_str());
    f.tls = p.tls;
    f.extra_options = s(p.extra_options.as_str());
    f.tls_cert_file = s(p.tls_certificate_key_file.as_str());
    f.proxy_type = s(p.proxy_type.unwrap_or(ProxyType::None).as_str());
    let proxy_host = p.proxy_host.clone().unwrap_or_default();
    f.proxy_port = match p.proxy_port {
        Some(v) => port_text(Some(v)),
        None if proxy_host.is_empty() => s("1080"),
        None => SharedString::new(),
    };
    f.proxy_host = s(proxy_host);
    f.proxy_user = s(p.proxy_user.clone().unwrap_or_default());
    f.gssapi_service_name = s(p.gssapi_service_name.clone().unwrap_or_default());
    f.gssapi_service_realm = s(p.gssapi_service_realm.clone().unwrap_or_default());
    f.gssapi_canonicalize = s(p.gssapi_canonicalize.clone().unwrap_or_default());
    f.oidc_mode = s(p.oidc_mode.unwrap_or(OidcMode::Workforce).as_str());
    f.oidc_environment = s(p.oidc_environment.unwrap_or(OidcEnvironment::Azure).as_str());
    f.oidc_token_resource = s(p.oidc_token_resource.clone().unwrap_or_default());
}

/// Core's `SavedConnection` as the domain's `SavedProfile` (same camelCase JSON).
pub fn saved_profile(c: &SavedConnection) -> SavedProfile {
    serde_json::to_value(c).ok().and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
}

fn plain(enc: &str) -> SharedString {
    if enc.is_empty() {
        SharedString::new()
    } else {
        deobfuscate(enc).unwrap_or_default().into()
    }
}

/// The form showing a saved connection (legacy `edit`).
pub fn from_saved(c: &SavedConnection) -> ConnForm {
    let mut f = cleared();
    f.label = s(c.label.as_str());
    load_profile(&mut f, &profile_from_saved(&saved_profile(c)));
    f.password = plain(&c.password_enc);
    f.proxy_password = plain(&c.proxy_password_enc);
    f.aws_session_token = plain(&c.aws_session_token_enc);
    f.tls_cert_password = plain(&c.tls_certificate_key_file_password_enc);
    f.read_only = c.read_only;
    f.environment = s(c.environment.as_str());
    f.color = s(c.color.as_str());
    f.mcp_access = s(clamp_mcp_access(&c.environment, &c.mcp_access));
    f.ssh_enabled = c.ssh_enabled;
    f.ssh_host = s(c.ssh_host.as_str());
    f.ssh_port = s(c.ssh_port.to_string());
    f.ssh_user = s(c.ssh_user.as_str());
    f.ssh_auth_method = s(SshAuthMethod::parse(&c.ssh_auth_method).unwrap_or_default().as_str());
    f.ssh_password = plain(&c.ssh_password_enc);
    f.ssh_key_path = s(c.ssh_private_key_path.as_str());
    f.ssh_passphrase = plain(&c.ssh_passphrase_enc);
    f.ssh_local_port = port_text(c.ssh_local_port.map(i64::from));
    f
}

/// SSH or an HTTP proxy: the driver sees one local endpoint, so replica-set discovery is off.
pub fn tunneled(f: &ConnForm) -> bool {
    f.ssh_enabled || f.proxy_type == "http"
}

fn ssh_auth(f: &ConnForm) -> SshAuthMethod {
    SshAuthMethod::parse(&f.ssh_auth_method).unwrap_or_default()
}

fn ssh_fields(f: &ConnForm) -> SshFormFields {
    SshFormFields {
        enabled: f.ssh_enabled,
        host: f.ssh_host.to_string(),
        port: parse_port(&f.ssh_port),
        user: f.ssh_user.to_string(),
        auth_method: ssh_auth(f),
        private_key_path: f.ssh_key_path.to_string(),
        local_port: local_port_or_null(parse_port(&f.ssh_local_port)),
    }
}

fn uri_secrets(f: &ConnForm) -> UriSecrets {
    UriSecrets { proxy_password: Some(f.proxy_password.to_string()), aws_session_token: Some(f.aws_session_token.to_string()) }
}

fn aws_error(f: &ConnForm) -> Result<(), PlanError> {
    if f.auth_method != "aws" {
        return Ok(());
    }
    match aws_credential_problem(&f.user, &f.password, &f.aws_session_token) {
        Some(p) => Err(PlanError::Aws(p)),
        None => Ok(()),
    }
}

/// Validation order of legacy `doSave` (label required; AWS pairing skipped when saving without password).
pub fn validate_save(f: &ConnForm, without_password: bool) -> Result<(), PlanError> {
    let p = profile(f);
    validate_profile(&f.label, &p).map_err(PlanError::Invalid)?;
    if !without_password {
        aws_error(f)?;
    }
    validate_ssh(&ssh_fields(f)).map_err(PlanError::Invalid)?;
    validate_proxy(&p, f.ssh_enabled).map_err(PlanError::Invalid)
}

/// Legacy `validateConnectFields`: like saving, but an ad-hoc connection needs no label.
pub fn validate_connect(f: &ConnForm) -> Result<(), PlanError> {
    let p = profile(f);
    let label = f.label.trim();
    validate_profile(if label.is_empty() { "untitled" } else { label }, &p).map_err(PlanError::Invalid)?;
    aws_error(f)?;
    validate_ssh(&ssh_fields(f)).map_err(PlanError::Invalid)?;
    validate_proxy(&p, f.ssh_enabled).map_err(PlanError::Invalid)
}

/// The URI the driver gets (password included).
pub fn current_uri(f: &ConnForm) -> String {
    build_profile_uri(&normalize_for_tunnel(&profile(f), tunneled(f)), &f.password, &f.tls_cert_password, &uri_secrets(f))
}

/// URI of what the form shows; secrets only when asked for ("Copy URI" / "Copy URI with password").
pub fn form_uri(f: &ConnForm, include_password: bool) -> String {
    let secrets = if include_password { uri_secrets(f) } else { UriSecrets::default() };
    build_profile_uri(&normalize_for_tunnel(&profile(f), tunneled(f)), if include_password { &f.password } else { "" }, "", &secrets)
}

pub fn ssh_config(f: &ConnForm) -> Option<SshTunnelConfig> {
    if !f.ssh_enabled {
        return None;
    }
    let key = ssh_auth(f) == SshAuthMethod::Key;
    Some(SshTunnelConfig {
        enabled: true,
        host: f.ssh_host.to_string(),
        port: u16_port(parse_port(&f.ssh_port)).unwrap_or(22),
        user: f.ssh_user.to_string(),
        auth_method: ssh_auth(f).as_str().to_string(),
        password: if key { String::new() } else { f.ssh_password.to_string() },
        private_key_path: if key { f.ssh_key_path.to_string() } else { String::new() },
        passphrase: if key { f.ssh_passphrase.to_string() } else { String::new() },
        local_port: u16_port(local_port_or_null(parse_port(&f.ssh_local_port))),
    })
}

fn proxy_config(f: &ConnForm, kind: &str) -> ProxyConfig {
    ProxyConfig {
        kind: kind.to_string(),
        host: f.proxy_host.trim().to_string(),
        port: u16_port(parse_port(&f.proxy_port)).unwrap_or(0),
        user: f.proxy_user.to_string(),
        password: f.proxy_password.to_string(),
    }
}

/// The HTTP proxy the app tunnels through; SOCKS5 travels in the URI so is not returned.
pub fn http_proxy(f: &ConnForm) -> Option<ProxyConfig> {
    (f.proxy_type == "http").then(|| proxy_config(f, "http"))
}

/// Any proxy, for the diagnosis (core probes a SOCKS5 proxy itself).
pub fn any_proxy(f: &ConnForm) -> Option<ProxyConfig> {
    match f.proxy_type.as_str() {
        "socks5" | "http" => Some(proxy_config(f, &f.proxy_type)),
        _ => None,
    }
}

/// Validated connect arguments for the form (legacy `connectRequest`).
pub fn connect_request(f: &ConnForm, editing_id: Option<u32>) -> Result<ConnectRequest, PlanError> {
    validate_connect(f)?;
    let uri = current_uri(f);
    let label = f.label.trim();
    Ok(ConnectRequest {
        conn_id: editing_id,
        label: if label.is_empty() { uri.clone() } else { label.to_string() },
        read_only: f.read_only,
        ssh: ssh_config(f),
        environment: f.environment.to_string(),
        color: f.color.to_string(),
        mcp_access: clamp_mcp_access(&f.environment, &f.mcp_access),
        proxy: http_proxy(f),
        uri,
    })
}

/// Connect arguments for a saved connection without loading it into a form (legacy
/// `edit(c)` + `connectRequest()`, via `lumio_domain::connect_plan`).
pub fn saved_request(c: &SavedConnection) -> Result<ConnectRequest, PlanError> {
    let plan = plan_connect(&saved_profile(c))?;
    Ok(ConnectRequest {
        conn_id: Some(plan.connection_id),
        label: plan.label,
        uri: plan.uri,
        read_only: plan.read_only,
        ssh: plan.ssh.map(|s| SshTunnelConfig {
            enabled: true,
            host: s.host,
            port: s.port,
            user: s.user,
            auth_method: s.auth_method.as_str().to_string(),
            password: s.password,
            private_key_path: s.private_key_path,
            passphrase: s.passphrase,
            local_port: s.local_port,
        }),
        mcp_access: clamp_mcp_access(&plan.environment, &c.mcp_access),
        environment: plan.environment,
        color: plan.color,
        proxy: plan.proxy.map(|p| ProxyConfig { kind: p.kind.as_str().to_string(), host: p.host, port: p.port, user: p.user, password: p.password }),
    })
}

/// What gets saved (legacy `toInput`): secrets obfuscated, fields of other auth methods dropped.
pub fn to_input(f: &ConnForm) -> ConnectionInput {
    let p = normalize_for_tunnel(&profile(f), tunneled(f));
    let auth = f.auth_method.as_str();
    let key = ssh_auth(f) == SshAuthMethod::Key;
    let oidc = auth == "oidc";
    let workload = oidc && f.oidc_mode == "workload";
    let kerberos = auth == "kerberos";
    let enc = |on: bool, v: &SharedString| if on { obfuscate(v) } else { String::new() };
    let keep = |on: bool, v: &SharedString| if on { v.to_string() } else { String::new() };
    ConnectionInput {
        label: f.label.trim().to_string(),
        scheme: p.scheme.as_str().to_string(),
        host: f.host.to_string(),
        port: u16_port(parse_port(&f.port)),
        auth_method: auth.to_string(),
        user: f.user.to_string(),
        password_enc: enc(matches!(auth, "password" | "ldap" | "aws"), &f.password),
        auth_source: f.auth_source.to_string(),
        replica_set: p.replica_set,
        tls: f.tls,
        extra_options: f.extra_options.to_string(),
        read_only: f.read_only,
        tls_certificate_key_file: f.tls_cert_file.to_string(),
        tls_certificate_key_file_password_enc: enc(auth == "x509", &f.tls_cert_password),
        ssh_enabled: f.ssh_enabled,
        ssh_host: f.ssh_host.to_string(),
        ssh_port: u16_port(parse_port(&f.ssh_port)).unwrap_or(22),
        ssh_user: f.ssh_user.to_string(),
        ssh_auth_method: ssh_auth(f).as_str().to_string(),
        ssh_password_enc: enc(!key, &f.ssh_password),
        ssh_private_key_path: keep(key, &f.ssh_key_path),
        ssh_passphrase_enc: enc(key, &f.ssh_passphrase),
        ssh_local_port: u16_port(local_port_or_null(parse_port(&f.ssh_local_port))),
        environment: f.environment.to_string(),
        color: f.color.to_string(),
        mcp_access: clamp_mcp_access(&f.environment, &f.mcp_access),
        proxy_type: f.proxy_type.to_string(),
        proxy_host: f.proxy_host.to_string(),
        proxy_port: u16_port(parse_port(&f.proxy_port)),
        proxy_user: f.proxy_user.to_string(),
        proxy_password_enc: enc(f.proxy_type != "none", &f.proxy_password),
        aws_session_token_enc: enc(auth == "aws", &f.aws_session_token),
        gssapi_service_name: keep(kerberos, &f.gssapi_service_name),
        gssapi_service_realm: keep(kerberos, &f.gssapi_service_realm),
        gssapi_canonicalize: keep(kerberos, &f.gssapi_canonicalize),
        oidc_mode: keep(oidc, &f.oidc_mode),
        oidc_environment: keep(workload, &f.oidc_environment),
        oidc_token_resource: keep(workload, &f.oidc_token_resource),
    }
}

/// "Save without password": every `*Enc` field blanked (legacy `withoutSecrets`).
pub fn without_secrets(input: &ConnectionInput) -> ConnectionInput {
    let v = serde_json::to_value(input).unwrap_or_default();
    serde_json::from_value(lumio_domain::vault::without_secrets(&v)).unwrap_or_else(|_| input.clone())
}

/// Blanks the secret fields of the form (after a save without password).
pub fn clear_secrets(f: &mut ConnForm) {
    for v in [&mut f.password, &mut f.proxy_password, &mut f.aws_session_token, &mut f.tls_cert_password, &mut f.ssh_password, &mut f.ssh_passphrase] {
        *v = SharedString::new();
    }
}

/// A pasted URI says nothing about an HTTP proxy (it never travels in a URI), so one set in the form stays.
fn keep_http_proxy(f: &ConnForm, mut p: ConnectionProfile) -> ConnectionProfile {
    if p.proxy_type == Some(ProxyType::Socks5) || f.proxy_type != "http" {
        return p;
    }
    p.proxy_type = Some(ProxyType::Http);
    p.proxy_host = Some(f.proxy_host.to_string());
    p.proxy_port = parse_port(&f.proxy_port);
    p.proxy_user = Some(f.proxy_user.to_string());
    p
}

/// Fills the form from a `mongodb://` / `mongodb+srv://` URI (legacy `fillFromUri`). Returns the number
/// of fields filled, or `None` (form untouched) when the text is not a connection string.
pub fn fill_from_uri(f: &mut ConnForm, text: &str) -> Option<usize> {
    let text = text.trim();
    let lower = text.to_ascii_lowercase();
    if !(lower.starts_with("mongodb://") || lower.starts_with("mongodb+srv://")) {
        return None;
    }
    let parsed = parse_uri(text);
    if parsed.profile.host.is_empty() {
        return None;
    }
    let before_profile = profile(f);
    let before_password = f.password.clone();
    let socks = parsed.profile.proxy_type == Some(ProxyType::Socks5);
    let p = keep_http_proxy(f, parsed.profile.clone());
    load_profile(f, &p);
    f.password = s(parsed.password.as_str());
    f.tls_cert_password = s(parsed.cert_key_password.as_str());
    f.proxy_password = match parsed.proxy_password {
        Some(pw) => s(pw),
        None if socks => SharedString::new(),
        None => f.proxy_password.clone(),
    };
    f.aws_session_token = s(parsed.aws_session_token.unwrap_or_default());
    let mut filled = changed_field_count(&before_profile, &parsed.profile) + usize::from(f.password != before_password);
    if f.label.trim().is_empty() {
        f.label = s(suggest_label_from_host(&parsed.profile.host));
        filled += 1;
    }
    Some(filled)
}

/// The message key of a validator's English text (the validators in `lumio_domain::connections`
/// return the legacy English sentence; the app shows it translated — legacy showed it in English).
pub fn validation_key(text: &str) -> Option<&'static str> {
    Some(match text {
        "Connection name must not be empty." => "conn_val_name_empty",
        "Host must not be empty." => "conn_val_host_empty",
        "Port must be between 1 and 65535." => "conn_val_port_range",
        "User is required for this authentication method." => "conn_val_user_required",
        "Client certificate file is required for X.509 authentication." => "conn_val_x509_cert",
        "Kerberos principal (user@REALM) is required." => "conn_val_kerberos_principal",
        "Choose the environment (Azure, GCP or Kubernetes) the workload runs in." => "conn_val_oidc_env",
        "The token resource (audience) is required for this environment." => "conn_val_oidc_resource",
        "An SSH tunnel and a proxy cannot be used together." => "conn_val_ssh_proxy_conflict",
        "Proxy host must not be empty." => "conn_val_proxy_host_empty",
        "Proxy port must be between 1 and 65535." => "conn_val_proxy_port_range",
        "An HTTP proxy needs a single direct host (no mongodb+srv, no replica set seed list); use SOCKS5 instead." => "conn_val_http_proxy_single_host",
        "SSH host must not be empty." => "conn_val_ssh_host_empty",
        "SSH port must be between 1 and 65535." => "conn_val_ssh_port_range",
        "Local port must be between 1 and 65535 (or empty for automatic)." => "conn_val_local_port_range",
        "SSH user is required." => "conn_val_ssh_user_required",
        "Private key file is required for key-based SSH auth." => "conn_val_ssh_key_required",
        _ => return None,
    })
}

/// The window message for a form / plan error.
pub fn plan_error_msg(e: &PlanError) -> Msg {
    use lumio_domain::connections::AwsCredentialProblem as A;
    match e {
        PlanError::Invalid(text) => match validation_key(text) {
            Some(key) => msg(key, &[]),
            None => crate::msg::raw(*text),
        },
        PlanError::Aws(A::NeedsKeyId) => msg("conn_aws_needs_key_id", &[]),
        PlanError::Aws(A::NeedsSecret) => msg("conn_aws_needs_secret", &[]),
        PlanError::UnreadableSecret(field) => msg("conn_secret_unreadable", &[field]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumio_domain::connections::validate_ssh;

    fn form() -> ConnForm {
        let mut f = cleared();
        f.label = "Local".into();
        f
    }

    fn err_key(r: Result<(), PlanError>) -> String {
        plan_error_msg(&r.unwrap_err()).key.to_string()
    }

    #[test]
    fn a_cleared_form_is_valid_to_connect_but_needs_a_name_to_save() {
        let f = cleared();
        assert!(validate_connect(&f).is_ok());
        assert_eq!(err_key(validate_save(&f, false)), "conn_val_name_empty");
        assert_eq!(current_uri(&f), "mongodb://localhost:27017/");
    }

    #[test]
    fn validation_follows_the_legacy_order_and_maps_to_message_keys() {
        let mut f = form();
        f.host = "".into();
        assert_eq!(err_key(validate_save(&f, false)), "conn_val_host_empty");
        f.host = "h".into();
        f.port = "99999".into();
        assert_eq!(err_key(validate_save(&f, false)), "conn_val_port_range");
        f.port = "abc".into();
        assert_eq!(err_key(validate_save(&f, false)), "conn_val_port_range", "junk is rejected, not ignored");
        f.port = "".into();
        f.auth_method = "password".into();
        assert_eq!(err_key(validate_save(&f, false)), "conn_val_user_required");
        f.auth_method = "aws".into();
        f.password = "secret".into();
        assert_eq!(err_key(validate_save(&f, false)), "conn_aws_needs_key_id");
        assert!(validate_save(&f, true).is_ok(), "AWS pairing is not checked when saving without password");
        f.auth_method = "none".into();
        f.ssh_enabled = true;
        assert_eq!(err_key(validate_save(&f, false)), "conn_val_ssh_host_empty");
        f.ssh_host = "bastion".into();
        f.ssh_user = "me".into();
        f.proxy_type = "socks5".into();
        f.proxy_host = "p".into();
        assert_eq!(err_key(validate_save(&f, false)), "conn_val_ssh_proxy_conflict");
    }

    #[test]
    fn every_validator_message_has_a_key() {
        let texts = [
            "Connection name must not be empty.",
            "Host must not be empty.",
            "Port must be between 1 and 65535.",
            "User is required for this authentication method.",
            "Client certificate file is required for X.509 authentication.",
            "Kerberos principal (user@REALM) is required.",
            "Choose the environment (Azure, GCP or Kubernetes) the workload runs in.",
            "The token resource (audience) is required for this environment.",
            "An SSH tunnel and a proxy cannot be used together.",
            "Proxy host must not be empty.",
            "Proxy port must be between 1 and 65535.",
            "An HTTP proxy needs a single direct host (no mongodb+srv, no replica set seed list); use SOCKS5 instead.",
            "SSH host must not be empty.",
            "SSH port must be between 1 and 65535.",
            "Local port must be between 1 and 65535 (or empty for automatic).",
            "SSH user is required.",
            "Private key file is required for key-based SSH auth.",
        ];
        for t in texts {
            assert!(validation_key(t).is_some(), "{t}");
        }
        // The list above really is what the domain returns (spot-check one that is easy to trigger).
        let e = validate_ssh(&SshFormFields { enabled: true, host: "h".into(), user: "u".into(), auth_method: SshAuthMethod::Key, ..Default::default() }).unwrap_err();
        assert!(validation_key(e).is_some(), "{e}");
    }

    #[test]
    fn paste_fills_the_form_counts_fields_and_suggests_a_label() {
        let mut f = cleared();
        let n = fill_from_uri(&mut f, "mongodb://alice:pw@db.example.com:27018/?authSource=admin").unwrap();
        assert_eq!(f.host, "db.example.com");
        assert_eq!(f.port, "27018");
        assert_eq!(f.user, "alice");
        assert_eq!(f.password, "pw");
        assert_eq!(f.auth_method, "password");
        assert_eq!(f.label, "db");
        assert!(n >= 5, "{n}");
        assert_eq!(fill_from_uri(&mut f, "http://nope"), None);
        assert_eq!(f.host, "db.example.com", "an invalid paste leaves the form untouched");
    }

    #[test]
    fn a_pasted_uri_keeps_an_http_proxy_set_in_the_form() {
        let mut f = cleared();
        f.proxy_type = "http".into();
        f.proxy_host = "proxy.corp".into();
        f.proxy_port = "3128".into();
        fill_from_uri(&mut f, "mongodb://h1/").unwrap();
        assert_eq!(f.proxy_type, "http");
        assert_eq!(f.proxy_host, "proxy.corp");
        assert_eq!(f.proxy_port, "3128");
    }

    #[test]
    fn save_input_drops_fields_of_other_auth_methods_and_obfuscates_secrets() {
        let mut f = form();
        f.auth_method = "password".into();
        f.user = "u".into();
        f.password = "pw".into();
        f.gssapi_service_name = "svc".into();
        f.tls_cert_password = "x".into();
        let i = to_input(&f);
        assert_eq!(deobfuscate(&i.password_enc).unwrap(), "pw");
        assert_eq!(i.gssapi_service_name, "");
        assert_eq!(i.tls_certificate_key_file_password_enc, "");
        assert_eq!(i.port, Some(27017));
        assert_eq!(i.ssh_port, 22);
        assert_eq!(i.mcp_access, "read");
        let w = without_secrets(&i);
        assert_eq!(w.password_enc, "");
        assert_eq!(w.user, "u");
    }

    #[test]
    fn prod_never_keeps_mcp_write() {
        let mut f = form();
        f.environment = "prod".into();
        f.mcp_access = "write".into();
        assert_eq!(to_input(&f).mcp_access, "read");
        assert_eq!(connect_request(&f, None).unwrap().mcp_access, "read");
    }

    #[test]
    fn a_saved_connection_round_trips_through_the_form() {
        let mut f = form();
        f.auth_method = "password".into();
        f.user = "u".into();
        f.password = "pw".into();
        f.environment = "staging".into();
        f.ssh_enabled = true;
        f.ssh_host = "b".into();
        f.ssh_user = "me".into();
        f.ssh_password = "sp".into();
        f.ssh_local_port = "0".into();
        let input = to_input(&f);
        let saved: SavedConnection = serde_json::from_value({
            let mut v = serde_json::to_value(&input).unwrap();
            v["id"] = 7.into();
            v
        })
        .unwrap();
        let back = from_saved(&saved);
        assert_eq!(back.password, "pw");
        assert_eq!(back.ssh_password, "sp");
        assert_eq!(back.ssh_local_port, "", "0 means automatic");
        assert_eq!(back.environment, "staging");
        let form_req = connect_request(&back, Some(7)).unwrap();
        let saved_req = saved_request(&saved).unwrap();
        assert_eq!(form_req.uri, saved_req.uri, "form and connect_plan build the same URI");
        assert_eq!(saved_req.conn_id, Some(7));
        assert_eq!(saved_req.ssh.unwrap().password, "sp");
    }

    #[test]
    fn copy_uri_leaves_secrets_out_unless_asked() {
        let mut f = form();
        f.auth_method = "password".into();
        f.user = "u".into();
        f.password = "pw".into();
        assert!(!form_uri(&f, false).contains("pw"));
        assert!(form_uri(&f, true).contains("pw"));
    }
}

//! Validation of a structured connection profile before connecting / saving.
//! Port of `legacy/web/src/lib/domain/connections.ts`. Error texts are the legacy English ones.

use crate::connuri::{oidc_needs_resource, string_enum, AuthMethod, ConnectionProfile, OidcMode, ProxyType, Scheme};
use crate::js::trim;

/// `Ok(())` or the user-facing error message (TS `ValidationResult`).
pub type ValidationResult = Result<(), &'static str>;

fn port_out_of_range(p: i64) -> bool {
    !(1..=65535).contains(&p)
}

fn blank(s: &str) -> bool {
    trim(s).is_empty()
}

/// Validate a structured connection profile for the session form.
pub fn validate_profile(label: &str, p: &ConnectionProfile) -> ValidationResult {
    if blank(label) {
        return Err("Connection name must not be empty.");
    }
    if blank(&p.host) {
        return Err("Host must not be empty.");
    }
    if p.port.is_some_and(port_out_of_range) {
        return Err("Port must be between 1 and 65535.");
    }
    if matches!(p.auth_method, AuthMethod::Password | AuthMethod::Ldap) && blank(&p.user) {
        return Err("User is required for this authentication method.");
    }
    if p.auth_method == AuthMethod::X509 && blank(&p.tls_certificate_key_file) {
        return Err("Client certificate file is required for X.509 authentication.");
    }
    if p.auth_method == AuthMethod::Kerberos && blank(&p.user) {
        return Err("Kerberos principal (user@REALM) is required.");
    }
    if p.auth_method == AuthMethod::Oidc && p.oidc_mode == Some(OidcMode::Workload) {
        // `OidcEnvironment` only holds known values, so "unknown" collapses into "absent".
        if p.oidc_environment.is_none() {
            return Err("Choose the environment (Azure, GCP or Kubernetes) the workload runs in.");
        }
        if oidc_needs_resource(p.oidc_environment) && blank(p.oidc_token_resource.as_deref().unwrap_or("")) {
            return Err("The token resource (audience) is required for this environment.");
        }
    }
    validate_proxy(p, false)
}

/// Validate the proxy settings of a profile. `ssh_enabled`: an SSH tunnel and a proxy cannot be combined.
pub fn validate_proxy(p: &ConnectionProfile, ssh_enabled: bool) -> ValidationResult {
    let kind = p.proxy_type.unwrap_or(ProxyType::None);
    if kind == ProxyType::None {
        return Ok(());
    }
    if ssh_enabled {
        return Err("An SSH tunnel and a proxy cannot be used together.");
    }
    if blank(p.proxy_host.as_deref().unwrap_or("")) {
        return Err("Proxy host must not be empty.");
    }
    match p.proxy_port {
        Some(port) if !port_out_of_range(port) => {}
        _ => return Err("Proxy port must be between 1 and 65535."),
    }
    if kind == ProxyType::Http && (p.scheme == Scheme::MongodbSrv || p.host.contains(',')) {
        return Err("An HTTP proxy needs a single direct host (no mongodb+srv, no replica set seed list); use SOCKS5 instead.");
    }
    Ok(())
}

/// What is wrong with a MONGODB-AWS credential set (TS `"needs_key_id" | "needs_secret"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AwsCredentialProblem {
    NeedsKeyId,
    NeedsSecret,
}

impl AwsCredentialProblem {
    /// The legacy message-key suffix.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NeedsKeyId => "needs_key_id",
            Self::NeedsSecret => "needs_secret",
        }
    }
}

/// MONGODB-AWS credentials come as a pair; all empty means "use the environment / instance profile".
pub fn aws_credential_problem(key_id: &str, secret: &str, session_token: &str) -> Option<AwsCredentialProblem> {
    let key = !blank(key_id);
    if !key && (!secret.is_empty() || !session_token.is_empty()) {
        return Some(AwsCredentialProblem::NeedsKeyId);
    }
    if key && secret.is_empty() {
        return Some(AwsCredentialProblem::NeedsSecret);
    }
    None
}

/// A cleared or zero local-port field means "automatic".
pub fn local_port_or_null(v: Option<i64>) -> Option<i64> {
    v.filter(|p| *p != 0)
}

string_enum!(
    /// SSH tunnel authentication.
    #[derive(Default)]
    SshAuthMethod { #[default] Password => "password", Key => "key" }
);

/// The SSH tunnel section of the form.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SshFormFields {
    pub enabled: bool,
    pub host: String,
    pub port: Option<i64>,
    pub user: String,
    pub auth_method: SshAuthMethod,
    pub private_key_path: String,
    pub local_port: Option<i64>,
}

/// Validate the SSH tunnel section of the form; a disabled tunnel is always valid.
pub fn validate_ssh(s: &SshFormFields) -> ValidationResult {
    if !s.enabled {
        return Ok(());
    }
    if blank(&s.host) {
        return Err("SSH host must not be empty.");
    }
    if s.port.is_some_and(port_out_of_range) {
        return Err("SSH port must be between 1 and 65535.");
    }
    if s.local_port.is_some_and(port_out_of_range) {
        return Err("Local port must be between 1 and 65535 (or empty for automatic).");
    }
    if blank(&s.user) {
        return Err("SSH user is required.");
    }
    if s.auth_method == SshAuthMethod::Key && blank(&s.private_key_path) {
        return Err("Private key file is required for key-based SSH auth.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connuri::OidcEnvironment;

    fn ok() -> ConnectionProfile {
        ConnectionProfile { host: "localhost".into(), port: Some(27017), ..Default::default() }
    }
    fn s(v: &str) -> Option<String> {
        Some(v.into())
    }

    // describe("validateProfile")
    #[test]
    fn accepts_a_valid_profile() {
        assert_eq!(validate_profile("Local", &ok()), Ok(()));
    }
    #[test]
    fn rejects_empty_label() {
        assert!(validate_profile("  ", &ok()).is_err());
    }
    #[test]
    fn rejects_empty_host() {
        assert!(validate_profile("L", &ConnectionProfile { host: "".into(), ..ok() }).is_err());
    }
    #[test]
    fn rejects_out_of_range_port() {
        assert!(validate_profile("L", &ConnectionProfile { port: Some(0), ..ok() }).is_err());
        assert!(validate_profile("L", &ConnectionProfile { port: Some(70000), ..ok() }).is_err());
    }
    #[test]
    fn rejects_password_auth_with_empty_user() {
        assert!(validate_profile("L", &ConnectionProfile { auth_method: AuthMethod::Password, user: "".into(), ..ok() }).is_err());
    }
    /// TS "rejects NaN port": an `i64` cannot be NaN; the nearest representable invalid input is negative.
    #[test]
    fn rejects_negative_port() {
        assert!(validate_profile("L", &ConnectionProfile { port: Some(-1), ..ok() }).is_err());
    }

    // describe("validateProfile — x509/ldap")
    #[test]
    fn rejects_ldap_auth_with_empty_user() {
        assert!(validate_profile("L", &ConnectionProfile { auth_method: AuthMethod::Ldap, ..ok() }).is_err());
    }
    #[test]
    fn accepts_ldap_auth_with_a_user() {
        assert_eq!(validate_profile("L", &ConnectionProfile { auth_method: AuthMethod::Ldap, user: "bob".into(), ..ok() }), Ok(()));
    }
    #[test]
    fn rejects_x509_auth_with_no_certificate_file() {
        assert!(validate_profile("L", &ConnectionProfile { auth_method: AuthMethod::X509, ..ok() }).is_err());
    }
    #[test]
    fn accepts_x509_auth_with_a_certificate_file() {
        let p = ConnectionProfile { auth_method: AuthMethod::X509, tls_certificate_key_file: "/c.pem".into(), ..ok() };
        assert_eq!(validate_profile("L", &p), Ok(()));
    }

    // describe("validateSsh")
    fn disabled() -> SshFormFields {
        SshFormFields { port: Some(22), ..Default::default() }
    }
    fn on() -> SshFormFields {
        SshFormFields { enabled: true, host: "b".into(), user: "u".into(), ..disabled() }
    }
    #[test]
    fn accepts_a_disabled_tunnel_regardless_of_other_fields() {
        assert_eq!(validate_ssh(&disabled()), Ok(()));
    }
    #[test]
    fn rejects_an_enabled_tunnel_with_empty_host() {
        assert!(validate_ssh(&SshFormFields { enabled: true, user: "u".into(), ..disabled() }).is_err());
    }
    #[test]
    fn rejects_an_enabled_tunnel_with_empty_user() {
        assert!(validate_ssh(&SshFormFields { enabled: true, host: "bastion".into(), ..disabled() }).is_err());
    }
    #[test]
    fn rejects_out_of_range_ssh_port() {
        assert!(validate_ssh(&SshFormFields { port: Some(0), ..on() }).is_err());
        assert!(validate_ssh(&SshFormFields { port: Some(70000), ..on() }).is_err());
    }
    #[test]
    fn rejects_key_auth_with_no_private_key_path() {
        assert!(validate_ssh(&SshFormFields { auth_method: SshAuthMethod::Key, ..on() }).is_err());
    }
    #[test]
    fn accepts_key_auth_with_a_private_key_path() {
        assert_eq!(validate_ssh(&SshFormFields { auth_method: SshAuthMethod::Key, private_key_path: "/k".into(), ..on() }), Ok(()));
    }
    /// TS also rejects `localPort: 1.5`; an `i64` cannot hold a fraction, so that assertion has no Rust form.
    #[test]
    fn accepts_an_empty_or_in_range_local_port_and_rejects_an_out_of_range_one() {
        assert_eq!(validate_ssh(&SshFormFields { local_port: None, ..on() }), Ok(()));
        assert_eq!(validate_ssh(&SshFormFields { local_port: Some(27018), ..on() }), Ok(()));
        assert!(validate_ssh(&SshFormFields { local_port: Some(70000), ..on() }).is_err());
        assert!(validate_ssh(&SshFormFields { local_port: Some(-1), ..on() }).is_err());
    }
    #[test]
    fn accepts_password_auth_with_an_empty_password() {
        assert_eq!(validate_ssh(&SshFormFields { auth_method: SshAuthMethod::Password, ..on() }), Ok(()));
    }

    // describe("validateProxy")
    fn socks() -> ConnectionProfile {
        ConnectionProfile { proxy_type: Some(ProxyType::Socks5), proxy_host: s("proxy.local"), proxy_port: Some(1080), ..ok() }
    }
    #[test]
    fn accepts_no_proxy_and_a_complete_socks5_proxy() {
        assert_eq!(validate_proxy(&ok(), false), Ok(()));
        assert_eq!(validate_proxy(&socks(), false), Ok(()));
        assert_eq!(validate_profile("L", &socks()), Ok(()));
    }
    #[test]
    fn rejects_http_proxy_with_srv() {
        let http = ConnectionProfile { proxy_type: Some(ProxyType::Http), proxy_host: s("p"), proxy_port: Some(3128), ..ok() };
        assert!(validate_proxy(&ConnectionProfile { scheme: Scheme::MongodbSrv, port: None, ..http.clone() }, false).is_err());
        assert!(validate_proxy(&ConnectionProfile { host: "a:1,b:2".into(), port: None, ..http.clone() }, false).is_err());
        assert_eq!(validate_proxy(&http, false), Ok(()));
        // SOCKS5 is applied by the driver to every host, so SRV is fine there.
        assert_eq!(validate_proxy(&ConnectionProfile { scheme: Scheme::MongodbSrv, port: None, ..socks() }, false), Ok(()));
    }
    #[test]
    fn rejects_ssh_plus_proxy() {
        assert!(validate_proxy(&socks(), true).is_err());
        assert_eq!(validate_proxy(&ok(), true), Ok(()));
    }
    #[test]
    fn requires_a_proxy_host_and_a_valid_port() {
        assert!(validate_proxy(&ConnectionProfile { proxy_host: s(" "), ..socks() }, false).is_err());
        assert!(validate_proxy(&ConnectionProfile { proxy_port: None, ..socks() }, false).is_err());
        assert!(validate_proxy(&ConnectionProfile { proxy_port: Some(70000), ..socks() }, false).is_err());
    }

    // describe("validateProfile — kerberos")
    #[test]
    fn kerberos_requires_a_principal() {
        assert!(validate_profile("L", &ConnectionProfile { auth_method: AuthMethod::Kerberos, ..ok() }).is_err());
        let p = ConnectionProfile { auth_method: AuthMethod::Kerberos, user: "bob@EXAMPLE.COM".into(), ..ok() };
        assert_eq!(validate_profile("L", &p), Ok(()));
    }

    // describe("awsCredentialProblem")
    #[test]
    fn allows_all_empty_and_a_complete_pair() {
        assert_eq!(aws_credential_problem("", "", ""), None);
        assert_eq!(aws_credential_problem("AKIA", "sec", ""), None);
        assert_eq!(aws_credential_problem("AKIA", "sec", "tok"), None);
    }
    #[test]
    fn rejects_aws_secret_without_key_id() {
        assert_eq!(aws_credential_problem("", "sec", ""), Some(AwsCredentialProblem::NeedsKeyId));
        assert_eq!(aws_credential_problem(" ", "", "tok"), Some(AwsCredentialProblem::NeedsKeyId));
    }
    #[test]
    fn rejects_aws_key_id_without_secret() {
        assert_eq!(aws_credential_problem("AKIA", "", ""), Some(AwsCredentialProblem::NeedsSecret));
        assert_eq!(aws_credential_problem("AKIA", "", "tok"), Some(AwsCredentialProblem::NeedsSecret));
    }

    // describe("validateProfile — oidc")
    fn oidc() -> ConnectionProfile {
        ConnectionProfile { host: "h".into(), port: Some(27017), auth_method: AuthMethod::Oidc, oidc_mode: Some(OidcMode::Workforce), ..Default::default() }
    }
    #[test]
    fn workforce_needs_nothing_but_a_host() {
        assert!(validate_profile("x", &oidc()).is_ok());
        assert!(validate_profile("x", &ConnectionProfile { oidc_mode: None, ..oidc() }).is_ok());
    }
    #[test]
    fn workload_needs_a_known_environment_and_a_resource_for_azure_and_gcp() {
        let w = ConnectionProfile { oidc_mode: Some(OidcMode::Workload), ..oidc() };
        let env = |e, r: Option<String>| ConnectionProfile { oidc_environment: Some(e), oidc_token_resource: r, ..w.clone() };
        assert!(validate_profile("x", &w).is_err());
        assert!(validate_profile("x", &env(OidcEnvironment::Azure, None)).is_err());
        assert!(validate_profile("x", &env(OidcEnvironment::Azure, s("  "))).is_err());
        assert!(validate_profile("x", &env(OidcEnvironment::Gcp, s("aud"))).is_ok());
        assert!(validate_profile("x", &env(OidcEnvironment::K8s, None)).is_ok());
    }

    // describe("localPortOrNull") — the NaN case has no `i64` form.
    #[test]
    fn maps_a_cleared_or_zero_field_to_null_and_keeps_a_real_port() {
        assert_eq!(local_port_or_null(None), None);
        assert_eq!(local_port_or_null(Some(0)), None);
        assert_eq!(local_port_or_null(Some(27018)), Some(27018));
    }
}

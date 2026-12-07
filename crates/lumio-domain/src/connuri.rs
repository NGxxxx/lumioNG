//! Bidirectional codec between a structured connection profile and a Mongo connection URI.
//! Pure; no network. The round-trip `parse_uri(&build_profile_uri(p, ..))` == `p` is the contract.
//! Port of `legacy/web/src/lib/domain/connuri.ts`.

use crate::js::{encode_uri_component as enc, parse_int, safe_decode, trim};
use serde::{Deserialize, Serialize};

macro_rules! string_enum {
    ($(#[$m:meta])* $name:ident { $($(#[$vm:meta])* $variant:ident => $s:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
        pub enum $name { $($(#[$vm])* #[serde(rename = $s)] $variant),+ }
        impl $name {
            /// The wire / persisted spelling.
            pub fn as_str(self) -> &'static str { match self { $(Self::$variant => $s),+ } }
            /// The value spelled `s` exactly; `None` for anything else (including "").
            pub fn parse(s: &str) -> Option<Self> { match s { $($s => Some(Self::$variant),)+ _ => None } }
        }
    };
}
pub(crate) use string_enum;

string_enum!(
    /// URI scheme.
    #[derive(Default)]
    Scheme { #[default] Mongodb => "mongodb", MongodbSrv => "mongodb+srv" }
);
string_enum!(
    #[derive(Default)]
    AuthMethod {
        #[default] None => "none", Password => "password", X509 => "x509", Ldap => "ldap",
        Aws => "aws", Kerberos => "kerberos", Oidc => "oidc",
    }
);
string_enum!(
    /// "socks5" travels in the URI (driver-native); "http" is handled by the app (CONNECT tunnel)
    /// and never appears in the URI.
    ProxyType { None => "none", Socks5 => "socks5", Http => "http" }
);
string_enum!(
    /// MONGODB-OIDC. Workforce: browser sign-in, `user` is only a username hint.
    /// Workload: the machine identity of `oidc_environment`, with `oidc_token_resource` as audience.
    OidcMode { Workforce => "workforce", Workload => "workload" }
);
string_enum!(OidcEnvironment { Azure => "azure", Gcp => "gcp", K8s => "k8s" });

pub const OIDC_ENVIRONMENTS: [OidcEnvironment; 3] = [OidcEnvironment::Azure, OidcEnvironment::Gcp, OidcEnvironment::K8s];

/// Whether the workload environment takes a TOKEN_RESOURCE (k8s reads its own token file).
pub fn oidc_needs_resource(env: Option<OidcEnvironment>) -> bool {
    matches!(env, Some(OidcEnvironment::Azure | OidcEnvironment::Gcp))
}

/// A structured connection profile. The `Option` fields are the TS optional properties: `None`
/// is "absent" (= default). Ports are `i64` rather than `u16` because the form may hold an
/// out-of-range value that validation must be able to see and reject (TS `number`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionProfile {
    pub scheme: Scheme,
    pub host: String,
    pub port: Option<i64>,
    pub auth_method: AuthMethod,
    pub user: String,
    pub auth_source: String,
    pub replica_set: String,
    pub tls: bool,
    /// Raw query fragment, no leading "?"/"&".
    pub extra_options: String,
    /// Path; x509 only.
    pub tls_certificate_key_file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_type: Option<ProxyType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_port: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_user: Option<String>,
    /// Kerberos (GSSAPI) mechanism properties; empty = driver default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gssapi_service_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gssapi_service_realm: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gssapi_canonicalize: Option<String>,
    /// Absent = workforce.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oidc_mode: Option<OidcMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oidc_environment: Option<OidcEnvironment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oidc_token_resource: Option<String>,
}

/// Secrets that live in the URI but outside the profile (never stored in the profile object).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UriSecrets {
    pub proxy_password: Option<String>,
    pub aws_session_token: Option<String>,
}

/// Result of [`parse_uri`]. `proxy_password` / `aws_session_token` are `Some` only when non-empty.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedUri {
    pub profile: ConnectionProfile,
    pub password: String,
    pub cert_key_password: String,
    pub proxy_password: Option<String>,
    pub aws_session_token: Option<String>,
}

fn opt_str(o: &Option<String>) -> &str {
    o.as_deref().unwrap_or("")
}

/// `:[0-9]+$`
fn ends_with_port(host: &str) -> bool {
    match host.rfind(':') {
        Some(i) => {
            let tail = &host[i + 1..];
            !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit())
        }
        None => false,
    }
}

fn host_has_port(host: &str) -> bool {
    host.contains(',') || ends_with_port(host)
}

pub fn build_profile_uri(p: &ConnectionProfile, password: &str, cert_key_password: &str, secrets: &UriSecrets) -> String {
    use AuthMethod as A;
    let m = p.auth_method;
    let is_ldap = m == A::Ldap;
    let is_x509 = m == A::X509;
    let is_aws = m == A::Aws;
    let is_kerberos = m == A::Kerberos;
    let is_oidc = m == A::Oidc;
    let oidc_workload = is_oidc && p.oidc_mode == Some(OidcMode::Workload);
    // Workforce: the user name is a sign-in hint. Workload: only Azure takes one (the managed identity's client id).
    let oidc_user = is_oidc && (!oidc_workload || p.oidc_environment == Some(OidcEnvironment::Azure));
    let auth_source = if is_ldap || is_aws || is_kerberos || is_oidc { "$external" } else { p.auth_source.as_str() };
    let forced_tls = p.tls || is_ldap || is_x509;

    let mut uri = format!("{}://", p.scheme.as_str());
    if (m == A::Password || is_ldap || is_aws || is_kerberos || oidc_user) && !p.user.is_empty() {
        uri += &enc(&p.user);
        if !password.is_empty() && !is_kerberos && !is_oidc {
            uri.push(':');
            uri += &enc(password);
        }
        uri.push('@');
    }
    uri += &p.host;
    if p.scheme == Scheme::Mongodb && !host_has_port(&p.host) {
        if let Some(port) = p.port {
            uri += &format!(":{port}");
        }
    }
    let mut params: Vec<String> = Vec::new();
    if !auth_source.is_empty() {
        params.push(format!("authSource={}", enc(auth_source)));
    }
    if !p.replica_set.is_empty() {
        params.push(format!("replicaSet={}", enc(&p.replica_set)));
    }
    if forced_tls {
        params.push("tls=true".into());
    }
    if is_x509 {
        params.push("authMechanism=MONGODB-X509".into());
        if !p.tls_certificate_key_file.is_empty() {
            params.push(format!("tlsCertificateKeyFile={}", enc(&p.tls_certificate_key_file)));
        }
        if !cert_key_password.is_empty() {
            params.push(format!("tlsCertificateKeyFilePassword={}", enc(cert_key_password)));
        }
    } else if is_ldap {
        params.push("authMechanism=PLAIN".into());
    } else if is_aws {
        params.push("authMechanism=MONGODB-AWS".into());
        // Empty credentials: the driver falls back to the environment / instance profile / ECS / EKS.
        let token = opt_str(&secrets.aws_session_token);
        if !token.is_empty() {
            params.push(format!("authMechanismProperties=AWS_SESSION_TOKEN:{}", enc(token)));
        }
    } else if is_oidc {
        params.push("authMechanism=MONGODB-OIDC".into());
        if let (true, Some(env)) = (oidc_workload, p.oidc_environment) {
            let mut props = vec![format!("ENVIRONMENT:{}", env.as_str())];
            let resource = trim(opt_str(&p.oidc_token_resource));
            if oidc_needs_resource(Some(env)) && !resource.is_empty() {
                props.push(format!("TOKEN_RESOURCE:{}", enc(resource)));
            }
            params.push(format!("authMechanismProperties={}", props.join(",")));
        }
    } else if is_kerberos {
        params.push("authMechanism=GSSAPI".into());
        let mut props: Vec<String> = Vec::new();
        for (name, v) in [
            ("SERVICE_NAME", &p.gssapi_service_name),
            ("SERVICE_REALM", &p.gssapi_service_realm),
            ("CANONICALIZE_HOST_NAME", &p.gssapi_canonicalize),
        ] {
            if !opt_str(v).is_empty() {
                props.push(format!("{name}:{}", enc(opt_str(v))));
            }
        }
        if !props.is_empty() {
            params.push(format!("authMechanismProperties={}", props.join(",")));
        }
    }
    if p.proxy_type == Some(ProxyType::Socks5) && !opt_str(&p.proxy_host).is_empty() {
        params.push(format!("proxyHost={}", enc(opt_str(&p.proxy_host))));
        if let Some(port) = p.proxy_port {
            params.push(format!("proxyPort={port}"));
        }
        if !opt_str(&p.proxy_user).is_empty() {
            params.push(format!("proxyUsername={}", enc(opt_str(&p.proxy_user))));
        }
        let pw = opt_str(&secrets.proxy_password);
        if !pw.is_empty() {
            params.push(format!("proxyPassword={}", enc(pw)));
        }
    }
    let extra = trim(&p.extra_options).trim_start_matches(['?', '&']);
    if !extra.is_empty() {
        params.push(extra.to_string());
    }
    uri.push('/');
    if !params.is_empty() {
        uri.push('?');
        uri += &params.join("&");
    }
    uri
}

/// Strips a case-insensitive `mongodb://` / `mongodb+srv://` prefix (`/^(mongodb(?:\+srv)?):\/\/(.*)$/i`).
/// The JS `.` does not match line terminators, so a remainder containing one is no match.
fn split_scheme(uri: &str) -> Option<(Scheme, &str)> {
    let starts = |prefix: &str| uri.len() >= prefix.len() && uri.is_char_boundary(prefix.len()) && uri[..prefix.len()].eq_ignore_ascii_case(prefix);
    let (scheme, rest) = if starts("mongodb+srv://") {
        (Scheme::MongodbSrv, &uri["mongodb+srv://".len()..])
    } else if starts("mongodb://") {
        (Scheme::Mongodb, &uri["mongodb://".len()..])
    } else {
        return None;
    };
    if rest.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
        return None;
    }
    Some((scheme, rest))
}

/// Best-effort parse of a connection URI; never fails (a non-URI gives a blank profile).
pub fn parse_uri(uri: &str) -> ParsedUri {
    let Some((scheme, rest)) = split_scheme(trim(uri)) else {
        return ParsedUri::default();
    };
    let (mut rest, query) = match rest.find('?') {
        Some(q) => (&rest[..q], &rest[q + 1..]),
        None => (rest, ""),
    };
    if let Some(s) = rest.find('/') {
        rest = &rest[..s];
    }

    let mut user = String::new();
    let mut password = String::new();
    let mut auth_method = AuthMethod::None;
    if let Some(at) = rest.rfind('@') {
        let userinfo = &rest[..at];
        rest = &rest[at + 1..];
        match userinfo.find(':') {
            Some(c) => {
                user = safe_decode(&userinfo[..c]);
                password = safe_decode(&userinfo[c + 1..]);
            }
            None => user = safe_decode(userinfo),
        }
        auth_method = AuthMethod::Password;
    }

    let mut host = rest.to_string();
    let mut port = None;
    if scheme == Scheme::Mongodb && !host.contains(',') && ends_with_port(&host) {
        let c = host.rfind(':').unwrap_or(0);
        port = parse_int(&host[c + 1..]);
        host.truncate(c);
    }

    let (mut auth_source, mut replica_set, mut tls) = (String::new(), String::new(), false);
    let (mut tls_certificate_key_file, mut cert_key_password) = (String::new(), String::new());
    let (mut auth_mechanism, mut mech_props) = (String::new(), "");
    let (mut proxy_host, mut proxy_user, mut proxy_password) = (String::new(), String::new(), String::new());
    let mut proxy_port = None;
    let mut leftover: Vec<String> = Vec::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        match k {
            "authSource" => auth_source = safe_decode(v),
            "replicaSet" => replica_set = safe_decode(v),
            "tls" => tls = v == "true",
            "authMechanism" => auth_mechanism = safe_decode(v),
            "tlsCertificateKeyFile" => tls_certificate_key_file = safe_decode(v),
            "tlsCertificateKeyFilePassword" => cert_key_password = safe_decode(v),
            "authMechanismProperties" => mech_props = v,
            "proxyHost" => proxy_host = safe_decode(v),
            "proxyPort" => proxy_port = parse_int(v),
            "proxyUsername" => proxy_user = safe_decode(v),
            "proxyPassword" => proxy_password = safe_decode(v),
            _ => leftover.push(pair.to_string()),
        }
    }

    auth_method = match auth_mechanism.as_str() {
        "MONGODB-X509" => AuthMethod::X509,
        "PLAIN" => AuthMethod::Ldap,
        "MONGODB-AWS" => AuthMethod::Aws,
        "GSSAPI" => AuthMethod::Kerberos,
        "MONGODB-OIDC" => AuthMethod::Oidc,
        _ => auth_method,
    };

    // Mechanism properties: the ones this app edits become fields, any others stay in extraOptions.
    let (mut aws_session_token, mut gssapi_service_name, mut gssapi_service_realm, mut gssapi_canonicalize) =
        (String::new(), String::new(), String::new(), String::new());
    let mut oidc_environment: Option<OidcEnvironment> = None;
    let mut oidc_token_resource = String::new();
    if !mech_props.is_empty() {
        let mut kept: Vec<&str> = Vec::new();
        for prop in mech_props.split(',') {
            let (name, val) = match prop.split_once(':') {
                Some((n, v)) => (n, safe_decode(v)),
                None => (prop, String::new()),
            };
            match (auth_method, name) {
                (AuthMethod::Aws, "AWS_SESSION_TOKEN") => aws_session_token = val,
                (AuthMethod::Kerberos, "SERVICE_NAME") => gssapi_service_name = val,
                (AuthMethod::Kerberos, "SERVICE_REALM") => gssapi_service_realm = val,
                (AuthMethod::Kerberos, "CANONICALIZE_HOST_NAME") => gssapi_canonicalize = val,
                (AuthMethod::Oidc, "ENVIRONMENT") if OidcEnvironment::parse(&val).is_some() => {
                    oidc_environment = OidcEnvironment::parse(&val)
                }
                (AuthMethod::Oidc, "TOKEN_RESOURCE") => oidc_token_resource = val,
                _ => kept.push(prop),
            }
        }
        if !kept.is_empty() {
            leftover.push(format!("authMechanismProperties={}", kept.join(",")));
        }
    }
    // Kerberos never takes a password from the form; aws keeps userinfo as key id + secret.
    if matches!(auth_method, AuthMethod::Kerberos | AuthMethod::Oidc) {
        password.clear();
    }

    let non_empty = |s: String| if s.is_empty() { None } else { Some(s) };
    let mut profile = ConnectionProfile {
        scheme,
        host,
        port,
        auth_method,
        user,
        auth_source,
        replica_set,
        tls,
        extra_options: leftover.join("&"),
        tls_certificate_key_file,
        gssapi_service_name: non_empty(gssapi_service_name),
        gssapi_service_realm: non_empty(gssapi_service_realm),
        gssapi_canonicalize: non_empty(gssapi_canonicalize),
        ..Default::default()
    };
    if !proxy_host.is_empty() {
        profile.proxy_type = Some(ProxyType::Socks5);
        profile.proxy_host = Some(proxy_host);
        profile.proxy_port = proxy_port;
        profile.proxy_user = non_empty(proxy_user);
    }
    if auth_method == AuthMethod::Oidc {
        profile.oidc_mode = Some(if oidc_environment.is_some() { OidcMode::Workload } else { OidcMode::Workforce });
        profile.oidc_environment = oidc_environment;
        profile.oidc_token_resource = non_empty(oidc_token_resource);
    }
    ParsedUri {
        profile,
        password,
        cert_key_password,
        proxy_password: non_empty(proxy_password),
        aws_session_token: non_empty(aws_session_token),
    }
}

/// SSH and HTTP-proxy tunnels forward a single fixed host:port, so force a direct single-host
/// shape (no SRV/replicaSet leaking into the built URI).
pub fn normalize_for_tunnel(p: &ConnectionProfile, tunneled: bool) -> ConnectionProfile {
    if !tunneled {
        return p.clone();
    }
    ConnectionProfile { scheme: Scheme::Mongodb, replica_set: String::new(), ..p.clone() }
}

/// Default connection name from a host: first dotted label (so an Atlas SRV cluster name shows as
/// "cluster0"); IPs and localhost stay whole; port and extra seeds dropped.
pub fn suggest_label_from_host(host: &str) -> String {
    let first = trim(host.split(',').next().unwrap_or(""));
    let first = if ends_with_port(first) { &first[..first.rfind(':').unwrap_or(first.len())] } else { first };
    let is_ipv4 = {
        let parts: Vec<&str> = first.split('.').collect();
        parts.len() == 4 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    };
    if is_ipv4 {
        return first.to_string();
    }
    first.split('.').next().unwrap_or("").to_string()
}

/// Number of profile fields whose value differs (for "Filled N fields from the URI").
///
/// Mirrors TS `Object.keys(after)`: every required field is compared; an optional field only when
/// it is present in `after` (`Some`). Ruling: `proxy_port` also counts as present whenever
/// `after.proxy_type` is — TS `parseUri` sets `proxyPort` (possibly `null`) together with
/// `proxyType`, and `Option<i64>` cannot tell "absent" from `null`.
pub fn changed_field_count(before: &ConnectionProfile, after: &ConnectionProfile) -> usize {
    fn opt<T: PartialEq>(b: &Option<T>, a: &Option<T>) -> bool {
        a.is_some() && a != b
    }
    let (b, a) = (before, after);
    [
        b.scheme != a.scheme,
        b.host != a.host,
        b.port != a.port,
        b.auth_method != a.auth_method,
        b.user != a.user,
        b.auth_source != a.auth_source,
        b.replica_set != a.replica_set,
        b.tls != a.tls,
        b.extra_options != a.extra_options,
        b.tls_certificate_key_file != a.tls_certificate_key_file,
        opt(&b.proxy_type, &a.proxy_type),
        opt(&b.proxy_host, &a.proxy_host),
        (a.proxy_port.is_some() || a.proxy_type.is_some()) && a.proxy_port != b.proxy_port,
        opt(&b.proxy_user, &a.proxy_user),
        opt(&b.gssapi_service_name, &a.gssapi_service_name),
        opt(&b.gssapi_service_realm, &a.gssapi_service_realm),
        opt(&b.gssapi_canonicalize, &a.gssapi_canonicalize),
        opt(&b.oidc_mode, &a.oidc_mode),
        opt(&b.oidc_environment, &a.oidc_environment),
        opt(&b.oidc_token_resource, &a.oidc_token_resource),
    ]
    .iter()
    .filter(|d| **d)
    .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> ConnectionProfile {
        ConnectionProfile { host: "localhost".into(), port: Some(27017), ..Default::default() }
    }
    fn s(v: &str) -> Option<String> {
        Some(v.to_string())
    }
    fn build(p: &ConnectionProfile, pw: &str) -> String {
        build_profile_uri(p, pw, "", &UriSecrets::default())
    }

    // describe("buildProfileUri")
    #[test]
    fn direct_no_auth() {
        assert_eq!(build(&base(), ""), "mongodb://localhost:27017/");
    }
    #[test]
    fn direct_with_auth_and_auth_source() {
        let p = ConnectionProfile { auth_method: AuthMethod::Password, user: "bob".into(), auth_source: "admin".into(), ..base() };
        assert_eq!(build(&p, "p@ss"), "mongodb://bob:p%40ss@localhost:27017/?authSource=admin");
    }
    #[test]
    fn srv_omits_port() {
        let p = ConnectionProfile { scheme: Scheme::MongodbSrv, host: "cluster.example.net".into(), port: None, ..base() };
        assert_eq!(build(&p, ""), "mongodb+srv://cluster.example.net/");
    }
    #[test]
    fn replica_set_tls_extra_options_in_order() {
        let p = ConnectionProfile { replica_set: "rs0".into(), tls: true, extra_options: "appName=x".into(), ..base() };
        assert_eq!(build(&p, ""), "mongodb://localhost:27017/?replicaSet=rs0&tls=true&appName=x");
    }
    #[test]
    fn host_already_carrying_a_port_suppresses_the_port_field() {
        let p = ConnectionProfile { host: "h1:1,h2:2".into(), port: Some(27017), ..base() };
        assert_eq!(build(&p, ""), "mongodb://h1:1,h2:2/");
    }

    // describe("buildProfileUri — x509")
    #[test]
    fn x509_omits_userinfo_forces_tls_sets_mechanism_and_cert_file() {
        let p = ConnectionProfile { auth_method: AuthMethod::X509, tls_certificate_key_file: "/certs/client.pem".into(), ..base() };
        assert_eq!(
            build(&p, ""),
            "mongodb://localhost:27017/?tls=true&authMechanism=MONGODB-X509&tlsCertificateKeyFile=%2Fcerts%2Fclient.pem"
        );
    }
    #[test]
    fn x509_includes_an_encrypted_cert_key_file_password_when_given() {
        let p = ConnectionProfile { auth_method: AuthMethod::X509, tls_certificate_key_file: "/c.pem".into(), ..base() };
        assert_eq!(
            build_profile_uri(&p, "", "certpw", &UriSecrets::default()),
            "mongodb://localhost:27017/?tls=true&authMechanism=MONGODB-X509&tlsCertificateKeyFile=%2Fc.pem&tlsCertificateKeyFilePassword=certpw"
        );
    }
    #[test]
    fn x509_round_trips_a_cert_key_password_containing_reserved_characters() {
        let p = ConnectionProfile { auth_method: AuthMethod::X509, tls_certificate_key_file: "/c.pem".into(), ..base() };
        let uri = build_profile_uri(&p, "", "p@ss&word", &UriSecrets::default());
        assert_eq!(parse_uri(&uri).cert_key_password, "p@ss&word");
    }

    // describe("buildProfileUri — ldap")
    #[test]
    fn ldap_keeps_userinfo_forces_tls_and_external_sets_plain() {
        let p = ConnectionProfile { auth_method: AuthMethod::Ldap, user: "bob".into(), auth_source: "admin".into(), ..base() };
        assert_eq!(build(&p, "s3cret"), "mongodb://bob:s3cret@localhost:27017/?authSource=%24external&tls=true&authMechanism=PLAIN");
    }

    // describe("parseUri — x509/ldap")
    #[test]
    fn parse_round_trips_x509() {
        let out = parse_uri("mongodb://localhost:27017/?tls=true&authMechanism=MONGODB-X509&tlsCertificateKeyFile=%2Fcerts%2Fclient.pem&tlsCertificateKeyFilePassword=certpw");
        assert_eq!(out.profile.auth_method, AuthMethod::X509);
        assert_eq!(out.profile.tls_certificate_key_file, "/certs/client.pem");
        assert!(out.profile.tls);
        assert_eq!(out.password, "");
        assert_eq!(out.cert_key_password, "certpw");
    }
    #[test]
    fn parse_round_trips_ldap() {
        let out = parse_uri("mongodb://bob:s3cret@localhost:27017/?authSource=%24external&tls=true&authMechanism=PLAIN");
        assert_eq!(out.profile.auth_method, AuthMethod::Ldap);
        assert_eq!(out.profile.user, "bob");
        assert_eq!(out.password, "s3cret");
        assert_eq!(out.profile.auth_source, "$external");
    }

    // describe("normalizeForTunnel")
    #[test]
    fn normalize_passes_through_unchanged_when_ssh_is_disabled() {
        let p = ConnectionProfile { scheme: Scheme::MongodbSrv, replica_set: "rs0".into(), port: None, ..base() };
        assert_eq!(normalize_for_tunnel(&p, false), p);
    }
    #[test]
    fn normalize_forces_mongodb_scheme_and_drops_replica_set_when_ssh_is_enabled() {
        let p = ConnectionProfile { scheme: Scheme::MongodbSrv, replica_set: "rs0".into(), port: None, ..base() };
        let out = normalize_for_tunnel(&p, true);
        assert_eq!(out.scheme, Scheme::Mongodb);
        assert_eq!(out.replica_set, "");
    }

    // describe("parseUri round-trip")
    fn round_trip_cases() -> Vec<(ConnectionProfile, &'static str)> {
        let p = |scheme, host: &str, port, auth_method, user: &str, auth_source: &str, replica_set: &str, tls, extra: &str| ConnectionProfile {
            scheme,
            host: host.into(),
            port,
            auth_method,
            user: user.into(),
            auth_source: auth_source.into(),
            replica_set: replica_set.into(),
            tls,
            extra_options: extra.into(),
            ..Default::default()
        };
        use AuthMethod::{None as NoAuth, Password};
        use Scheme::{Mongodb, MongodbSrv};
        vec![
            (p(Mongodb, "localhost", Some(27017), NoAuth, "", "", "", false, ""), ""),
            (p(Mongodb, "db.local", Some(27018), Password, "bob", "admin", "", false, ""), "p@ss/word"),
            (p(MongodbSrv, "cluster.example.net", None, Password, "u", "", "", false, ""), "x"),
            (p(Mongodb, "localhost", Some(27017), NoAuth, "", "", "rs0", true, "readPreference=secondary&appName=app"), ""),
            (p(Mongodb, "h1:1,h2:2", None, NoAuth, "", "", "", false, ""), ""),
        ]
    }
    fn assert_round_trip(i: usize) {
        let (profile, password) = round_trip_cases().swap_remove(i);
        let want = ParsedUri { profile: profile.clone(), password: password.into(), ..Default::default() };
        assert_eq!(parse_uri(&build(&profile, password)), want);
    }
    #[test]
    fn round_trips_case_0() {
        assert_round_trip(0);
    }
    #[test]
    fn round_trips_case_1() {
        assert_round_trip(1);
    }
    #[test]
    fn round_trips_case_2() {
        assert_round_trip(2);
    }
    #[test]
    fn round_trips_case_3() {
        assert_round_trip(3);
    }
    #[test]
    fn round_trips_case_4() {
        assert_round_trip(4);
    }
    #[test]
    fn recognized_keys_go_to_fields_the_rest_to_extra_options() {
        let p = parse_uri("mongodb://localhost:27017/?tls=true&appName=x&foo=bar").profile;
        assert!(p.tls);
        assert_eq!(p.extra_options, "appName=x&foo=bar");
    }
    #[test]
    fn malformed_uri_is_best_effort_never_throws() {
        let out = parse_uri("not a uri");
        assert_eq!(out.profile.host, "");
        assert_eq!(out.password, "");
    }
    #[test]
    fn does_not_throw_on_a_malformed_percent_escape() {
        let out = parse_uri("mongodb://%ZZ@host:27017/");
        assert_eq!(out.profile.host, "host");
        assert_eq!(out.profile.user, "%ZZ");
    }

    // describe("suggestLabelFromHost")
    #[test]
    fn suggest_label_from_host_cases() {
        for (host, want) in [
            ("db1.example.com", "db1"),
            ("cluster0.ab1cd.mongodb.net", "cluster0"),
            ("localhost", "localhost"),
            ("127.0.0.1", "127.0.0.1"),
            ("db1.example.com:27017", "db1"),
            ("localhost:27017", "localhost"),
            ("10.0.0.5:27018", "10.0.0.5"),
            ("a.example.com:27017,b.example.com:27017", "a"),
            ("mongo", "mongo"),
            ("", ""),
        ] {
            assert_eq!(suggest_label_from_host(host), want, "{host}");
        }
    }

    // describe("changedFieldCount")
    #[test]
    fn changed_field_count_zero_for_equal_profiles() {
        assert_eq!(changed_field_count(&base(), &base()), 0);
    }
    #[test]
    fn changed_field_count_counts_each_differing_field() {
        let after = ConnectionProfile { host: "x".into(), port: None, tls: true, ..base() };
        assert_eq!(changed_field_count(&base(), &after), 3);
        assert!(changed_field_count(&base(), &parse_uri("mongodb+srv://u@c.example.net/?replicaSet=rs").profile) > 3);
    }

    // describe("socks5 proxy")
    fn socks() -> ConnectionProfile {
        ConnectionProfile { proxy_type: Some(ProxyType::Socks5), proxy_host: s("proxy.local"), proxy_port: Some(1080), proxy_user: s("pu"), ..base() }
    }
    fn proxy_pw(pw: &str) -> UriSecrets {
        UriSecrets { proxy_password: s(pw), ..Default::default() }
    }
    #[test]
    fn adds_socks5_params() {
        assert_eq!(
            build_profile_uri(&socks(), "", "", &proxy_pw("p@w")),
            "mongodb://localhost:27017/?proxyHost=proxy.local&proxyPort=1080&proxyUsername=pu&proxyPassword=p%40w"
        );
        let no_user = ConnectionProfile { proxy_user: s(""), ..socks() };
        assert_eq!(build(&no_user, ""), "mongodb://localhost:27017/?proxyHost=proxy.local&proxyPort=1080");
    }
    #[test]
    fn never_puts_an_http_proxy_in_the_uri() {
        let http = ConnectionProfile { proxy_type: Some(ProxyType::Http), ..socks() };
        assert_eq!(build(&http, ""), "mongodb://localhost:27017/");
    }
    #[test]
    fn parses_socks5_params_back() {
        let out = parse_uri(&build_profile_uri(&socks(), "", "", &proxy_pw("p@w")));
        assert_eq!(out.profile.proxy_type, Some(ProxyType::Socks5));
        assert_eq!(out.profile.proxy_host, s("proxy.local"));
        assert_eq!(out.profile.proxy_port, Some(1080));
        assert_eq!(out.profile.proxy_user, s("pu"));
        assert_eq!(out.profile.extra_options, "");
        assert_eq!(out.proxy_password, s("p@w"));
    }

    // describe("MONGODB-AWS")
    fn aws() -> ConnectionProfile {
        ConnectionProfile { auth_method: AuthMethod::Aws, user: "AKIA1".into(), ..base() }
    }
    fn aws_tok(t: &str) -> UriSecrets {
        UriSecrets { aws_session_token: s(t), ..Default::default() }
    }
    #[test]
    fn builds_aws_uri_with_session_token() {
        assert_eq!(
            build_profile_uri(&aws(), "sec/ret+", "", &aws_tok("tok/en=")),
            "mongodb://AKIA1:sec%2Fret%2B@localhost:27017/?authSource=%24external&authMechanism=MONGODB-AWS&authMechanismProperties=AWS_SESSION_TOKEN:tok%2Fen%3D"
        );
    }
    #[test]
    fn builds_aws_uri_without_credentials() {
        let p = ConnectionProfile { user: String::new(), ..aws() };
        assert_eq!(build(&p, ""), "mongodb://localhost:27017/?authSource=%24external&authMechanism=MONGODB-AWS");
    }
    #[test]
    fn parses_mongodb_aws_mechanism() {
        let out = parse_uri(&build_profile_uri(&aws(), "sec/ret+", "", &aws_tok("tok/en=")));
        assert_eq!(out.profile.auth_method, AuthMethod::Aws);
        assert_eq!(out.profile.user, "AKIA1");
        assert_eq!(out.password, "sec/ret+");
        assert_eq!(out.aws_session_token, s("tok/en="));
        assert_eq!(out.profile.extra_options, "");
    }
    #[test]
    fn keeps_unrelated_mechanism_properties_in_extra_options() {
        let out = parse_uri("mongodb://h/?authMechanism=MONGODB-AWS&authMechanismProperties=AWS_SESSION_TOKEN:t,OTHER:x");
        assert_eq!(out.aws_session_token, s("t"));
        assert_eq!(out.profile.extra_options, "authMechanismProperties=OTHER:x");
    }

    // describe("GSSAPI (Kerberos)")
    fn krb() -> ConnectionProfile {
        ConnectionProfile {
            auth_method: AuthMethod::Kerberos,
            user: "bob@EXAMPLE.COM".into(),
            gssapi_service_name: s("mongodb"),
            gssapi_service_realm: s("OTHER.COM"),
            gssapi_canonicalize: s("forwardAndReverse"),
            ..base()
        }
    }
    #[test]
    fn builds_gssapi_uri_with_properties() {
        assert_eq!(
            build(&krb(), "ignored"),
            "mongodb://bob%40EXAMPLE.COM@localhost:27017/?authSource=%24external&authMechanism=GSSAPI&authMechanismProperties=SERVICE_NAME:mongodb,SERVICE_REALM:OTHER.COM,CANONICALIZE_HOST_NAME:forwardAndReverse"
        );
    }
    #[test]
    fn gssapi_omits_the_properties_block_when_none_are_set() {
        let p = ConnectionProfile { gssapi_service_name: s(""), gssapi_service_realm: s(""), gssapi_canonicalize: s(""), ..krb() };
        assert_eq!(build(&p, ""), "mongodb://bob%40EXAMPLE.COM@localhost:27017/?authSource=%24external&authMechanism=GSSAPI");
    }
    #[test]
    fn parses_gssapi_mechanism() {
        let out = parse_uri(&build(&krb(), ""));
        let p = &out.profile;
        assert_eq!(p.auth_method, AuthMethod::Kerberos);
        assert_eq!(p.user, "bob@EXAMPLE.COM");
        assert_eq!(p.gssapi_service_name, s("mongodb"));
        assert_eq!(p.gssapi_service_realm, s("OTHER.COM"));
        assert_eq!(p.gssapi_canonicalize, s("forwardAndReverse"));
        assert_eq!(p.extra_options, "");
        assert_eq!(out.password, "");
    }

    // describe("MONGODB-OIDC")
    fn workload() -> ConnectionProfile {
        ConnectionProfile { auth_method: AuthMethod::Oidc, oidc_mode: Some(OidcMode::Workload), ..base() }
    }
    #[test]
    fn builds_oidc_workload_uri() {
        let azure = ConnectionProfile {
            oidc_environment: Some(OidcEnvironment::Azure),
            oidc_token_resource: s("api://my-app/.default"),
            user: "client-1".into(),
            ..workload()
        };
        assert_eq!(
            build(&azure, "ignored"),
            "mongodb://client-1@localhost:27017/?authSource=%24external&authMechanism=MONGODB-OIDC&authMechanismProperties=ENVIRONMENT:azure,TOKEN_RESOURCE:api%3A%2F%2Fmy-app%2F.default"
        );
        let gcp = ConnectionProfile { oidc_environment: Some(OidcEnvironment::Gcp), oidc_token_resource: s("https://db.example"), ..workload() };
        assert_eq!(
            build(&gcp, ""),
            "mongodb://localhost:27017/?authSource=%24external&authMechanism=MONGODB-OIDC&authMechanismProperties=ENVIRONMENT:gcp,TOKEN_RESOURCE:https%3A%2F%2Fdb.example"
        );
        // k8s has no resource, and only azure takes a user (its managed identity client id).
        let k8s = ConnectionProfile { oidc_environment: Some(OidcEnvironment::K8s), oidc_token_resource: s("leftover"), user: "x".into(), ..workload() };
        assert_eq!(
            build(&k8s, ""),
            "mongodb://localhost:27017/?authSource=%24external&authMechanism=MONGODB-OIDC&authMechanismProperties=ENVIRONMENT:k8s"
        );
    }
    #[test]
    fn builds_the_workforce_uri_with_an_optional_username_hint_and_no_environment() {
        let wf = ConnectionProfile {
            auth_method: AuthMethod::Oidc,
            oidc_mode: Some(OidcMode::Workforce),
            oidc_environment: Some(OidcEnvironment::Azure),
            oidc_token_resource: s("r"),
            ..base()
        };
        assert_eq!(build(&wf, ""), "mongodb://localhost:27017/?authSource=%24external&authMechanism=MONGODB-OIDC");
        let hinted = ConnectionProfile { user: "me@corp.com".into(), ..wf };
        assert_eq!(build(&hinted, "pw"), "mongodb://me%40corp.com@localhost:27017/?authSource=%24external&authMechanism=MONGODB-OIDC");
    }
    #[test]
    fn parses_workload_and_workforce_uris_back() {
        let w = parse_uri(&build(
            &ConnectionProfile { oidc_environment: Some(OidcEnvironment::Azure), oidc_token_resource: s("api://x"), user: "c1".into(), ..workload() },
            "",
        ));
        assert_eq!(w.profile.auth_method, AuthMethod::Oidc);
        assert_eq!(w.profile.oidc_mode, Some(OidcMode::Workload));
        assert_eq!(w.profile.oidc_environment, Some(OidcEnvironment::Azure));
        assert_eq!(w.profile.oidc_token_resource, s("api://x"));
        assert_eq!(w.profile.user, "c1");
        assert_eq!(w.profile.extra_options, "");
        let f = parse_uri("mongodb://me%40corp.com@h/?authSource=%24external&authMechanism=MONGODB-OIDC&tls=true");
        assert_eq!(f.profile.auth_method, AuthMethod::Oidc);
        assert_eq!(f.profile.oidc_mode, Some(OidcMode::Workforce));
        assert_eq!(f.profile.user, "me@corp.com");
        assert!(f.profile.tls);
        assert_eq!(f.password, "");
        // Unknown properties are kept rather than dropped.
        assert_eq!(
            parse_uri("mongodb://h/?authMechanism=MONGODB-OIDC&authMechanismProperties=ENVIRONMENT:k8s,ALLOWED_HOSTS:a.b").profile.extra_options,
            "authMechanismProperties=ALLOWED_HOSTS:a.b"
        );
    }

    // Rust-only extras: behaviours the TS relied on implicitly.
    #[test]
    fn scheme_is_case_insensitive_and_input_is_trimmed() {
        let out = parse_uri("  MongoDB+SRV://c.example.net/ ");
        assert_eq!(out.profile.scheme, Scheme::MongodbSrv);
        assert_eq!(out.profile.host, "c.example.net");
    }
    #[test]
    fn a_line_break_in_the_uri_is_no_match_like_js_dot() {
        assert_eq!(parse_uri("mongodb://a\nb/").profile.host, "");
    }
    #[test]
    fn unicode_credentials_round_trip() {
        let p = ConnectionProfile { auth_method: AuthMethod::Password, user: "ngườidùng".into(), ..base() };
        let out = parse_uri(&build(&p, "pä$$wörd—🔐:@/?#&="));
        assert_eq!(out.profile.user, "ngườidùng");
        assert_eq!(out.password, "pä$$wörd—🔐:@/?#&=");
    }
    #[test]
    fn oidc_needs_resource_only_for_azure_and_gcp() {
        assert!(oidc_needs_resource(Some(OidcEnvironment::Azure)));
        assert!(oidc_needs_resource(Some(OidcEnvironment::Gcp)));
        assert!(!oidc_needs_resource(Some(OidcEnvironment::K8s)));
        assert!(!oidc_needs_resource(None));
    }
    #[test]
    fn enums_use_the_ts_spellings() {
        assert_eq!(serde_json::to_string(&Scheme::MongodbSrv).unwrap(), "\"mongodb+srv\"");
        assert_eq!(AuthMethod::parse("x509"), Some(AuthMethod::X509));
        assert_eq!(ProxyType::parse(""), None);
        let json = serde_json::to_value(base()).unwrap();
        assert_eq!(json["authMethod"], "none");
        assert!(json.get("proxyType").is_none());
    }
}

//! Turns a SAVED connection (as `lumio_core::services::connection::list_connections` returns it,
//! secrets filled in) into everything `lumio_core::services::connection::connect` needs.
//!
//! This is the pure part of the legacy flow `registry.edit(saved)` → `registry.connectRequest()`
//! (`legacy/web/src/lib/stores/connections.svelte.ts`, `profileFromSaved`, `edit`,
//! `validateConnectFields`, `currentUri`, `sshConnectInput`, `httpProxyInput`): same defaults,
//! same validation order, same URI.
//!
//! # Wiring in the app (lumio-domain does not depend on lumio-core)
//!
//! [`SavedProfile`] has the same camelCase JSON shape as core's `registry::SavedConnection`
//! (unknown fields such as `uri`, `lastConnectedAt`, `secretsInKeychain`, `mcpAccess` are
//! ignored), so the shortest mapping is:
//!
//! ```ignore
//! let input: SavedProfile = serde_json::from_value(serde_json::to_value(&saved)?)?;
//! ```
//!
//! Field by field, if the app prefers no JSON round-trip (`saved: SavedConnection`):
//!
//! | `SavedProfile`                          | from `SavedConnection`                           |
//! |-----------------------------------------|--------------------------------------------------|
//! | `id`                                    | `id`                                             |
//! | `label`, `scheme`, `host`               | `label`, `scheme`, `host`                        |
//! | `port`                                  | `port` (`Option<u16>`)                           |
//! | `auth_method`, `user`, `auth_source`    | same names                                       |
//! | `replica_set`, `tls`, `extra_options`   | same names                                       |
//! | `read_only`                             | `read_only`                                      |
//! | `tls_certificate_key_file`              | `tls_certificate_key_file`                       |
//! | `ssh_enabled`, `ssh_host`, `ssh_port`   | same names (`ssh_port: u16`)                     |
//! | `ssh_user`, `ssh_auth_method`           | same names                                       |
//! | `ssh_private_key_path`, `ssh_local_port`| same names (`ssh_local_port: Option<u16>`)       |
//! | `environment`, `color`                  | same names                                       |
//! | `proxy_type`, `proxy_host`, `proxy_port`, `proxy_user` | same names (`proxy_port: Option<u16>`) |
//! | `gssapi_service_name/realm/canonicalize`| same names                                       |
//! | `oidc_mode`, `oidc_environment`, `oidc_token_resource` | same names                        |
//! | `password_enc`                          | `password_enc`                                   |
//! | `tls_certificate_key_file_password_enc` | `tls_certificate_key_file_password_enc`          |
//! | `ssh_password_enc`, `ssh_passphrase_enc`| same names                                       |
//! | `proxy_password_enc`                    | `proxy_password_enc`                             |
//! | `aws_session_token_enc`                 | `aws_session_token_enc`                          |
//!
//! The `*_enc` values are exactly what `list_connections` returns: obfuscated with
//! [`crate::secret`] (whether they came from the file, the keychain or the opened vault; a sealed
//! value the vault could not open comes back as `""`). This module de-obfuscates them.
//!
//! Then, with `plan = plan_connect(&input)?`:
//!
//! ```ignore
//! let ssh = plan.ssh.map(|s| SshTunnelConfig {
//!     enabled: true, host: s.host, port: s.port, user: s.user,
//!     auth_method: s.auth_method.as_str().to_string(), password: s.password,
//!     private_key_path: s.private_key_path, passphrase: s.passphrase, local_port: s.local_port,
//! });
//! let proxy = plan.proxy.map(|p| ProxyConfig {
//!     kind: p.kind.as_str().to_string(), host: p.host, port: p.port, user: p.user, password: p.password,
//! });
//! connect(app, session_id, plan.uri, plan.read_only, ssh, Some(plan.label),
//!         Some(plan.environment), proxy, Some(plan.connection_id), state).await
//! ```
//!
//! Not covered here (not pure or not part of `connect`): MCP access (`clamp_mcp_access` already
//! exists in core `registry`), session color allocation (`crate::session::alloc_color`), vault
//! unlock prompts.

use crate::connections::{
    aws_credential_problem, local_port_or_null, validate_profile, validate_proxy, validate_ssh, AwsCredentialProblem, SshAuthMethod,
    SshFormFields,
};
use crate::connuri::{build_profile_uri, normalize_for_tunnel, AuthMethod, ConnectionProfile, OidcEnvironment, OidcMode, ProxyType, Scheme, UriSecrets};
use crate::js::trim;
use crate::secret::deobfuscate;
use crate::uri::mask_uri;
use serde::Deserialize;
use std::fmt;

/// A saved connection profile with its (obfuscated) secrets. Same JSON as core's `SavedConnection`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SavedProfile {
    pub id: u32,
    pub label: String,
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
    pub auth_method: String,
    pub user: String,
    pub password_enc: String,
    pub auth_source: String,
    pub replica_set: String,
    pub tls: bool,
    pub extra_options: String,
    pub read_only: bool,
    pub tls_certificate_key_file: String,
    pub tls_certificate_key_file_password_enc: String,
    pub ssh_enabled: bool,
    pub ssh_host: String,
    pub ssh_port: u16,
    pub ssh_user: String,
    pub ssh_auth_method: String,
    pub ssh_password_enc: String,
    pub ssh_private_key_path: String,
    pub ssh_passphrase_enc: String,
    pub ssh_local_port: Option<u16>,
    pub environment: String,
    pub color: String,
    pub proxy_type: String,
    pub proxy_host: String,
    pub proxy_port: Option<u16>,
    pub proxy_user: String,
    pub proxy_password_enc: String,
    pub aws_session_token_enc: String,
    pub gssapi_service_name: String,
    pub gssapi_service_realm: String,
    pub gssapi_canonicalize: String,
    pub oidc_mode: String,
    pub oidc_environment: String,
    pub oidc_token_resource: String,
}

/// SSH tunnel to open; maps 1:1 onto core `SshTunnelConfig` with `enabled: true`.
#[derive(Clone, PartialEq, Eq)]
pub struct SshPlan {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth_method: SshAuthMethod,
    /// Only for password auth ("" otherwise).
    pub password: String,
    /// Only for key auth ("" otherwise).
    pub private_key_path: String,
    /// Only for key auth ("" otherwise).
    pub passphrase: String,
    /// `None` = automatic.
    pub local_port: Option<u16>,
}

/// HTTP CONNECT proxy the app runs (SOCKS5 travels in the URI, so it never appears here);
/// maps 1:1 onto core `ProxyConfig`.
#[derive(Clone, PartialEq, Eq)]
pub struct ProxyPlan {
    /// Always [`ProxyType::Http`] in a plan.
    pub kind: ProxyType,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
}

/// Arguments of core `connect` for one saved connection.
#[derive(Clone, PartialEq, Eq)]
pub struct ConnectPlan {
    pub connection_id: u32,
    /// Contains credentials: never log it unmasked (`Debug` masks it).
    pub uri: String,
    pub read_only: bool,
    /// The trimmed label, or the URI when the label is blank (legacy behaviour).
    pub label: String,
    /// Raw persisted value: "" | "dev" | "staging" | "prod" (see `crate::environment`).
    pub environment: String,
    pub color: String,
    pub ssh: Option<SshPlan>,
    pub proxy: Option<ProxyPlan>,
}

fn masked(s: &str) -> &'static str {
    if s.is_empty() {
        ""
    } else {
        "****"
    }
}

impl fmt::Debug for SshPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SshPlan")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("auth_method", &self.auth_method)
            .field("password", &masked(&self.password))
            .field("private_key_path", &self.private_key_path)
            .field("passphrase", &masked(&self.passphrase))
            .field("local_port", &self.local_port)
            .finish()
    }
}

impl fmt::Debug for ProxyPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyPlan")
            .field("kind", &self.kind)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("password", &masked(&self.password))
            .finish()
    }
}

impl fmt::Debug for ConnectPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectPlan")
            .field("connection_id", &self.connection_id)
            .field("uri", &mask_uri(&self.uri))
            .field("read_only", &self.read_only)
            .field("label", &mask_uri(&self.label))
            .field("environment", &self.environment)
            .field("color", &self.color)
            .field("ssh", &self.ssh)
            .field("proxy", &self.proxy)
            .finish()
    }
}

/// Why a saved connection cannot be connected as is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {
    /// A field failed validation; the legacy English message (`crate::connections`).
    Invalid(&'static str),
    /// MONGODB-AWS key id / secret not paired (legacy showed `conn_aws_needs_key_id` / `conn_aws_needs_secret`).
    Aws(AwsCredentialProblem),
    /// The named `*_enc` field is not valid obfuscated text (corrupt file / keychain entry).
    UnreadableSecret(&'static str),
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlanError::Invalid(m) => f.write_str(m),
            PlanError::Aws(p) => write!(f, "MONGODB-AWS credentials: {}", p.as_str()),
            PlanError::UnreadableSecret(field) => write!(f, "saved secret {field} cannot be read"),
        }
    }
}

impl std::error::Error for PlanError {}

fn secret(field: &'static str, enc: &str) -> Result<String, PlanError> {
    deobfuscate(enc).map_err(|_| PlanError::UnreadableSecret(field))
}

/// The editable profile part of a saved connection (legacy `profileFromSaved` + `loadProfile`):
/// unknown / empty enum strings fall back to the form defaults.
pub fn profile_from_saved(c: &SavedProfile) -> ConnectionProfile {
    let proxy_host = c.proxy_host.clone();
    // loadProfile: `proxyPort ?? (proxyHost ? null : 1080)`.
    let proxy_port = match c.proxy_port {
        Some(p) => Some(i64::from(p)),
        None if proxy_host.is_empty() => Some(1080),
        None => None,
    };
    ConnectionProfile {
        scheme: Scheme::parse(&c.scheme).unwrap_or_default(),
        host: c.host.clone(),
        port: c.port.map(i64::from),
        auth_method: AuthMethod::parse(&c.auth_method).unwrap_or_default(),
        user: c.user.clone(),
        auth_source: c.auth_source.clone(),
        replica_set: c.replica_set.clone(),
        tls: c.tls,
        extra_options: c.extra_options.clone(),
        tls_certificate_key_file: c.tls_certificate_key_file.clone(),
        proxy_type: Some(ProxyType::parse(&c.proxy_type).unwrap_or(ProxyType::None)),
        proxy_host: Some(proxy_host),
        proxy_port,
        proxy_user: Some(c.proxy_user.clone()),
        gssapi_service_name: Some(c.gssapi_service_name.clone()),
        gssapi_service_realm: Some(c.gssapi_service_realm.clone()),
        gssapi_canonicalize: Some(c.gssapi_canonicalize.clone()),
        oidc_mode: Some(OidcMode::parse(&c.oidc_mode).unwrap_or(OidcMode::Workforce)),
        oidc_environment: Some(OidcEnvironment::parse(&c.oidc_environment).unwrap_or(OidcEnvironment::Azure)),
        oidc_token_resource: Some(c.oidc_token_resource.clone()),
    }
}

/// Validated `connect` arguments for a saved connection (legacy `edit(c)` + `connectRequest()`).
pub fn plan_connect(c: &SavedProfile) -> Result<ConnectPlan, PlanError> {
    let profile = profile_from_saved(c);
    let password = secret("passwordEnc", &c.password_enc)?;
    let proxy_password = secret("proxyPasswordEnc", &c.proxy_password_enc)?;
    let aws_session_token = secret("awsSessionTokenEnc", &c.aws_session_token_enc)?;
    let cert_key_password = secret("tlsCertificateKeyFilePasswordEnc", &c.tls_certificate_key_file_password_enc)?;
    let ssh_password = secret("sshPasswordEnc", &c.ssh_password_enc)?;
    let ssh_passphrase = secret("sshPassphraseEnc", &c.ssh_passphrase_enc)?;
    let ssh_auth = SshAuthMethod::parse(&c.ssh_auth_method).unwrap_or_default();
    let ssh_local_port = local_port_or_null(c.ssh_local_port.map(i64::from));

    // validateConnectFields: profile (label not required), AWS pairing, SSH, proxy.
    let label = trim(&c.label);
    validate_profile(if label.is_empty() { "untitled" } else { label }, &profile).map_err(PlanError::Invalid)?;
    if profile.auth_method == AuthMethod::Aws {
        if let Some(p) = aws_credential_problem(&profile.user, &password, &aws_session_token) {
            return Err(PlanError::Aws(p));
        }
    }
    validate_ssh(&SshFormFields {
        enabled: c.ssh_enabled,
        host: c.ssh_host.clone(),
        port: Some(i64::from(c.ssh_port)),
        user: c.ssh_user.clone(),
        auth_method: ssh_auth,
        private_key_path: c.ssh_private_key_path.clone(),
        local_port: ssh_local_port,
    })
    .map_err(PlanError::Invalid)?;
    validate_proxy(&profile, c.ssh_enabled).map_err(PlanError::Invalid)?;

    let proxy_type = profile.proxy_type.unwrap_or(ProxyType::None);
    let tunneled = c.ssh_enabled || proxy_type == ProxyType::Http;
    let uri = build_profile_uri(
        &normalize_for_tunnel(&profile, tunneled),
        &password,
        &cert_key_password,
        &UriSecrets { proxy_password: Some(proxy_password.clone()), aws_session_token: Some(aws_session_token) },
    );

    // Ports below were range-checked by the validators, so the u16 conversions cannot fail.
    let to_u16 = |p: Option<i64>| p.and_then(|v| u16::try_from(v).ok());
    let ssh = c.ssh_enabled.then(|| {
        let key = ssh_auth == SshAuthMethod::Key;
        SshPlan {
            host: c.ssh_host.clone(),
            port: c.ssh_port,
            user: c.ssh_user.clone(),
            auth_method: ssh_auth,
            password: if key { String::new() } else { ssh_password },
            private_key_path: if key { c.ssh_private_key_path.clone() } else { String::new() },
            passphrase: if key { ssh_passphrase } else { String::new() },
            local_port: to_u16(ssh_local_port),
        }
    });
    let proxy = (proxy_type == ProxyType::Http).then(|| ProxyPlan {
        kind: ProxyType::Http,
        host: trim(profile.proxy_host.as_deref().unwrap_or("")).to_string(),
        port: to_u16(profile.proxy_port).unwrap_or(0),
        user: c.proxy_user.clone(),
        password: proxy_password,
    });

    Ok(ConnectPlan {
        connection_id: c.id,
        label: if label.is_empty() { uri.clone() } else { label.to_string() },
        uri,
        read_only: c.read_only,
        environment: c.environment.clone(),
        color: c.color.clone(),
        ssh,
        proxy,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secret::obfuscate;
    use serde_json::json;

    /// The saved connection of the legacy store test "builds the full connect request for a saved connection".
    fn saved() -> SavedProfile {
        SavedProfile {
            id: 7,
            label: "Prod".into(),
            scheme: "mongodb".into(),
            host: "db.example".into(),
            port: Some(27017),
            auth_method: "none".into(),
            read_only: true,
            ssh_port: 22,
            ssh_auth_method: "password".into(),
            proxy_type: "none".into(),
            environment: "prod".into(),
            color: "#ff0000".into(),
            ..Default::default()
        }
    }

    #[test]
    fn builds_the_full_connect_request_for_a_saved_connection() {
        assert_eq!(
            plan_connect(&saved()).unwrap(),
            ConnectPlan {
                connection_id: 7,
                label: "Prod".into(),
                uri: "mongodb://db.example:27017/".into(),
                read_only: true,
                environment: "prod".into(),
                color: "#ff0000".into(),
                ssh: None,
                proxy: None,
            }
        );
    }

    #[test]
    fn deserializes_core_saved_connection_json_ignoring_extra_fields() {
        let v = json!({
            "id": 3, "label": "L", "scheme": "mongodb+srv", "host": "c.example.net", "port": null,
            "authMethod": "password", "user": "bob", "passwordEnc": obfuscate("p@ss"),
            "uri": null, "lastConnectedAt": 1, "secretsInKeychain": true, "mcpAccess": "read"
        });
        let p: SavedProfile = serde_json::from_value(v).unwrap();
        assert_eq!(p.id, 3);
        assert_eq!(plan_connect(&p).unwrap().uri, "mongodb+srv://bob:p%40ss@c.example.net/");
    }

    #[test]
    fn decodes_secrets_into_the_uri() {
        let p = SavedProfile {
            auth_method: "aws".into(),
            user: "AKIA".into(),
            password_enc: obfuscate("sec"),
            aws_session_token_enc: obfuscate("tok"),
            ..saved()
        };
        assert_eq!(
            plan_connect(&p).unwrap().uri,
            "mongodb://AKIA:sec@db.example:27017/?authSource=%24external&authMechanism=MONGODB-AWS&authMechanismProperties=AWS_SESSION_TOKEN:tok"
        );
    }

    #[test]
    fn x509_cert_key_password_goes_into_the_uri() {
        let p = SavedProfile {
            auth_method: "x509".into(),
            tls_certificate_key_file: "/c.pem".into(),
            tls_certificate_key_file_password_enc: obfuscate("kp"),
            ..saved()
        };
        assert!(plan_connect(&p).unwrap().uri.ends_with("tlsCertificateKeyFile=%2Fc.pem&tlsCertificateKeyFilePassword=kp"));
    }

    #[test]
    fn socks5_goes_into_the_uri_and_no_separate_proxy() {
        let p = SavedProfile {
            proxy_type: "socks5".into(),
            proxy_host: "px".into(),
            proxy_port: Some(1080),
            proxy_user: "u".into(),
            proxy_password_enc: obfuscate("pw"),
            ..saved()
        };
        let plan = plan_connect(&p).unwrap();
        assert!(plan.uri.contains("proxyHost=px&proxyPort=1080&proxyUsername=u&proxyPassword=pw"));
        assert_eq!(plan.proxy, None);
    }

    #[test]
    fn http_proxy_is_planned_and_forces_a_single_direct_host() {
        let http = SavedProfile {
            proxy_type: "http".into(),
            proxy_host: " px ".into(),
            proxy_port: Some(3128),
            proxy_user: "u".into(),
            proxy_password_enc: obfuscate("pw"),
            replica_set: "rs0".into(),
            ..saved()
        };
        assert!(matches!(plan_connect(&SavedProfile { scheme: "mongodb+srv".into(), ..http.clone() }), Err(PlanError::Invalid(_))));
        let plan = plan_connect(&http).unwrap();
        assert_eq!(plan.proxy, Some(ProxyPlan { kind: ProxyType::Http, host: "px".into(), port: 3128, user: "u".into(), password: "pw".into() }));
        assert_eq!(plan.uri, "mongodb://db.example:27017/");
    }

    #[test]
    fn ssh_password_auth_tunnel_and_normalized_uri() {
        let p = SavedProfile {
            scheme: "mongodb+srv".into(),
            port: None,
            replica_set: "rs0".into(),
            ssh_enabled: true,
            ssh_host: "bastion".into(),
            ssh_user: "deploy".into(),
            ssh_password_enc: obfuscate("secret"),
            ssh_passphrase_enc: obfuscate("ignored"),
            ssh_local_port: Some(0),
            ..saved()
        };
        let plan = plan_connect(&p).unwrap();
        assert_eq!(plan.uri, "mongodb://db.example/");
        assert_eq!(
            plan.ssh,
            Some(SshPlan {
                host: "bastion".into(),
                port: 22,
                user: "deploy".into(),
                auth_method: SshAuthMethod::Password,
                password: "secret".into(),
                private_key_path: String::new(),
                passphrase: String::new(),
                local_port: None,
            })
        );
    }

    #[test]
    fn ssh_key_auth_keeps_only_key_fields() {
        let p = SavedProfile {
            ssh_enabled: true,
            ssh_host: "b".into(),
            ssh_user: "u".into(),
            ssh_auth_method: "key".into(),
            ssh_private_key_path: "/k".into(),
            ssh_password_enc: obfuscate("ignored"),
            ssh_passphrase_enc: obfuscate("pp"),
            ssh_local_port: Some(27018),
            ..saved()
        };
        let ssh = plan_connect(&p).unwrap().ssh.unwrap();
        assert_eq!((ssh.password.as_str(), ssh.private_key_path.as_str(), ssh.passphrase.as_str()), ("", "/k", "pp"));
        assert_eq!(ssh.local_port, Some(27018));
    }

    #[test]
    fn refuses_ssh_together_with_a_proxy() {
        let p = SavedProfile {
            ssh_enabled: true,
            ssh_host: "b".into(),
            ssh_user: "u".into(),
            proxy_type: "socks5".into(),
            proxy_host: "px".into(),
            proxy_port: Some(1080),
            ..saved()
        };
        assert_eq!(plan_connect(&p), Err(PlanError::Invalid("An SSH tunnel and a proxy cannot be used together.")));
    }

    #[test]
    fn refuses_unpaired_aws_credentials() {
        let p = SavedProfile { auth_method: "aws".into(), password_enc: obfuscate("sec"), ..saved() };
        assert_eq!(plan_connect(&p), Err(PlanError::Aws(AwsCredentialProblem::NeedsKeyId)));
        let p = SavedProfile { auth_method: "aws".into(), user: "AKIA".into(), ..saved() };
        assert_eq!(plan_connect(&p), Err(PlanError::Aws(AwsCredentialProblem::NeedsSecret)));
        let p = SavedProfile { auth_method: "aws".into(), ..saved() };
        assert!(plan_connect(&p).is_ok());
    }

    #[test]
    fn oidc_workload_and_empty_mode_defaults() {
        let p = SavedProfile { auth_method: "oidc".into(), oidc_mode: "workload".into(), oidc_environment: "gcp".into(), oidc_token_resource: "aud-1".into(), ..saved() };
        assert!(plan_connect(&p).unwrap().uri.contains("ENVIRONMENT:gcp,TOKEN_RESOURCE:aud-1"));
        // "" mode (older files) = workforce; "" environment = azure, which a workload must then have a resource for.
        let wf = SavedProfile { auth_method: "oidc".into(), ..saved() };
        assert!(plan_connect(&wf).unwrap().uri.ends_with("authMechanism=MONGODB-OIDC"));
        let no_res = SavedProfile { auth_method: "oidc".into(), oidc_mode: "workload".into(), ..saved() };
        assert!(matches!(plan_connect(&no_res), Err(PlanError::Invalid(_))));
    }

    #[test]
    fn blank_label_falls_back_to_the_uri_and_validation_still_runs() {
        let p = SavedProfile { label: "  ".into(), ..saved() };
        let plan = plan_connect(&p).unwrap();
        assert_eq!(plan.label, plan.uri);
        assert!(matches!(plan_connect(&SavedProfile { host: "".into(), ..saved() }), Err(PlanError::Invalid(_))));
    }

    #[test]
    fn older_files_with_empty_enums_use_the_form_defaults() {
        let p = SavedProfile { scheme: "".into(), auth_method: "".into(), proxy_type: "".into(), ssh_auth_method: "".into(), ..saved() };
        assert_eq!(plan_connect(&p).unwrap().uri, "mongodb://db.example:27017/");
    }

    #[test]
    fn corrupt_secret_is_an_error_naming_the_field() {
        let p = SavedProfile { password_enc: "!!not base64!!".into(), ..saved() };
        assert_eq!(plan_connect(&p), Err(PlanError::UnreadableSecret("passwordEnc")));
    }

    #[test]
    fn debug_masks_secrets() {
        let p = SavedProfile {
            auth_method: "password".into(),
            user: "bob".into(),
            password_enc: obfuscate("hunter2"),
            ssh_enabled: true,
            ssh_host: "b".into(),
            ssh_user: "u".into(),
            ssh_password_enc: obfuscate("sshpw"),
            ..saved()
        };
        let dbg = format!("{:?}", plan_connect(&p).unwrap());
        assert!(!dbg.contains("hunter2") && !dbg.contains("sshpw"), "{dbg}");
    }
}

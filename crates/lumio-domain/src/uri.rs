//! Masking of secrets inside connection URIs. Port of `legacy/web/src/lib/domain/uri.ts`.

use regex::Regex;
use std::sync::LazyLock;

/// `[^&\s'"`]*` — an option value inside free text.
const TEXT_VALUE: &str = r#"[^&\s'"`]*"#;
/// `[^&]*` — an option value inside a lone URI.
const URI_VALUE: &str = "[^&]*";

struct OptionMasks {
    options: Regex,
    aws_token: Regex,
}

impl OptionMasks {
    fn new(value_re: &str) -> Self {
        OptionMasks {
            options: Regex::new(&format!(r"(?i)([?&](?:proxyPassword|tlsCertificateKeyFilePassword)=){value_re}")).expect("static regex"),
            // TS: `valueRe.replace("&", ",&")` — a property list is comma separated.
            aws_token: Regex::new(&format!(r"(?i)(AWS_SESSION_TOKEN:){}", value_re.replacen('&', ",&", 1))).expect("static regex"),
        }
    }

    /// Secrets that travel as URI options: proxyPassword=…, tlsCertificateKeyFilePassword=…, AWS_SESSION_TOKEN:…
    fn apply(&self, s: &str) -> String {
        let s = self.options.replace_all(s, "${1}****");
        self.aws_token.replace_all(&s, "${1}****").into_owned()
    }
}

static TEXT_OPTIONS: LazyLock<OptionMasks> = LazyLock::new(|| OptionMasks::new(TEXT_VALUE));
static URI_OPTIONS: LazyLock<OptionMasks> = LazyLock::new(|| OptionMasks::new(URI_VALUE));
static TEXT_USERINFO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)(mongodb(?:\+srv)?://[^\s/?#@:'"`]+):[^\s/?#@'"`]*@"#).expect("static regex"));
static URI_USERINFO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^([a-z][a-z0-9+.-]*://[^/?#@:]+):[^/?#@]*@").expect("static regex"));

/// Masks the password of every `mongodb://` / `mongodb+srv://` URI inside free text (a query or filter).
pub fn mask_uris_in_text(text: &str) -> String {
    TEXT_OPTIONS.apply(&TEXT_USERINFO.replace_all(text, "${1}:****@"))
}

/// Mask the password in a connection URI's userinfo: scheme://user:pass@host → scheme://user:****@host.
/// Auth-less or password-less URIs are returned unchanged (option secrets are masked too).
pub fn mask_uri(uri: &str) -> String {
    URI_OPTIONS.apply(&URI_USERINFO.replacen(uri, 1, "${1}:****@"))
}

#[cfg(test)]
mod tests {
    use super::*;

    // describe("maskUri")
    #[test]
    fn masks_the_password_keeps_user_and_host() {
        assert_eq!(mask_uri("mongodb://alice:s3cret@db.example.com:27017/app"), "mongodb://alice:****@db.example.com:27017/app");
    }
    #[test]
    fn handles_mongodb_srv() {
        assert_eq!(mask_uri("mongodb+srv://u:p@cluster0.abc.mongodb.net/"), "mongodb+srv://u:****@cluster0.abc.mongodb.net/");
    }
    #[test]
    fn leaves_auth_less_and_password_less_uris_unchanged() {
        assert_eq!(mask_uri("mongodb://localhost:27017"), "mongodb://localhost:27017");
        assert_eq!(mask_uri("mongodb://alice@localhost:27017"), "mongodb://alice@localhost:27017");
    }
    #[test]
    fn returns_non_uri_input_unchanged() {
        assert_eq!(mask_uri(""), "");
        assert_eq!(mask_uri("not a uri"), "not a uri");
    }

    // describe("maskUri — option secrets")
    #[test]
    fn masks_the_proxy_password_the_cert_key_password_and_the_aws_session_token() {
        assert_eq!(
            mask_uri("mongodb://h/?proxyHost=p&proxyPassword=a%40b&tlsCertificateKeyFilePassword=x&tls=true"),
            "mongodb://h/?proxyHost=p&proxyPassword=****&tlsCertificateKeyFilePassword=****&tls=true"
        );
        assert_eq!(
            mask_uri("mongodb://k:s@h/?authMechanismProperties=AWS_SESSION_TOKEN:tok%2Fen&tls=true"),
            "mongodb://k:****@h/?authMechanismProperties=AWS_SESSION_TOKEN:****&tls=true"
        );
    }

    // describe("maskUrisInText")
    #[test]
    fn masks_userinfo_passwords_and_option_secrets_inside_free_text() {
        let text = r#"db.x.find({u: "mongodb://bob:hunter2@h:27017/?proxyPassword=p%40ss&authMechanismProperties=AWS_SESSION_TOKEN:tok,X:y"})"#;
        let out = mask_uris_in_text(text);
        assert!(out.contains("mongodb://bob:****@h"));
        assert!(out.contains("proxyPassword=****&"));
        assert!(out.contains("AWS_SESSION_TOKEN:****,X:y"));
        assert!(!Regex::new("hunter2|p%40ss|tok,").unwrap().is_match(&out));
    }
}

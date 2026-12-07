//! Pure helpers for the master-password vault (the file fallback of saved secrets).
//! Port of `legacy/web/src/lib/domain/vault.ts`.
//!
//! The TS functions take `unknown` / arbitrary objects and match fields by name (every `*Enc`
//! field, the `{ kind, message }` error shape). They take `serde_json::Value` here to keep exactly
//! that behaviour: the app passes `serde_json::to_value(&saved_connections)` or
//! `serde_json::to_value(&app_error)` (core's `AppError` serializes as `{ kind, message }`).

use crate::connuri::string_enum;
use serde_json::{Map, Value};

string_enum!(
    /// What `vault_status` reports.
    VaultStatus { NotNeeded => "not_needed", Locked => "locked", Unlocked => "unlocked", Uninitialized => "uninitialized" }
);

string_enum!(
    /// Why the backend refused to save a secret (see `seal_list` in core `secrets.rs`).
    VaultRefusal { VaultUninitialized => "vault_uninitialized", VaultLocked => "vault_locked", VaultSealFailed => "vault_seal_failed" }
);

/// Why a new master password is not acceptable (message key suffix).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewPasswordProblem {
    Empty,
    Short,
    Mismatch,
}

impl NewPasswordProblem {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Short => "short",
            Self::Mismatch => "mismatch",
        }
    }
}

/// Whether any saved connection keeps a secret in the connections file as plain obfuscated text
/// (not in the OS keychain, not sealed) — the case where offering a master password makes sense.
/// Matches every `*Enc` field by name, so newly added secret fields are covered automatically.
pub fn has_file_secrets(list: &[Value]) -> bool {
    list.iter().any(|c| {
        let Some(rec) = c.as_object() else { return false };
        if rec.get("secretsInKeychain") == Some(&Value::Bool(true)) {
            return false;
        }
        rec.iter().any(|(k, v)| k.ends_with("Enc") && v.as_str().is_some_and(|s| !s.is_empty() && !s.starts_with("vault:")))
    })
}

fn vault_message(e: &Value) -> Option<&str> {
    let o = e.as_object()?;
    if o.get("kind").and_then(Value::as_str) != Some("Vault") {
        return None;
    }
    Some(o.get("message").and_then(Value::as_str).unwrap_or(""))
}

/// The backend rejected the master password (as opposed to some other vault failure).
pub fn is_wrong_password(e: &Value) -> bool {
    vault_message(e).is_some_and(|m| m.to_lowercase().contains("wrong master password"))
}

/// Why a new master password is not acceptable, or `None` when it is fine. Length is counted in
/// code points like the backend.
pub fn new_password_problem(password: &str, confirm: &str) -> Option<NewPasswordProblem> {
    if password.is_empty() {
        return Some(NewPasswordProblem::Empty);
    }
    if password.chars().count() < 8 {
        return Some(NewPasswordProblem::Short);
    }
    if password != confirm {
        return Some(NewPasswordProblem::Mismatch);
    }
    None
}

pub fn vault_refusal(e: &Value) -> Option<VaultRefusal> {
    vault_message(e).and_then(VaultRefusal::parse)
}

/// A copy of `input` with every `*Enc` string field blanked ("save without password").
/// Non-objects are returned unchanged.
pub fn without_secrets(input: &Value) -> Value {
    match input.as_object() {
        Some(o) => Value::Object(
            o.iter()
                .map(|(k, v)| (k.clone(), if k.ends_with("Enc") && v.is_string() { Value::String(String::new()) } else { v.clone() }))
                .collect::<Map<_, _>>(),
        ),
        None => input.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn has_file_secrets_is_true_only_for_plain_obfuscated_secrets_kept_in_the_file() {
        assert!(!has_file_secrets(&[]));
        assert!(!has_file_secrets(&[json!({ "passwordEnc": "", "sshPassphraseEnc": "" })]));
        assert!(has_file_secrets(&[json!({ "passwordEnc": "abc" })]));
        assert!(!has_file_secrets(&[json!({ "passwordEnc": "abc", "secretsInKeychain": true })]));
        assert!(!has_file_secrets(&[json!({ "passwordEnc": "vault:v1:xyz" })]));
    }
    #[test]
    fn has_file_secrets_covers_secret_fields_added_later_without_a_code_change() {
        assert!(has_file_secrets(&[json!({ "proxyPasswordEnc": "x" })]));
        assert!(has_file_secrets(&[json!({ "awsSessionTokenEnc": "x" })]));
        assert!(!has_file_secrets(&[json!({ "label": "Enc-ish", "host": "x" })]));
    }
    #[test]
    fn is_wrong_password_recognizes_the_vaults_wrong_password_error_only() {
        assert!(is_wrong_password(&json!({ "kind": "Vault", "message": "wrong master password" })));
        assert!(!is_wrong_password(&json!({ "kind": "Vault", "message": "vault file is corrupted" })));
        assert!(!is_wrong_password(&json!({ "kind": "Io", "message": "wrong master password" })));
        assert!(!is_wrong_password(&json!("wrong master password")));
        assert!(!is_wrong_password(&Value::Null));
    }
    #[test]
    fn new_password_problem_checks_empty_length_and_confirmation_in_that_order() {
        use NewPasswordProblem::*;
        assert_eq!(new_password_problem("", ""), Some(Empty));
        assert_eq!(new_password_problem("short", "short"), Some(Short));
        // Counted in code points like the backend: 4 astral characters are 4, not 8, UTF-16 units.
        assert_eq!(new_password_problem("😀😀😀😀", "😀😀😀😀"), Some(Short));
        assert_eq!(new_password_problem("😀😀😀😀😀😀😀😀", "😀😀😀😀😀😀😀😀"), None);
        assert_eq!(new_password_problem("longenough", "different1"), Some(Mismatch));
        assert_eq!(new_password_problem("longenough", "longenough"), None);
    }
    #[test]
    fn vault_refusal_recognizes_the_backends_refusal_codes_only() {
        assert_eq!(vault_refusal(&json!({ "kind": "Vault", "message": "vault_locked" })), Some(VaultRefusal::VaultLocked));
        assert_eq!(vault_refusal(&json!({ "kind": "Vault", "message": "vault_uninitialized" })), Some(VaultRefusal::VaultUninitialized));
        assert_eq!(vault_refusal(&json!({ "kind": "Vault", "message": "wrong master password" })), None);
        assert_eq!(vault_refusal(&json!({ "kind": "Io", "message": "vault_locked" })), None);
        assert_eq!(vault_refusal(&Value::Null), None);
    }
    #[test]
    fn without_secrets_blanks_every_enc_field_and_nothing_else() {
        assert_eq!(
            without_secrets(&json!({ "label": "a", "passwordEnc": "x", "proxyPasswordEnc": "y", "port": 1 })),
            json!({ "label": "a", "passwordEnc": "", "proxyPasswordEnc": "", "port": 1 })
        );
    }
}

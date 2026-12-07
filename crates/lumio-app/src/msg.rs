//! Messages sent to the window: a message key plus up to two arguments, translated in
//! `ui/messages.slint` (`Messages.text`). Rust cannot translate bundled `@tr` strings itself.

use lumio_core::error::AppError;
use lumio_domain::connection_error::{classify_error, truncate_error, FriendlyError};

use crate::Msg;

/// A translated message `key` with its arguments (in the order of the message's placeholders).
pub fn msg(key: &str, args: &[&str]) -> Msg {
    Msg {
        key: key.into(),
        arg: args.first().copied().unwrap_or_default().into(),
        arg2: args.get(1).copied().unwrap_or_default().into(),
    }
}

/// Text shown as is (no translation): driver errors, names.
pub fn raw(text: impl Into<slint::SharedString>) -> Msg {
    Msg { key: Default::default(), arg: text.into(), arg2: Default::default() }
}

fn friendly(f: &FriendlyError) -> Msg {
    let args: Vec<&str> = f.params.iter().map(|(_, v)| v.as_str()).collect();
    msg(f.key, &args)
}

/// Legacy `rawErrorText`: `Kind: message` as the frontend saw it (`{ kind, message }`).
pub fn raw_error_text(e: &AppError) -> String {
    let v = serde_json::to_value(e).unwrap_or_default();
    let kind = v.get("kind").and_then(|k| k.as_str()).unwrap_or_default();
    match v.get("message").and_then(|m| m.as_str()) {
        Some(m) if !m.is_empty() => format!("{kind}: {m}"),
        _ => kind.to_string(),
    }
}

/// Legacy `errorMessage`: a localized explanation for a recognized driver error, else the
/// (truncated) raw text.
pub fn error_msg(e: &AppError) -> Msg {
    let raw_text = raw_error_text(e);
    match classify_error(&raw_text) {
        Some(f) => friendly(&f),
        None => raw(truncate_error(&raw_text)),
    }
}

/// The message of a [`FriendlyError`].
pub fn friendly_msg(f: &FriendlyError) -> Msg {
    friendly(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                rs_files(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }

    /// Every key Rust passes to `msg("…")` (plus the domain keys it forwards) has a branch in
    /// `Messages.text`, so no message ever shows up untranslated or blank.
    #[test]
    fn every_key_sent_from_rust_is_handled_by_messages_slint() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let slint = std::fs::read_to_string(root.join("ui/messages.slint")).unwrap();
        let mut files = Vec::new();
        rs_files(&root.join("src"), &mut files);
        let mut keys: Vec<String> = Vec::new();
        for f in files {
            let src = std::fs::read_to_string(&f).unwrap();
            for part in src.split("msg(\"").skip(1) {
                if let Some(end) = part.find('"') {
                    keys.push(part[..end].to_string());
                }
            }
        }
        // Keys produced by lumio-domain and forwarded unchanged.
        for k in ["err_conn_unreachable", "err_conn_atlas_unreachable", "err_conn_refused", "err_conn_tls", "err_auth_failed", "err_conn_dns"] {
            keys.push(k.into());
        }
        for k in ["err_not_authorized", "err_dup_key_index", "err_dup_key", "err_validation_failed", "err_csfle_plaintext_required"] {
            keys.push(k.into());
        }
        for step in ["parse", "srv", "ssh", "dns", "tcp", "tls", "hello", "auth", "proxy"] {
            keys.push(format!("diag_step_{step}"));
        }
        assert!(keys.len() > 20, "the scan found the msg(\"…\") calls");
        for k in keys {
            assert!(slint.contains(&format!("m.key == \"{k}\"")), "`{k}` is not handled in ui/messages.slint");
        }
    }

    #[test]
    fn recognized_errors_become_keys_and_others_stay_raw() {
        let m = error_msg(&AppError::Connection("Server selection timeout: No available servers".into()));
        assert_eq!(m.key, "err_conn_unreachable");
        let m = error_msg(&AppError::Connection("something odd".into()));
        assert_eq!(m.key, "");
        assert_eq!(m.arg, "Connection: something odd");
    }
}

//! Messages sent to the window: a message key plus up to two arguments, translated in
//! `crates/lumio-ui/ui/messages.slint` (`Messages.text`). Rust cannot translate bundled `@tr` strings itself.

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

/// `key` translated on the Rust side, for plain-string rows (background-task labels, the export
/// summary): `{0}`, `{1}`… = `args`; `lang` = the window's `language-key`.
pub fn text_now(lang: &str, key: &str, args: &[&str]) -> String {
    let mut t = crate::i18n::catalog::text(key, lang).unwrap_or_else(|| key.to_string());
    for (i, a) in args.iter().enumerate() {
        t = t.replace(&format!("{{{i}}}"), a);
    }
    t
}

/// 0.6.0 `msgCount`'s key choice: `<key>_one` when `count` is 1 and the catalog has that variant, else
/// `key` (`lumio_domain::plural`). Arguments stay positional, so the caller passes [`count_text`]
/// where the chosen text has the count.
pub fn count_key(key: &str, count: f64) -> String {
    let one = format!("{key}_one");
    lumio_domain::plural::plural(count, || if crate::i18n::catalog::text(&one, "en").is_some() { one.clone() } else { key.to_string() }, || key.to_string())
}

/// A counted message (0.6.0 `msgCount`) whose only argument is the count, thousands-grouped
/// (`1,204`, `count.toLocaleString("en-US")`).
pub fn msg_count(key: &str, count: usize) -> Msg {
    let n = count as f64;
    msg(&count_key(key, n), &[&count_text(n)])
}

/// The count as 0.6.0 formatted it for counted messages (`toLocaleString("en-US")`).
pub fn count_text(count: f64) -> String {
    lumio_domain::stats::format_count(Some(count))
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
    use crate::i18n::po_gen;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};

    // msgkey.test.ts
    #[test]
    fn msg_count_uses_the_one_form_for_1_and_formats_the_count() {
        let one = msg_count("undo_delete", 1);
        assert_eq!(text_now("en", &one.key, &[&one.arg]), "Deleted 1 document");
        let many = msg_count("undo_delete", 1204);
        assert_eq!(text_now("en", &many.key, &[&many.arg]), "Deleted 1,204 documents");
    }

    #[test]
    fn msg_count_falls_back_to_the_key_when_unknown() {
        assert_eq!(count_key("nope_key", 1.0), "nope_key");
        assert_eq!(text_now("en", &msg_count("nope_key", 2).key, &[]), "nope_key");
    }

    #[test]
    fn count_key_without_a_one_variant_keeps_the_key() {
        assert_eq!(count_key("jobs_running_warning", 1.0), "jobs_running_warning");
        assert_eq!(count_key("pending_quit_warning", 1.0), "pending_quit_warning_one");
        assert_eq!(count_key("pending_quit_warning", 0.0), "pending_quit_warning");
    }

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

    /// `"snake_case"` string literals of a Rust source (identifier-like runs between two quotes).
    fn key_literals(src: &str) -> Vec<&str> {
        let b = src.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'"' {
                let start = i + 1;
                let mut j = start;
                while j < b.len() && (b[j].is_ascii_lowercase() || b[j].is_ascii_digit() || b[j] == b'_') {
                    j += 1;
                }
                if j > start && j < b.len() && b[j] == b'"' && b[start..j].contains(&b'_') {
                    out.push(&src[start..j]);
                }
                i = j.max(start);
            } else {
                i += 1;
            }
        }
        out
    }

    /// Every key Rust may send: each string literal under `src/` that is a catalog key (keys are
    /// often picked indirectly, e.g. `let key = if … { "a" } else { "b" }; msg(key, …)`), plus the
    /// keys produced by lumio-domain and forwarded unchanged (`friendly_msg`, diagnosis steps).
    fn keys_sent_from_rust() -> BTreeSet<String> {
        let catalog: BTreeSet<String> = po_gen::load().unwrap().into_iter().map(|m| m.key).collect();
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        rs_files(&root.join("src"), &mut files);
        let mut keys = BTreeSet::new();
        for f in files {
            let src = std::fs::read_to_string(&f).unwrap();
            // `msg_count("key", n)` may send `key` or its `key_one` variant.
            for part in src.split("msg_count(\"").skip(1) {
                if let Some(end) = part.find('"') {
                    let one = format!("{}_one", &part[..end]);
                    if catalog.contains(&one) {
                        keys.insert(one);
                    }
                }
            }
            for part in src.split("msg(\"").skip(1) {
                if let Some(end) = part.find('"') {
                    keys.insert(part[..end].to_string());
                }
            }
            keys.extend(key_literals(&src).into_iter().filter(|k| catalog.contains(*k)).map(str::to_string));
        }
        for k in ["err_conn_unreachable", "err_conn_atlas_unreachable", "err_conn_refused", "err_conn_tls", "err_auth_failed", "err_conn_dns"] {
            keys.insert(k.into());
        }
        for k in ["err_not_authorized", "err_dup_key_index", "err_dup_key", "err_validation_failed", "err_csfle_plaintext_required"] {
            keys.insert(k.into());
        }
        for step in ["parse", "srv", "ssh", "dns", "tcp", "tls", "hello", "auth", "proxy"] {
            keys.insert(format!("diag_step_{step}"));
        }
        for group in ["general", "editor", "grid", "navigation"] {
            keys.insert(format!("shortcuts_group_{group}")); // controllers/shell.rs
        }
        // Filter chip operators (`chip_op_<ChipOp::as_str>`, controllers/collection_tabs.rs).
        for op in [
            "eq", "ne", "contains", "startsWith", "in", "exists", "notExists", "gt", "gte", "lt", "lte", "between", "lastDays", "before", "after", "today", "elemMatch", "size", "isTrue", "isFalse",
        ] {
            keys.insert(format!("chip_op_{op}"));
        }
        // Undo toast labels (`lumio_domain::undo::describe_undo`, controllers/undo.rs) and document
        // parse errors (`lumio_domain::docparse`, the DocPeek draft).
        for k in ["undo_cell", "undo_replace", "undo_insert", "undo_delete", "undo_delete_one", "err_doc_syntax", "err_doc_not_object"] {
            keys.insert(k.into());
        }
        // masterKey field labels of the Encryption tab (lumio_domain::csfle::master_fields, controllers/server/csfle.rs).
        for p in lumio_domain::csfle::KMS_PROVIDERS {
            keys.extend(lumio_domain::csfle::master_fields(p).iter().map(|f| f.label_key.to_string()));
        }
        keys.remove("…"); // doc comments quoting `msg("…")`
        keys
    }

    fn slint_literal(s: &str) -> String {
        let mut out = String::from('"');
        for c in s.chars() {
            match c {
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                '\n' => out.push_str("\\n"),
                c => out.push(c),
            }
        }
        out.push('"');
        out
    }

    /// `lumio-ui/ui/messages.slint` generated from the keys Rust sends and the message catalog (legacy
    /// messages + `po/extra.json`): one branch per key, sorted; a message takes `m.arg` / `m.arg2` in
    /// the order of its placeholders (at most two).
    fn render_messages_slint() -> String {
        let catalog: BTreeMap<String, po_gen::Message> = po_gen::load().unwrap().into_iter().map(|m| (m.key.clone(), m)).collect();
        let mut out = String::from(concat!(
            "// GENERATED by scripts/messages_slint.sh (test `msg::tests`) — do not edit by hand.\n",
            "// Messages produced by Rust (status line, toasts, form errors, dialogs). Rust has no translation API\n",
            "// for bundled translations, so it sends a message key + up to two arguments (src/msg.rs) and the\n",
            "// text is translated here with @tr. An empty key shows `arg` as is (raw text, e.g. a driver error).\n",
            "// One branch per key of the msg(...) calls under src/ (plus keys forwarded from lumio-domain).\n",
            "\n",
            "export struct Msg {\n    key: string,\n    arg: string,\n    arg2: string,\n}\n\n",
            "export global Messages {\n    public pure function text(m: Msg) -> string {\n",
        ));
        let missing: Vec<String> = keys_sent_from_rust().into_iter().filter(|k| !catalog.contains_key(k)).collect();
        assert!(missing.is_empty(), "sent from Rust but not in the catalog (add them to po/extra.json): {missing:?}");
        for key in keys_sent_from_rust() {
            let m = &catalog[&key];
            let (text, _) = po_gen::slint_pair(m).unwrap();
            let args = match po_gen::placeholders(&m.en).len() {
                0 => "",
                1 => ", m.arg",
                2 => ", m.arg, m.arg2",
                // Msg carries at most two arguments: such keys are only translated in Rust
                // (`text_now`, e.g. `undo_partial`), never sent as a Msg.
                _ => continue,
            };
            out.push_str(&format!(
                "        if m.key == {k} {{\n            return @tr({k} => {t}{args});\n        }}\n",
                k = slint_literal(&key),
                t = slint_literal(&text)
            ));
        }
        out.push_str("        return m.arg;\n    }\n}\n");
        out
    }

    /// Regenerates `lumio-ui/ui/messages.slint` when `LUMIO_WRITE_MESSAGES=1`, otherwise fails when it is
    /// stale — so every key Rust sends has a translated branch and nobody edits the file by hand.
    #[test]
    fn messages_slint_is_generated_from_the_keys_sent_from_rust() {
        assert!(keys_sent_from_rust().len() > 20, "the scan found the msg(...) calls");
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../lumio-ui/ui/messages.slint");
        let generated = render_messages_slint();
        if std::env::var("LUMIO_WRITE_MESSAGES").as_deref() == Ok("1") {
            std::fs::write(&path, &generated).unwrap();
        }
        let committed = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(committed == generated, "{} is stale: run scripts/messages_slint.sh", path.display());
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

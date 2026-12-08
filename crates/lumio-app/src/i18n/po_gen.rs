//! Message catalog converter (test-only code, run by `scripts/messages_to_po.sh`).
//!
//! Input: the inlang message-format files of the 0.6.0 app (`legacy/web/messages/{en,vi}.json`, flat
//! `"key": "text with {name}"`, no plural objects) plus `po/extra.json` for keys the Slint app adds
//! (`{"key": {"en": "...", "vi": "..."}}`).
//! Output: `crates/lumio-ui/po/vi/LC_MESSAGES/lumio-ui.po` with `msgctxt` = key, `msgid` = English, `msgstr` = Vietnamese.
//!
//! Slint's `@tr` only accepts `{}`, `{0}`, `{1}`… (and `{n}` in plural forms), so every named variable is
//! renumbered by its first appearance in the English text and the same numbers are used in the
//! Vietnamese text. A `.slint` file therefore writes e.g.
//! `@tr("status_bar_collections" => "{0} · {1} collections", label, count)`.

use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub key: String,
    pub en: String,
    pub vi: String,
}

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

pub fn messages_dir() -> PathBuf {
    manifest_dir().join("../../legacy/web/messages")
}

pub fn extra_path() -> PathBuf {
    manifest_dir().join("../lumio-ui/po/extra.json")
}

pub fn po_path() -> PathBuf {
    manifest_dir().join("../lumio-ui/po/vi/LC_MESSAGES/lumio-ui.po")
}

fn read_json(path: &Path) -> Result<serde_json::Map<String, Value>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    match serde_json::from_str::<Value>(&text).map_err(|e| format!("{}: {e}", path.display()))? {
        Value::Object(m) => Ok(m),
        _ => Err(format!("{}: top level is not an object", path.display())),
    }
}

/// A flat inlang file: every value except `$schema` must be a string.
pub fn read_flat(path: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    for (k, v) in read_json(path)? {
        if k == "$schema" {
            continue;
        }
        match v {
            Value::String(s) => {
                out.insert(k, s);
            }
            _ => return Err(format!("{}: `{k}` is not a plain string (plural/variant messages are not supported)", path.display())),
        }
    }
    Ok(out)
}

/// `po/extra.json`: `{"key": {"en": "...", "vi": "..."}}`.
pub fn read_extra(path: &Path) -> Result<BTreeMap<String, (String, String)>, String> {
    let mut out = BTreeMap::new();
    for (k, v) in read_json(path)? {
        if k == "$comment" {
            continue;
        }
        let get = |lang: &str| v.get(lang).and_then(Value::as_str).map(str::to_owned);
        match (get("en"), get("vi")) {
            (Some(en), Some(vi)) => {
                out.insert(k, (en, vi));
            }
            _ => return Err(format!("{}: `{k}` needs string `en` and `vi`", path.display())),
        }
    }
    Ok(out)
}

/// Merges the legacy catalog and the extra keys, sorted by key.
pub fn merge(
    en: BTreeMap<String, String>,
    mut vi: BTreeMap<String, String>,
    extra: BTreeMap<String, (String, String)>,
) -> Result<Vec<Message>, String> {
    let mut out = BTreeMap::new();
    for (key, en_text) in en {
        let vi_text = vi.remove(&key).ok_or_else(|| format!("`{key}` is missing in vi.json"))?;
        out.insert(key.clone(), Message { key, en: en_text, vi: vi_text });
    }
    if let Some(k) = vi.keys().next() {
        return Err(format!("`{k}` is in vi.json but not in en.json"));
    }
    for (key, (en_text, vi_text)) in extra {
        if out.contains_key(&key) {
            return Err(format!("extra.json key `{key}` already exists in en.json"));
        }
        out.insert(key.clone(), Message { key, en: en_text, vi: vi_text });
    }
    Ok(out.into_values().collect())
}

pub fn load() -> Result<Vec<Message>, String> {
    let dir = messages_dir();
    merge(read_flat(&dir.join("en.json"))?, read_flat(&dir.join("vi.json"))?, read_extra(&extra_path())?)
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Splits `s` into literal text and `{name}` placeholders (a name is `[A-Za-z_][A-Za-z0-9_]*`).
enum Piece<'a> {
    Text(char),
    Var(&'a str),
}

fn pieces(s: &str) -> Vec<Piece<'_>> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(c) = s[i..].chars().next() {
        if c == '{' {
            let rest = &s[i + 1..];
            let len = rest.find(|ch: char| !is_ident(ch)).unwrap_or(rest.len());
            if len > 0 && rest.starts_with(is_ident_start) && rest[len..].starts_with('}') {
                out.push(Piece::Var(&rest[..len]));
                i += len + 2;
                continue;
            }
        }
        out.push(Piece::Text(c));
        i += c.len_utf8();
    }
    out
}

/// Named placeholders in order of first appearance, without duplicates.
pub fn placeholders(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in pieces(s) {
        if let Piece::Var(v) = p {
            if !out.iter().any(|o| o == v) {
                out.push(v.to_owned());
            }
        }
    }
    out
}

/// Rewrites `s` for Slint: `{name}` → `{index in vars}`, literal `{`/`}` → `{{`/`}}`.
pub fn to_slint(s: &str, vars: &[String]) -> Result<String, String> {
    let mut out = String::with_capacity(s.len());
    for p in pieces(s) {
        match p {
            Piece::Var(v) => {
                let idx = vars.iter().position(|o| o == v).ok_or_else(|| format!("unknown placeholder {{{v}}} in {s:?}"))?;
                out.push_str(&format!("{{{idx}}}"));
            }
            Piece::Text('{') => out.push_str("{{"),
            Piece::Text('}') => out.push_str("}}"),
            Piece::Text(c) => out.push(c),
        }
    }
    Ok(out)
}

/// The `(msgid, msgstr)` pair of a message, both in Slint placeholder syntax.
pub fn slint_pair(m: &Message) -> Result<(String, String), String> {
    let vars = placeholders(&m.en);
    let vi_vars: BTreeSet<String> = placeholders(&m.vi).into_iter().collect();
    let en_vars: BTreeSet<String> = vars.iter().cloned().collect();
    if vi_vars != en_vars {
        return Err(format!("`{}`: placeholders differ: en {en_vars:?}, vi {vi_vars:?}", m.key));
    }
    Ok((to_slint(&m.en, &vars)?, to_slint(&m.vi, &vars)?))
}

pub fn po_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

pub fn render_po(messages: &[Message]) -> Result<String, String> {
    let mut out = String::new();
    out.push_str("# LumioNG Vietnamese UI catalog.\n");
    out.push_str("# GENERATED by scripts/messages_to_po.sh from legacy/web/messages/{en,vi}.json and po/extra.json.\n");
    out.push_str("# Do not edit by hand: change the JSON sources and regenerate.\n");
    out.push_str("msgid \"\"\nmsgstr \"\"\n");
    out.push_str("\"Project-Id-Version: lumio-app\\n\"\n");
    out.push_str("\"Language: vi\\n\"\n");
    out.push_str("\"MIME-Version: 1.0\\n\"\n");
    out.push_str("\"Content-Type: text/plain; charset=UTF-8\\n\"\n");
    out.push_str("\"Content-Transfer-Encoding: 8bit\\n\"\n");
    for m in messages {
        let (id, msgstr) = slint_pair(m)?;
        out.push('\n');
        let vars = placeholders(&m.en);
        if !vars.is_empty() {
            let legend: Vec<String> = vars.iter().enumerate().map(|(i, v)| format!("{{{i}}} = {v}")).collect();
            out.push_str(&format!("#. {}\n", legend.join(", ")));
        }
        out.push_str(&format!("msgctxt \"{}\"\n", po_escape(&m.key)));
        out.push_str(&format!("msgid \"{}\"\n", po_escape(&id)));
        out.push_str(&format!("msgstr \"{}\"\n", po_escape(&msgstr)));
    }
    Ok(out)
}

/// A po entry as read back from the generated file (tests only need ctxt/id/str).
#[derive(Debug, Default, Clone)]
pub struct PoEntry {
    pub ctxt: String,
    pub id: String,
    pub msgstr: String,
}

fn po_unescape(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(o) => out.push(o),
            None => {}
        }
    }
    out
}

/// Minimal reader for the files `render_po` writes (one quoted string per keyword line, plus continuations).
pub fn parse_po(text: &str) -> Vec<PoEntry> {
    let mut entries = Vec::new();
    let mut cur = PoEntry::default();
    let mut field: Option<&str> = None;
    // Exactly one quote off each end: an escaped quote just before the closing quote must survive.
    let quoted = |s: &str| {
        let s = s.trim();
        let s = s.strip_prefix('"').unwrap_or(s);
        po_unescape(s.strip_suffix('"').unwrap_or(s))
    };
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("msgctxt ") {
            if !cur.id.is_empty() || !cur.ctxt.is_empty() {
                entries.push(std::mem::take(&mut cur));
            }
            cur.ctxt = quoted(rest);
            field = Some("ctxt");
        } else if let Some(rest) = line.strip_prefix("msgid ") {
            cur.id = quoted(rest);
            field = Some("id");
        } else if let Some(rest) = line.strip_prefix("msgstr ") {
            cur.msgstr = quoted(rest);
            field = Some("str");
        } else if line.starts_with('"') {
            let s = quoted(line);
            match field {
                Some("ctxt") => cur.ctxt.push_str(&s),
                Some("id") => cur.id.push_str(&s),
                Some("str") => cur.msgstr.push_str(&s),
                _ => {}
            }
        }
    }
    if !cur.ctxt.is_empty() {
        entries.push(cur);
    }
    entries.retain(|e| !e.ctxt.is_empty());
    entries
}

/// `@tr("context" => "text", …)` calls found in `.slint` source, as `(context, text)`.
/// A call without a context is returned with an empty context.
pub fn tr_calls(src: &str) -> Vec<(String, String)> {
    fn literal(s: &str) -> Option<(String, &str)> {
        let s = s.trim_start().strip_prefix('"')?;
        let mut out = String::new();
        let mut it = s.char_indices();
        while let Some((i, c)) = it.next() {
            match c {
                '"' => return Some((out, &s[i + 1..])),
                '\\' => match it.next()?.1 {
                    'n' => out.push('\n'),
                    o => out.push(o),
                },
                c => out.push(c),
            }
        }
        None
    }
    let mut out = Vec::new();
    let mut rest = src;
    while let Some(pos) = rest.find("@tr(") {
        rest = &rest[pos + 4..];
        let Some((first, after)) = literal(rest) else { continue };
        match after.trim_start().strip_prefix("=>").and_then(literal) {
            Some((text, _)) => out.push((first, text)),
            None => out.push((String::new(), first)),
        }
    }
    out
}

fn slint_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            slint_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "slint") {
            out.push(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn placeholders_in_first_appearance_order_without_duplicates() {
        assert_eq!(placeholders("{b} of {a} and {b}"), s(&["b", "a"]));
        assert_eq!(placeholders("no vars, {1} {} { x } {-}"), Vec::<String>::new());
    }

    #[test]
    fn to_slint_numbers_vars_and_escapes_literal_braces() {
        let vars = s(&["label", "count"]);
        assert_eq!(to_slint("{label} · {count} collections", &vars).unwrap(), "{0} · {1} collections");
        assert_eq!(to_slint("{count} trong {label}", &vars).unwrap(), "{1} trong {0}");
        assert_eq!(to_slint("{ a } {}", &vars).unwrap(), "{{ a }} {{}}");
        assert!(to_slint("{other}", &vars).is_err());
    }

    #[test]
    fn po_escape_round_trips_through_the_reader() {
        let m = Message { key: "k".into(), en: "Say \"{name}\"\\\n\t".into(), vi: "Nói \"{name}\"".into() };
        let po = render_po(std::slice::from_ref(&m)).unwrap();
        let e = &parse_po(&po)[0];
        assert_eq!(e.ctxt, "k");
        assert_eq!(e.id, "Say \"{0}\"\\\n\t");
        assert_eq!(e.msgstr, "Nói \"{0}\"");
        assert!(po.contains("#. {0} = name\n"));
    }

    #[test]
    fn merge_rejects_missing_translation_and_duplicate_extra_keys() {
        let en = BTreeMap::from([("a".to_string(), "A".to_string())]);
        assert!(merge(en.clone(), BTreeMap::new(), BTreeMap::new()).is_err());
        let vi = BTreeMap::from([("a".to_string(), "Á".to_string())]);
        let dup = BTreeMap::from([("a".to_string(), ("A".to_string(), "Á".to_string()))]);
        assert!(merge(en.clone(), vi.clone(), dup).is_err());
        assert_eq!(merge(en, vi, BTreeMap::new()).unwrap().len(), 1);
    }

    #[test]
    fn tr_calls_reads_context_and_text() {
        let src = r#"title: @tr("menu_file" => "File"); x: @tr("a \"q\"", 1); y: @tr( "k" =>"{0} x", v);"#;
        assert_eq!(
            tr_calls(src),
            vec![
                ("menu_file".to_string(), "File".to_string()),
                (String::new(), "a \"q\"".to_string()),
                ("k".to_string(), "{0} x".to_string()),
            ]
        );
    }

    /// Regenerates the catalog when `LUMIO_WRITE_PO=1`, otherwise fails if the committed file is stale.
    #[test]
    fn generated_po_is_up_to_date() {
        let po = render_po(&load().unwrap()).unwrap();
        let path = po_path();
        if std::env::var("LUMIO_WRITE_PO").as_deref() == Ok("1") {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &po).unwrap();
        }
        let committed = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(committed == po, "{} is stale: run scripts/messages_to_po.sh", path.display());
    }

    #[test]
    fn every_en_key_is_in_the_po_with_the_converted_english_text() {
        let en = read_flat(&messages_dir().join("en.json")).unwrap();
        assert!(en.len() >= 1747, "en.json shrank to {} keys", en.len());
        let po: BTreeMap<String, PoEntry> =
            parse_po(&std::fs::read_to_string(po_path()).unwrap()).into_iter().map(|e| (e.ctxt.clone(), e)).collect();
        for (key, text) in &en {
            let entry = po.get(key).unwrap_or_else(|| panic!("`{key}` missing from the po"));
            assert_eq!(entry.id, to_slint(text, &placeholders(text)).unwrap(), "`{key}`");
            assert!(!entry.msgstr.is_empty(), "`{key}` has no Vietnamese text");
        }
    }

    #[test]
    fn placeholders_are_consistent_between_en_and_vi() {
        for m in load().unwrap() {
            slint_pair(&m).unwrap();
        }
        let numbered = |s: &str| -> BTreeSet<String> {
            let mut out = BTreeSet::new();
            let mut rest = s;
            while let Some(p) = rest.find('{') {
                rest = &rest[p + 1..];
                if let Some(end) = rest.find('}') {
                    if rest[..end].chars().all(|c| c.is_ascii_digit()) && end > 0 {
                        out.insert(rest[..end].to_string());
                    }
                }
            }
            out
        };
        for e in parse_po(&std::fs::read_to_string(po_path()).unwrap()) {
            assert_eq!(numbered(&e.id), numbered(&e.msgstr), "`{}`", e.ctxt);
        }
    }

    /// A `@tr` whose context/text is not in the catalog silently shows English, so check every call.
    #[test]
    fn every_slint_tr_call_matches_the_catalog() {
        let catalog: BTreeMap<String, String> = load()
            .unwrap()
            .iter()
            .map(|m| (m.key.clone(), slint_pair(m).unwrap().0))
            .collect();
        let mut files = Vec::new();
        slint_files(&manifest_dir().join("../lumio-ui/ui"), &mut files);
        assert!(!files.is_empty());
        let mut calls = 0;
        for f in files {
            for (ctx, text) in tr_calls(&std::fs::read_to_string(&f).unwrap()) {
                calls += 1;
                assert!(!ctx.is_empty(), "{}: @tr({text:?}) needs a message key as context", f.display());
                let expected = catalog.get(&ctx).unwrap_or_else(|| panic!("{}: unknown message key `{ctx}`", f.display()));
                assert_eq!(&text, expected, "{}: text of `{ctx}` differs from the catalog", f.display());
            }
        }
        assert!(calls > 0);
    }
}

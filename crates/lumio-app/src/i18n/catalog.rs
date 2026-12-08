//! Rust-side lookup of the bundled catalog, for the few texts Rust itself must match on (command
//! palette labels: ranking needs the text the user sees). Everything shown is still translated by
//! `@tr` in Slint. Source: the same `lumio-ui/po/vi/LC_MESSAGES/lumio-ui.po` (msgctxt = key, msgid = English
//! in Slint's `{0}` form, msgstr = Vietnamese).

use std::collections::HashMap;
use std::sync::LazyLock;

const VI_PO: &str = include_str!("../../../lumio-ui/po/vi/LC_MESSAGES/lumio-ui.po");

/// key → (English, Vietnamese).
static CATALOG: LazyLock<HashMap<String, (String, String)>> = LazyLock::new(|| parse(VI_PO));

fn unquote(line: &str) -> Option<String> {
    let s = line.trim().strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(o) => out.push(o),
            None => {}
        }
    }
    Some(out)
}

fn parse(text: &str) -> HashMap<String, (String, String)> {
    #[derive(Clone, Copy, PartialEq)]
    enum Field {
        None,
        Ctxt,
        Id,
        Str,
    }
    let mut map = HashMap::new();
    let (mut ctxt, mut id, mut st) = (String::new(), String::new(), String::new());
    let mut field = Field::None;
    let mut flush = |ctxt: &mut String, id: &mut String, st: &mut String| {
        if !ctxt.is_empty() {
            map.insert(std::mem::take(ctxt), (std::mem::take(id), std::mem::take(st)));
        }
        ctxt.clear();
        id.clear();
        st.clear();
    };
    for line in text.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("msgctxt ") {
            flush(&mut ctxt, &mut id, &mut st);
            ctxt = unquote(rest).unwrap_or_default();
            field = Field::Ctxt;
        } else if let Some(rest) = l.strip_prefix("msgid ") {
            id = unquote(rest).unwrap_or_default();
            field = Field::Id;
        } else if let Some(rest) = l.strip_prefix("msgstr ") {
            st = unquote(rest).unwrap_or_default();
            field = Field::Str;
        } else if l.starts_with('"') {
            let more = unquote(l).unwrap_or_default();
            match field {
                Field::Ctxt => ctxt.push_str(&more),
                Field::Id => id.push_str(&more),
                Field::Str => st.push_str(&more),
                Field::None => {}
            }
        } else if l.is_empty() {
            field = Field::None;
        }
    }
    flush(&mut ctxt, &mut id, &mut st);
    map
}

/// The text of `key` in `lang` ("en" | "vi"); `None` for an unknown key. Placeholders stay `{0}`.
pub fn text(key: &str, lang: &str) -> Option<String> {
    let (en, vi) = CATALOG.get(key)?;
    Some(if lang == "vi" && !vi.is_empty() { vi.clone() } else { en.clone() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_up_both_languages() {
        assert_eq!(text("menu_about", "en").as_deref(), Some("About"));
        let vi = text("menu_about", "vi").unwrap();
        assert!(!vi.is_empty() && vi != "About", "{vi}");
        assert_eq!(text("no_such_key", "en"), None);
    }

    #[test]
    fn parses_continuation_lines_and_escapes() {
        let m = parse("msgctxt \"k\"\nmsgid \"\"\n\"a \\\"b\\\"\"\nmsgstr \"x\"\n");
        assert_eq!(m.get("k"), Some(&("a \"b\"".to_string(), "x".to_string())));
    }
}

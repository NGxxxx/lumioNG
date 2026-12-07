//! Grid quick search over displayed cell text. Port of `search.ts`.
//! Patterns use the `regex` crate syntax (JS RegExp minus lookaround/backreferences; those
//! patterns are reported as invalid, i.e. `None`).
use regex::{Regex, RegexBuilder};

use crate::doc::Doc;
use crate::extjson::describe_value;
use crate::schema::get_by_path;

/// Compile a quick-search term case-insensitively; `None` for an empty or invalid pattern.
pub fn compile_search(term: &str) -> Option<Regex> {
    if term.is_empty() {
        return None;
    }
    RegexBuilder::new(term).case_insensitive(true).build().ok()
}

/// Displayed text of the value at `path` (a missing field displays as JS `String(undefined)`).
fn display_at(doc: &Doc, path: &str) -> String {
    get_by_path(doc, path).map_or_else(|| "undefined".to_string(), |v| describe_value(v).display)
}

/// True if any column's displayed value (same text the grid renders) matches `re`.
pub fn doc_matches_search<S: AsRef<str>>(doc: &Doc, columns: &[S], re: &Regex) -> bool {
    columns.iter().any(|c| re.is_match(&display_at(doc, c.as_ref())))
}

/// Indices of matching rows; `re == None` means "no filter" and returns `None`.
pub fn matching_indices<S: AsRef<str>>(docs: &[Doc], columns: &[S], re: Option<&Regex>) -> Option<Vec<usize>> {
    let re = re?;
    Some(docs.iter().enumerate().filter(|(_, d)| doc_matches_search(d, columns, re)).map(|(i, _)| i).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc(v: serde_json::Value) -> Doc {
        v.as_object().unwrap().clone()
    }
    fn re(p: &str) -> Regex {
        compile_search(p).unwrap()
    }

    #[test]
    fn empty_term_is_none() {
        assert!(compile_search("").is_none());
    }

    #[test]
    fn compiles_case_insensitively() {
        let r = re("ab.c");
        assert!(r.is_match("XXabYcXX"));
        assert!(!r.is_match("no match"));
        assert!(re("WIDG").is_match("widget"));
    }

    #[test]
    fn invalid_pattern_is_none() {
        assert!(compile_search("[unterminated").is_none());
    }

    const COLS: [&str; 3] = ["name", "_id", "tags"];

    #[test]
    fn matches_plain_string_field() {
        let d = doc(json!({ "_id": { "$oid": "abc123" }, "name": "Widget" }));
        assert!(doc_matches_search(&d, &COLS, &re("widg")));
        assert!(!doc_matches_search(&d, &COLS, &re("gizmo")));
    }

    #[test]
    fn matches_object_id_hex() {
        let d = doc(json!({ "_id": { "$oid": "deadbeef0000000000000001" }, "name": "x" }));
        assert!(doc_matches_search(&d, &COLS, &re("deadbeef")));
    }

    #[test]
    fn matches_array_field() {
        let d = doc(json!({ "_id": { "$oid": "a" }, "tags": ["red", "blue"] }));
        assert!(doc_matches_search(&d, &COLS, &re("blue")));
    }

    fn docs() -> Vec<Doc> {
        vec![doc(json!({ "name": "Alpha" })), doc(json!({ "name": "Beta" })), doc(json!({ "name": "Gamma" }))]
    }

    #[test]
    fn none_regex_means_unfiltered() {
        assert_eq!(matching_indices(&docs(), &["name"], None), None);
    }

    #[test]
    fn indices_in_order() {
        assert_eq!(matching_indices(&docs(), &["name"], Some(&re("^(alpha|gamma)$"))), Some(vec![0, 2]));
    }

    #[test]
    fn empty_not_none_when_nothing_matches() {
        assert_eq!(matching_indices(&docs(), &["name"], Some(&re("zzz"))), Some(vec![]));
    }
}

//! Helpers for the Query tab editor: seeding a new statement template and locating the method
//! call governing the caret, for autocomplete. Port of `queryStatement.ts`.
//!
//! Public positions are char offsets (see `completion`).

use std::sync::LazyLock;

use regex::Regex;

use crate::completion::{byte_to_char, char_to_byte};

/// Full mongosh-style statement seeded into a new Query editor.
pub fn aggregate_template(coll: &str) -> String {
    format!("db.getCollection(\"{coll}\").aggregate([\n  {{ \"$match\": {{}} }}\n])")
}

// db.getCollection("X").<m>(   OR   db.X.<m>(   OR   db.getSiblingDB("d").getCollection("X").<m>( —
// the optional getSiblingDB(...) hop is part of the SAME match so `start` is the true beginning of
// the chain. countDocuments before count so the longer wins. `(?-u:\b)` = JS's ASCII `\b`.
static HEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?-u:\b)db(?-u:\b)(?:\s*\.\s*getSiblingDB\(\s*["'][^"']*["']\s*\))*\s*\.\s*(?:getCollection\(\s*["']([^"']*)["']\s*\)|([A-Za-z0-9_$.]+))\s*\.\s*(aggregate|find|countDocuments|count|distinct|insertOne|insertMany|updateOne|updateMany|replaceOne|deleteOne|deleteMany)\s*\("#,
    )
    .expect("valid regex")
});

/// The supported method call governing a position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodHead {
    pub method: String,
    pub coll: String,
    /// Offset of the call's opening `(`.
    pub arg_open: usize,
    /// Offset where the whole `db…` chain starts.
    pub start: usize,
}

/// Byte-offset variant (positions in and out are bytes).
pub(crate) fn method_head_at_byte(text: &str, pos: usize) -> Option<MethodHead> {
    let mut best = None;
    for m in HEAD.captures_iter(text) {
        let whole = m.get(0).expect("group 0");
        let arg_open = whole.end() - 1;
        if arg_open > pos {
            break; // matches run left-to-right; the rest open after the caret
        }
        let coll = m.get(1).or_else(|| m.get(2)).map_or("", |g| g.as_str());
        best = Some(MethodHead { method: m[3].to_string(), coll: coll.to_string(), arg_open, start: whole.start() });
    }
    best
}

/// The last `db.<coll>.<method>(` whose `(` is at or before char offset `pos`, so multi-statement
/// editors classify the right statement; `None` if none.
pub fn method_head_at(text: &str, pos: usize) -> Option<MethodHead> {
    let h = method_head_at_byte(text, char_to_byte(text, pos))?;
    Some(MethodHead { arg_open: byte_to_char(text, h.arg_open), start: byte_to_char(text, h.start), ..h })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeds_a_get_collection_aggregate_template() {
        assert_eq!(aggregate_template("movies"), "db.getCollection(\"movies\").aggregate([\n  { \"$match\": {} }\n])");
    }

    #[test]
    fn handles_an_empty_collection_name() {
        assert!(aggregate_template("").contains("db.getCollection(\"\").aggregate("));
    }

    #[test]
    fn returns_method_coll_and_index_of_its_opening_paren() {
        let text = r#"db.c.find({ "a": 1 })"#;
        let h = method_head_at(text, text.chars().count()).unwrap();
        assert_eq!(h.method, "find");
        assert_eq!(h.coll, "c");
        assert_eq!(text.chars().nth(h.arg_open), Some('('));
        assert_eq!(h.start, 0);
    }

    #[test]
    fn resolves_the_collection_through_get_collection() {
        let t = r#"db.getCollection("movies").aggregate([{ "$ma"#;
        let h = method_head_at(t, t.len()).unwrap();
        assert_eq!((h.method.as_str(), h.coll.as_str()), ("aggregate", "movies"));
    }

    #[test]
    fn selects_the_statement_governing_the_cursor() {
        let text = "db.a.find({})\ndb.b.aggregate([{ \"$ma\" }])";
        let pos = text.find("$ma").unwrap();
        let h = method_head_at(text, pos).unwrap();
        assert_eq!((h.method.as_str(), h.coll.as_str()), ("aggregate", "b"));
    }

    #[test]
    fn returns_none_before_any_method_call_and_for_non_statements() {
        assert_eq!(method_head_at("db.c.", 5), None);
        assert_eq!(method_head_at("not a statement", 5), None);
    }

    #[test]
    fn resolves_through_a_get_sibling_db_chain() {
        let t = r#"db.getSiblingDB("o").getCollection("c").aggregate([{ "$ma"#;
        let h = method_head_at(t, t.len()).unwrap();
        assert_eq!((h.method.as_str(), h.coll.as_str(), h.start), ("aggregate", "c", 0));
    }

    #[test]
    fn offsets_are_chars_not_bytes() {
        let t = "// tìm\ndb.c.find({})";
        let h = method_head_at(t, t.chars().count()).unwrap();
        assert_eq!(t.chars().nth(h.arg_open), Some('('));
        assert_eq!(h.start, 7);
    }
}

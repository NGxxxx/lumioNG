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

/// Top-level statement spans `[from, to)` (char offsets, surrounding whitespace trimmed) of a
/// script. NEW in the Slint app ("Run statement at cursor", no 0.6.0 counterpart): a statement ends
/// at a `;` or a blank line outside brackets, strings and comments — so chained calls spread over
/// several lines stay one statement, and statements without semicolons need a blank line between.
pub fn statement_spans(text: &str) -> Vec<(usize, usize)> {
    let chars: Vec<char> = text.chars().collect();
    let mut spans = Vec::new();
    let mut push = |from: usize, to: usize| {
        let mut a = from;
        let mut b = to;
        while a < b && chars[a].is_whitespace() {
            a += 1;
        }
        while b > a && chars[b - 1].is_whitespace() {
            b -= 1;
        }
        if a < b {
            spans.push((a, b));
        }
    };
    let (mut depth, mut start, mut i) = (0i32, 0usize, 0usize);
    let mut line_has_code = false;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '"' | '\'' | '`' => {
                i += 1;
                while i < chars.len() && chars[i] != c {
                    if chars[i] == '\\' {
                        i += 1;
                    }
                    i += 1;
                }
                line_has_code = true;
            }
            '/' if chars.get(i + 1) == Some(&'/') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                line_has_code = true;
                continue;
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                line_has_code = true;
                i += 2;
                while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                    i += 1;
                }
                i += 1;
            }
            '(' | '[' | '{' => {
                depth += 1;
                line_has_code = true;
            }
            ')' | ']' | '}' => {
                depth = (depth - 1).max(0);
                line_has_code = true;
            }
            ';' if depth == 0 => {
                push(start, i);
                start = i + 1;
                line_has_code = false;
            }
            '\n' => {
                if !line_has_code && depth == 0 {
                    push(start, i);
                    start = i + 1;
                }
                line_has_code = false;
            }
            c if !c.is_whitespace() => line_has_code = true,
            _ => {}
        }
        i += 1;
    }
    push(start, chars.len());
    spans
}

/// The statement around char offset `pos` (see [`statement_spans`]): the one containing it, else
/// the nearest one before it, else the first one after it.
pub fn statement_at(text: &str, pos: usize) -> Option<(usize, usize)> {
    let spans = statement_spans(text);
    spans
        .iter()
        .find(|&&(a, b)| a <= pos && pos <= b)
        .or_else(|| spans.iter().rev().find(|&&(_, b)| b <= pos))
        .or_else(|| spans.first())
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str, marker: &str) -> String {
        let pos = text[..text.find(marker).unwrap()].chars().count();
        let (a, b) = statement_at(text, pos).unwrap();
        text.chars().skip(a).take(b - a).collect()
    }

    #[test]
    fn statement_at_splits_on_semicolons_and_blank_lines_only() {
        let t = "db.a.find({ x: 1 })\n  .sort({ x: -1 });\ndb.b.count()\n\nvar n = db.c.find({\n\n a: \"; x\" })\nprint(n)";
        assert_eq!(at(t, "sort"), "db.a.find({ x: 1 })\n  .sort({ x: -1 })");
        assert_eq!(at(t, "b.count"), "db.b.count()");
        // A blank line inside brackets and a `;` inside a string do not split.
        assert_eq!(at(t, "a: "), "var n = db.c.find({\n\n a: \"; x\" })\nprint(n)");
        assert_eq!(statement_spans(t).len(), 3);
    }

    #[test]
    fn statement_at_falls_back_to_the_previous_statement_then_the_first() {
        let t = "db.a.find()\n\n\n";
        assert_eq!(statement_at(t, t.chars().count()), Some((0, 11)));
        assert_eq!(statement_at("  db.a.find()", 0), Some((2, 13)));
        assert_eq!(statement_at("  \n ", 1), None);
        // Comments never split, offsets are chars.
        let t = "// tìm; x\ndb.c.find() /* ; */";
        assert_eq!(statement_spans(t), vec![(0, t.chars().count())]);
    }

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

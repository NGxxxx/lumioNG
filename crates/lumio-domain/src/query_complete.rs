//! Completion brain for the Query editor: detect the caret context and build the options.
//! Port of `queryComplete.ts`, plus the `toCM` mapping of `QueryTab.svelte` (method and cursor
//! completions become `name(${})` snippets), so a host `CompletionSource` maps results 1:1.
//!
//! Positions are char offsets (see `completion`). Host flow, as in 0.6.0: call [`context_at`];
//! on `None` kind (or an implicit trigger with an empty prefix) offer nothing; when
//! [`needs_fields`] fetch the field names of [`crate::query_statement::method_head_at`]'s
//! collection; then call [`complete_at`].

use std::sync::LazyLock;

use regex::Regex;

use crate::completion::{byte_to_char, char_to_byte, CompletionItem};
use crate::mongo_ops::{
    OpEntry, COLLECTION_METHODS, CURSOR_METHODS, DB_METHODS, EXPR_OPERATORS, PIPELINE_STAGES, QUERY_OPERATORS,
};
use crate::query_statement::method_head_at_byte;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKind {
    Collection,
    Method,
    Cursor,
    Stage,
    Field,
    ExprOp,
    FieldRef,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CtxResult {
    pub kind: CompletionKind,
    /// Start of the token being typed (char offset).
    pub from: usize,
    pub prefix: String,
}

/// Completion result: replace `from..to` (char offsets; `to` is the caret) with an item's `apply`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompleteResult {
    pub from: usize,
    pub to: usize,
    pub kind: CompletionKind,
    pub items: Vec<CompletionItem>,
}

/// Names the caller knows about: the current database's collections and the target collection's
/// field paths (only needed when [`needs_fields`]).
#[derive(Debug, Clone, Copy, Default)]
pub struct Sources<'a> {
    pub collections: &'a [String],
    pub fields: &'a [String],
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' // '.' excluded so `db.` is a boundary
}

/// Byte start of the identifier run immediately before byte `pos`.
fn token_start(text: &str, pos: usize) -> usize {
    let b = text.as_bytes();
    let mut i = pos;
    while i > 0 && is_ident(b[i - 1]) {
        i -= 1;
    }
    i
}

#[derive(Clone, Copy)]
enum Frame {
    Obj { expect_key: bool },
    Arr,
    Paren,
}

#[derive(PartialEq)]
enum Pos {
    Stage,
    Field,
    Value,
    None,
}

/// Walk `[from,to)` tracking string state and a bracket stack, to classify the position at `to`.
fn scan_context(text: &str, from: usize, to: usize, is_aggregate: bool) -> (Pos, bool) {
    let mut stack: Vec<Frame> = Vec::new();
    let (mut in_str, mut quote, mut esc) = (false, 0u8, false);
    for &ch in &text.as_bytes()[from..to] {
        if in_str {
            if esc {
                esc = false;
            } else if ch == b'\\' {
                esc = true;
            } else if ch == quote {
                in_str = false;
            }
            continue;
        }
        match ch {
            b'"' | b'\'' => {
                in_str = true;
                quote = ch;
            }
            b'{' => stack.push(Frame::Obj { expect_key: true }),
            b'[' => stack.push(Frame::Arr),
            b'(' => stack.push(Frame::Paren),
            b'}' | b']' | b')' => {
                stack.pop();
            }
            _ => {
                if let Some(Frame::Obj { expect_key }) = stack.last_mut() {
                    if ch == b':' {
                        *expect_key = false;
                    } else if ch == b',' {
                        *expect_key = true;
                    }
                }
            }
        }
    }
    let pos = match stack.last() {
        Some(Frame::Obj { expect_key: true }) => {
            let below_arr = stack.len() == 2 && matches!(stack[0], Frame::Arr);
            if is_aggregate && below_arr {
                Pos::Stage
            } else {
                Pos::Field
            }
        }
        Some(Frame::Obj { expect_key: false }) => Pos::Value,
        _ => Pos::None,
    };
    (pos, in_str)
}

static AFTER_DB: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?-u:\b)db\.\s*$").expect("regex"));
static IN_GET_COLLECTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"getCollection\(\s*["'][^"']*$"#).expect("regex"));
static AFTER_COLL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:(?-u:\b)db\.\s*[A-Za-z0-9_$.]+|getCollection\(\s*["'][^"']*["']\s*\))\s*\.\s*$"#).expect("regex")
});
static AFTER_CALL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\)\s*\.\s*$").expect("regex"));

/// Byte-offset core of [`context_at`]: (kind, from byte).
fn context_bytes(text: &str, pos: usize) -> (CompletionKind, usize) {
    let from = token_start(text, pos);
    let before = &text[..from];
    if AFTER_DB.is_match(before) || IN_GET_COLLECTION.is_match(before) {
        return (CompletionKind::Collection, from);
    }
    if AFTER_COLL.is_match(before) {
        return (CompletionKind::Method, from);
    }
    let head = method_head_at_byte(text, pos);
    // Cursor method: right after a cursor-returning call's `)`, only find/aggregate (writes don't).
    if AFTER_CALL.is_match(before) && head.as_ref().is_some_and(|h| h.method == "find" || h.method == "aggregate") {
        return (CompletionKind::Cursor, from);
    }
    let Some(head) = head else { return (CompletionKind::None, from) };
    let (scanned, in_string) = scan_context(text, head.arg_open + 1, from.max(head.arg_open + 1), head.method == "aggregate");
    let kind = match scanned {
        Pos::Stage => CompletionKind::Stage,
        Pos::Field => CompletionKind::Field,
        // `$x` inside an open string is a field reference ("$amount"), bare it is an operator.
        Pos::Value if text[from..pos].starts_with('$') => {
            if in_string {
                CompletionKind::FieldRef
            } else {
                CompletionKind::ExprOp
            }
        }
        _ => CompletionKind::None,
    };
    (kind, from)
}

/// Classify the caret at char offset `pos`.
pub fn context_at(text: &str, pos: usize) -> CtxResult {
    let pb = char_to_byte(text, pos);
    let (kind, from) = context_bytes(text, pb);
    CtxResult { kind, from: byte_to_char(text, from), prefix: text[from..pb].to_string() }
}

pub fn needs_fields(kind: CompletionKind) -> bool {
    matches!(kind, CompletionKind::Field | CompletionKind::FieldRef)
}

fn ops(xs: &[OpEntry]) -> impl Iterator<Item = CompletionItem> + '_ {
    xs.iter().map(CompletionItem::from_op)
}

/// Options for the caret at char offset `pos`, filtered by the typed prefix (case-insensitive,
/// source order kept); `None` when the context offers nothing or nothing matches.
pub fn complete_at(text: &str, pos: usize, sources: Sources<'_>) -> Option<CompleteResult> {
    let pb = char_to_byte(text, pos);
    let (kind, from) = context_bytes(text, pb);
    let names = |xs: &[String], pre: &str| xs.iter().map(|s| CompletionItem::plain(format!("{pre}{s}"), None)).collect::<Vec<_>>();
    let pool: Vec<CompletionItem> = match kind {
        CompletionKind::None => return None,
        CompletionKind::Collection => {
            let mut v = names(sources.collections, "");
            // db-level methods only right after `db.`, not inside getCollection("….
            if AFTER_DB.is_match(&text[..from]) {
                v.extend(ops(DB_METHODS));
            }
            v
        }
        CompletionKind::Method => COLLECTION_METHODS.iter().map(|o| CompletionItem::method(o.label, o.detail)).collect(),
        CompletionKind::Cursor => CURSOR_METHODS.iter().map(|o| CompletionItem::method(o.label, o.detail)).collect(),
        CompletionKind::Stage => ops(PIPELINE_STAGES).collect(),
        CompletionKind::ExprOp => ops(EXPR_OPERATORS).collect(),
        CompletionKind::FieldRef => names(sources.fields, "$"),
        CompletionKind::Field => {
            let mut v = names(sources.fields, "");
            v.extend(ops(QUERY_OPERATORS));
            v
        }
    };
    let p = text[from..pb].to_lowercase();
    let items: Vec<_> = pool.into_iter().filter(|it| it.label.to_lowercase().starts_with(&p)).collect();
    (!items.is_empty()).then(|| CompleteResult { from: byte_to_char(text, from), to: pos.min(text.chars().count()), kind, items })
}

#[cfg(test)]
mod tests {
    use super::*;
    use CompletionKind as K;

    /// Text + caret (char offset) from a string with one `|` marker.
    fn at(s: &str) -> (String, usize) {
        let b = s.find('|').unwrap();
        (format!("{}{}", &s[..b], &s[b + 1..]), s[..b].chars().count())
    }
    fn kind(s: &str) -> CompletionKind {
        let (t, p) = at(s);
        context_at(&t, p).kind
    }
    fn strs(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }
    fn complete(s: &str, collections: &[&str], fields: &[&str]) -> Option<CompleteResult> {
        let (t, p) = at(s);
        let (c, f) = (strs(collections), strs(fields));
        complete_at(&t, p, Sources { collections: &c, fields: &f })
    }
    fn labels(r: &CompleteResult) -> Vec<&str> {
        r.items.iter().map(|i| i.label.as_str()).collect()
    }

    // contextAt
    #[test]
    fn detects_collection_after_db() {
        let (t, p) = at("db.or|");
        let c = context_at(&t, p);
        assert_eq!((c.kind, c.prefix.as_str()), (K::Collection, "or"));
        assert_eq!(&t[c.from..p], "or");
    }
    #[test]
    fn detects_collection_inside_get_collection() {
        let (t, p) = at(r#"db.getCollection("mov|").aggregate([])"#);
        let c = context_at(&t, p);
        assert_eq!((c.kind, c.prefix.as_str()), (K::Collection, "mov"));
    }
    #[test]
    fn detects_a_stage_at_the_first_key_of_a_pipeline_object() {
        let (t, p) = at(r#"db.c.aggregate([{ "$ma|" }])"#);
        let c = context_at(&t, p);
        assert_eq!((c.kind, c.prefix.as_str()), (K::Stage, "$ma"));
    }
    #[test]
    fn detects_a_field_inside_a_match_condition_object() {
        assert_eq!(kind(r#"db.c.aggregate([{ "$match": { "ye|" } }])"#), K::Field);
    }
    #[test]
    fn treats_a_nested_object_key_as_a_field() {
        assert_eq!(kind(r#"db.c.aggregate([{ "$group": { "_id": "$x", "t": { "$su|" } } }])"#), K::Field);
    }
    #[test]
    fn detects_an_expression_operator_in_a_bare_value_position() {
        assert_eq!(kind(r#"db.c.aggregate([{ "$group": { "_id": $su| } }])"#), K::ExprOp);
    }
    #[test]
    fn offers_method_completion_inside_the_method_name() {
        assert_eq!(kind("db.c.aggreg|ate([])"), K::Method);
    }
    #[test]
    fn ignores_braces_inside_strings() {
        assert_eq!(kind(r#"db.c.aggregate([{ "$match": { "label": "a{b}c", "ye|" } }])"#), K::Field);
    }

    // needsFields
    #[test]
    fn needs_fields_is_true_for_field_and_field_ref() {
        assert!(needs_fields(K::Field) && needs_fields(K::FieldRef));
        for k in [K::Stage, K::Collection, K::Method, K::None, K::ExprOp] {
            assert!(!needs_fields(k));
        }
    }

    // completeAt
    #[test]
    fn suggests_matching_collections() {
        let (_, p) = at("db.or|");
        let r = complete("db.or|", &["orders", "order_items", "users"], &[]).unwrap();
        assert_eq!(labels(&r), ["orders", "order_items"]);
        assert_eq!((r.from, r.to), (p - 2, p));
    }
    #[test]
    fn suggests_matching_pipeline_stages() {
        let r = complete(r#"db.c.aggregate([{ "$ma|" }])"#, &[], &[]).unwrap();
        assert!(labels(&r).contains(&"$match"));
        assert!(labels(&r).iter().all(|l| l.starts_with("$ma")));
    }
    #[test]
    fn merges_fields_and_query_operators_disambiguated_by_prefix() {
        let fields = ["year", "yellow", "name"];
        let rp = complete(r#"db.c.aggregate([{ "$match": { "ye|" } }])"#, &[], &fields).unwrap();
        assert_eq!(labels(&rp), ["year", "yellow"]);
        let rd = complete(r#"db.c.aggregate([{ "$match": { "$o|" } }])"#, &[], &fields).unwrap();
        assert!(labels(&rd).contains(&"$or"));
        assert!(labels(&rd).iter().all(|l| l.starts_with("$o")));
    }
    #[test]
    fn suggests_expression_operators_in_a_bare_value_position() {
        let r = complete(r#"db.c.aggregate([{ "$group": { "_id": $su| } }])"#, &[], &["name"]).unwrap();
        assert_eq!(r.kind, K::ExprOp);
        assert!(labels(&r).contains(&"$sum"));
        assert!(labels(&r).iter().all(|l| l.starts_with('$')));
    }
    #[test]
    fn returns_none_when_nothing_matches_the_prefix() {
        assert_eq!(complete(r#"db.c.aggregate([{ "$zzz|" }])"#, &[], &[]), None);
    }
    #[test]
    fn suggests_methods_inside_a_method_name() {
        let r = complete("db.c.aggreg|ate([])", &[], &[]).unwrap();
        assert_eq!(r.kind, K::Method);
        assert!(labels(&r).contains(&"aggregate"));
    }
    #[test]
    fn tolerates_an_unparseable_statement() {
        assert_eq!(complete("not a statement |", &[], &[]), None);
    }

    // method + generalized contexts
    #[test]
    fn detects_method_context_after_db_coll() {
        let (t, p) = at("db.users.fi|");
        let c = context_at(&t, p);
        assert_eq!((c.kind, c.prefix.as_str()), (K::Method, "fi"));
    }
    #[test]
    fn detects_method_context_after_get_collection() {
        assert_eq!(kind(r#"db.getCollection("users").up|"#), K::Method);
    }
    #[test]
    fn offers_get_collection_alongside_collections_after_db() {
        let r = complete("db.|", &["users", "orders"], &[]).unwrap();
        assert_eq!(r.kind, K::Collection);
        for l in ["users", "orders", "getCollection"] {
            assert!(labels(&r).contains(&l));
        }
    }
    #[test]
    fn does_not_offer_get_collection_inside_get_collection() {
        let r = complete(r#"db.getCollection("us|")"#, &["users"], &[]).unwrap();
        assert!(!labels(&r).contains(&"getCollection"));
    }
    #[test]
    fn suggests_methods_after_db_coll() {
        let r = complete("db.c.de|", &[], &[]).unwrap();
        assert_eq!(r.kind, K::Method);
        assert!(labels(&r).contains(&"deleteOne") && labels(&r).contains(&"deleteMany"));
    }
    #[test]
    fn treats_a_find_filter_key_as_a_field() {
        assert_eq!(kind(r#"db.c.find({ "ye|" })"#), K::Field);
    }
    #[test]
    fn treats_a_count_documents_filter_key_as_a_field() {
        assert_eq!(kind(r#"db.c.countDocuments({ "ye|" })"#), K::Field);
    }
    #[test]
    fn treats_a_projection_key_as_a_field() {
        assert_eq!(kind(r#"db.c.find({}, { "ye|" })"#), K::Field);
    }
    #[test]
    fn treats_a_sort_key_as_a_field() {
        assert_eq!(kind(r#"db.c.find({}).sort({ "ye|" })"#), K::Field);
    }
    #[test]
    fn treats_an_update_set_key_as_a_field() {
        assert_eq!(kind(r#"db.c.updateOne({}, { "$set": { "ye|" } })"#), K::Field);
    }
    #[test]
    fn still_detects_a_stage_only_inside_the_pipeline_array() {
        assert_eq!(kind(r#"db.c.aggregate([{ "$ma|" }])"#), K::Stage);
    }

    // cursor methods
    #[test]
    fn detects_cursor_context_right_after_find() {
        assert_eq!(kind("db.c.find().|"), K::Cursor);
    }
    #[test]
    fn detects_cursor_context_after_a_non_empty_find() {
        let (t, p) = at(r#"db.c.find({ "a": 1 }).so|"#);
        let c = context_at(&t, p);
        assert_eq!((c.kind, c.prefix.as_str()), (K::Cursor, "so"));
    }
    #[test]
    fn detects_cursor_context_after_aggregate() {
        assert_eq!(kind("db.c.aggregate([]).|"), K::Cursor);
    }
    #[test]
    fn detects_cursor_context_after_a_chained_cursor_method() {
        assert_eq!(kind("db.c.find().sort({}).|"), K::Cursor);
    }
    #[test]
    fn does_not_offer_cursor_methods_after_a_write_call() {
        assert_ne!(kind("db.c.insertOne({}).|"), K::Cursor);
    }
    #[test]
    fn suggests_cursor_methods_filtered_by_prefix() {
        let r = complete("db.c.find().s|", &[], &[]).unwrap();
        assert_eq!(r.kind, K::Cursor);
        assert!(labels(&r).contains(&"sort") && labels(&r).contains(&"skip"));
        assert!(labels(&r).iter().all(|l| l.starts_with('s')));
    }

    // db-level methods
    #[test]
    fn offers_db_methods_alongside_collections_after_db() {
        let r = complete("db.run|", &["runners"], &[]).unwrap();
        assert_eq!(r.kind, K::Collection);
        assert!(labels(&r).contains(&"runCommand") && labels(&r).contains(&"runners"));
    }
    #[test]
    fn does_not_offer_db_methods_inside_get_collection() {
        let r = complete(r#"db.getCollection("ru|")"#, &["runners"], &[]).unwrap();
        assert!(!labels(&r).contains(&"runCommand"));
    }

    // multi-statement documents
    #[test]
    fn classifies_the_statement_the_cursor_is_in() {
        assert_eq!(kind("db.a.find({})\ndb.b.aggregate([{ \"$ma|\" }])"), K::Stage);
    }
    #[test]
    fn a_find_filter_in_the_second_statement_is_a_field() {
        assert_eq!(kind("db.a.aggregate([{}])\ndb.b.find({ \"ye|\" })"), K::Field);
    }

    // field references inside value strings
    #[test]
    fn classifies_a_dollar_string_in_a_value_position_as_field_ref() {
        let (t, p) = at(r#"db.c.aggregate([{ "$group": { "_id": "$st|" } }])"#);
        let c = context_at(&t, p);
        assert_eq!((c.kind, c.prefix.as_str()), (K::FieldRef, "$st"));
    }
    #[test]
    fn suggests_field_names_prefixed_with_dollar_for_a_field_ref() {
        let r = complete(r#"db.c.aggregate([{ "$group": { "n": { "$sum": "$am|" } } }])"#, &[], &["amount", "amends", "name"])
            .unwrap();
        assert_eq!(r.kind, K::FieldRef);
        assert_eq!(labels(&r), ["$amount", "$amends"]);
    }
    #[test]
    fn a_non_dollar_string_value_is_not_completable() {
        assert_eq!(kind(r#"db.c.find({ "status": "ac|" })"#), K::None);
    }

    // Rust-only: the toCM mapping and char offsets.
    #[test]
    fn method_and_cursor_items_are_snippets_others_plain() {
        let m = complete("db.c.fi|", &[], &[]).unwrap();
        assert_eq!(m.items[0].apply, "find(${})");
        assert!(m.items[0].snippet);
        let s = complete(r#"db.c.aggregate([{ "$ma|" }])"#, &[], &[]).unwrap();
        assert!(!s.items[0].snippet);
        assert_eq!(s.items[0].apply, s.items[0].label);
    }
    #[test]
    fn ranges_are_char_offsets_with_non_ascii_text() {
        let r = complete("// tìm\ndb.or|", &["orders"], &[]).unwrap();
        assert_eq!((r.from, r.to), (10, 12));
    }
}

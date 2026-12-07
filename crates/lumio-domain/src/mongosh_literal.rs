//! Parses a bounded subset of mongosh literal syntax — JS object/array literals with unquoted or
//! quoted keys, single/double-quoted strings, `/regex/flags`, and a whitelist of BSON constructor
//! calls — into Canonical Extended JSON values (the shapes `extjson::describe_value` recognizes).
//! Anything outside the subset (variables, arbitrary calls, control flow) fails, and callers fall
//! back to script-only editing rather than guessing. Port of `mongoshLiteral.ts`.
//!
//! Offsets (`start`, `end`) are BYTE offsets into `text`, so callers can slice `&text[end..]`.
//! `ISODate()` without an argument means "now": the caller passes `now_ms` (keeps this pure).

use base64::Engine;
use serde_json::{json, Map, Value};

use crate::js::is_js_whitespace;
use crate::js_compat::{js_num_str, js_number_value, js_to_number, parse_iso_ms};

/// A parsed value and the byte offset right after the last character consumed.
#[derive(Debug, Clone, PartialEq)]
pub struct LiteralParse {
    pub value: Value,
    pub end: usize,
}

const CONSTRUCTORS: &[&str] =
    &["ObjectId", "ISODate", "NumberLong", "NumberDecimal", "NumberInt", "Timestamp", "MinKey", "MaxKey", "UUID", "BinData"];

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || c == '$'
}
fn is_ident_part(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$'
}

/// An argument / literal value. Numbers stay `f64` until placed in JSON (JS has one number type).
#[derive(Debug, Clone)]
enum Lit {
    Num(f64),
    Str(String),
    Other(Value),
}

impl Lit {
    fn into_value(self) -> Value {
        match self {
            Lit::Num(n) => js_number_value(n),
            Lit::Str(s) => Value::String(s),
            Lit::Other(v) => v,
        }
    }
}

struct Cursor<'a> {
    text: &'a str,
    pos: usize,
    now_ms: i64,
}

impl Cursor<'_> {
    fn peek(&self) -> Option<char> {
        self.text.get(self.pos..).and_then(|s| s.chars().next())
    }
    fn is(&self, c: char) -> bool {
        self.peek() == Some(c)
    }
    fn bump(&mut self) {
        if let Some(c) = self.peek() {
            self.pos += c.len_utf8();
        }
    }
    fn skip_ws(&mut self) {
        while self.peek().is_some_and(is_js_whitespace) {
            self.bump();
        }
    }
    fn digits(&mut self) {
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.bump();
        }
    }
}

fn hex4(s: &str) -> Option<u32> {
    (s.len() == 4 && s.bytes().all(|b| b.is_ascii_hexdigit())).then(|| u32::from_str_radix(s, 16).ok()).flatten()
}

fn parse_string_literal(c: &mut Cursor) -> Option<String> {
    let quote = c.peek().filter(|&q| q == '"' || q == '\'')?;
    c.bump();
    let mut out = String::new();
    // A pending high surrogate from `\uD8xx`, joined with a following `\uDCxx`.
    let mut high: Option<u32> = None;
    while let Some(ch) = c.peek().filter(|&ch| ch != quote) {
        if ch == '\\' {
            c.bump();
            let esc = c.peek();
            let simple = match esc {
                Some(e @ ('"' | '\'' | '\\' | '/')) => Some(e),
                Some('n') => Some('\n'),
                Some('t') => Some('\t'),
                Some('r') => Some('\r'),
                Some('b') => Some('\u{8}'),
                Some('f') => Some('\u{c}'),
                _ => None,
            };
            if let Some(s) = simple {
                flush_high(&mut out, &mut high);
                out.push(s);
                c.bump();
            } else if esc == Some('u') {
                let code = hex4(c.text.get(c.pos + 1..c.pos + 5)?)?;
                c.pos += 5;
                match (high.take(), code) {
                    (Some(h), 0xDC00..=0xDFFF) => {
                        out.push(char::from_u32(0x10000 + ((h - 0xD800) << 10) + (code - 0xDC00)).unwrap_or('\u{FFFD}'))
                    }
                    (prev, _) => {
                        if prev.is_some() {
                            out.push('\u{FFFD}');
                        }
                        if (0xD800..=0xDBFF).contains(&code) {
                            high = Some(code);
                        } else {
                            out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                        }
                    }
                }
            } else {
                return None;
            }
        } else {
            flush_high(&mut out, &mut high);
            out.push(ch);
            c.bump();
        }
    }
    flush_high(&mut out, &mut high);
    if !c.is(quote) {
        return None;
    }
    c.bump();
    Some(out)
}

/// A lone surrogate cannot live in a Rust string (JS keeps it): it becomes U+FFFD.
fn flush_high(out: &mut String, high: &mut Option<u32>) {
    if high.take().is_some() {
        out.push('\u{FFFD}');
    }
}

fn parse_number_literal(c: &mut Cursor) -> Option<f64> {
    let start = c.pos;
    if c.is('-') {
        c.bump();
    }
    if !c.peek().is_some_and(|ch| ch.is_ascii_digit()) {
        c.pos = start;
        return None;
    }
    c.digits();
    if c.is('.') {
        c.bump();
        c.digits();
    }
    if c.is('e') || c.is('E') {
        c.bump();
        if c.is('+') || c.is('-') {
            c.bump();
        }
        c.digits();
    }
    let n = js_to_number(&c.text[start..c.pos]);
    (!n.is_nan()).then_some(n)
}

fn parse_identifier<'a>(c: &mut Cursor<'a>) -> Option<&'a str> {
    if !c.peek().is_some_and(is_ident_start) {
        return None;
    }
    let start = c.pos;
    c.bump();
    while c.peek().is_some_and(is_ident_part) {
        c.bump();
    }
    Some(&c.text[start..c.pos])
}

/// Comma-separated arguments up to (not including) the closing `)`.
fn parse_arg_list(c: &mut Cursor) -> Option<Vec<Lit>> {
    let mut args = Vec::new();
    c.skip_ws();
    if c.is(')') {
        return Some(args);
    }
    loop {
        args.push(parse_value(c)?);
        c.skip_ws();
        if c.is(',') {
            c.bump();
            c.skip_ws();
            continue;
        }
        break;
    }
    Some(args)
}

fn num_or_str(arg: Option<&Lit>) -> Option<String> {
    match arg {
        Some(Lit::Str(s)) => Some(s.clone()),
        Some(Lit::Num(n)) => Some(js_num_str(*n)),
        _ => None,
    }
}

fn hex_to_base64(hex: &str) -> String {
    let bytes: Vec<u8> = (0..hex.len()).step_by(2).filter_map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok()).collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn parse_constructor_call(c: &mut Cursor, name: &str) -> Option<Value> {
    c.bump(); // "("
    let args = parse_arg_list(c)?;
    c.skip_ws();
    if !c.is(')') {
        return None;
    }
    c.bump(); // ")"
    let arg = args.first();
    let n = args.len();
    match name {
        "ObjectId" => match arg {
            Some(Lit::Str(s)) if n == 1 && s.len() == 24 && s.bytes().all(|b| b.is_ascii_hexdigit()) => {
                Some(json!({ "$oid": s }))
            }
            _ => None,
        },
        "ISODate" => {
            let ms = match arg {
                _ if n > 1 => return None,
                None => c.now_ms,
                Some(Lit::Str(s)) => parse_iso_ms(s)? as i64,
                Some(_) => return None,
            };
            Some(json!({ "$date": { "$numberLong": ms.to_string() } }))
        }
        "NumberLong" if n == 1 => num_or_str(arg).map(|s| json!({ "$numberLong": s })),
        "NumberDecimal" if n == 1 => num_or_str(arg).map(|s| json!({ "$numberDecimal": s })),
        "NumberInt" if n == 1 => {
            let v = match arg {
                Some(Lit::Num(x)) => *x,
                Some(Lit::Str(s)) => js_to_number(s),
                _ => return None,
            }
            .trunc();
            (!v.is_nan()).then(|| json!({ "$numberInt": js_num_str(v) }))
        }
        "Timestamp" => {
            // mirrors prelude.js's Timestamp(t, i): both args default to 0 when omitted.
            if n > 2 {
                return None;
            }
            let num = |a: Option<&Lit>| match a {
                None => Some(Value::from(0)),
                Some(Lit::Num(x)) => Some(js_number_value(*x)),
                _ => None,
            };
            Some(json!({ "$timestamp": { "t": num(args.first())?, "i": num(args.get(1))? } }))
        }
        "MinKey" => (n == 0).then(|| json!({ "$minKey": 1 })),
        "MaxKey" => (n == 0).then(|| json!({ "$maxKey": 1 })),
        "UUID" => match arg {
            Some(Lit::Str(s)) if n == 1 => {
                let clean = s.replace('-', "").to_lowercase();
                (clean.len() == 32 && clean.bytes().all(|b| b.is_ascii_hexdigit()))
                    .then(|| json!({ "$binary": { "base64": hex_to_base64(&clean), "subType": "04" } }))
            }
            _ => None,
        },
        "BinData" => match (args.first(), args.get(1)) {
            (Some(Lit::Num(sub)), Some(Lit::Str(b64))) if n == 2 => {
                let sub = sub.trunc();
                (0.0..=255.0)
                    .contains(&sub)
                    .then(|| json!({ "$binary": { "base64": b64, "subType": format!("{:02x}", sub as u8) } }))
            }
            _ => None,
        },
        _ => None,
    }
}

fn parse_object(c: &mut Cursor) -> Option<Map<String, Value>> {
    c.bump(); // "{"
    let mut out = Map::new();
    c.skip_ws();
    if c.is('}') {
        c.bump();
        return Some(out);
    }
    loop {
        c.skip_ws();
        let key =
            if c.is('"') || c.is('\'') { parse_string_literal(c)? } else { parse_identifier(c)?.to_string() };
        c.skip_ws();
        if !c.is(':') {
            return None;
        }
        c.bump();
        c.skip_ws();
        let v = parse_value(c)?;
        out.insert(key, v.into_value());
        c.skip_ws();
        if c.is(',') {
            c.bump();
            c.skip_ws();
            if c.is('}') {
                c.bump();
                return Some(out);
            }
            continue;
        }
        if c.is('}') {
            c.bump();
            return Some(out);
        }
        return None;
    }
}

fn parse_array(c: &mut Cursor) -> Option<Vec<Value>> {
    c.bump(); // "["
    let mut out = Vec::new();
    c.skip_ws();
    if c.is(']') {
        c.bump();
        return Some(out);
    }
    loop {
        c.skip_ws();
        out.push(parse_value(c)?.into_value());
        c.skip_ws();
        if c.is(',') {
            c.bump();
            c.skip_ws();
            if c.is(']') {
                c.bump();
                return Some(out);
            }
            continue;
        }
        if c.is(']') {
            c.bump();
            return Some(out);
        }
        return None;
    }
}

/// `/pattern/flags` → `$regularExpression`. `/` inside an unescaped character class doesn't end
/// the literal; a raw newline before the closing `/` means it wasn't a regex literal.
fn parse_regex_literal(c: &mut Cursor) -> Option<Value> {
    let start = c.pos;
    c.bump(); // "/"
    let mut pattern = String::new();
    let mut in_class = false;
    while let Some(ch) = c.peek() {
        if ch == '\n' {
            c.pos = start;
            return None;
        }
        if ch == '\\' {
            pattern.push(ch);
            c.bump();
            match c.peek() {
                None => break,
                Some(n) => {
                    pattern.push(n);
                    c.bump();
                }
            }
            continue;
        }
        if ch == '[' {
            in_class = true;
        } else if ch == ']' {
            in_class = false;
        } else if ch == '/' && !in_class {
            break;
        }
        pattern.push(ch);
        c.bump();
    }
    if !c.is('/') {
        c.pos = start;
        return None;
    }
    c.bump();
    let flags_start = c.pos;
    while c.peek().is_some_and(|ch| ch.is_ascii_alphabetic()) {
        c.bump();
    }
    let flags = &c.text[flags_start..c.pos];
    Some(json!({ "$regularExpression": { "pattern": pattern, "options": flags } }))
}

fn parse_value(c: &mut Cursor) -> Option<Lit> {
    c.skip_ws();
    let ch = c.peek()?;
    match ch {
        '{' => return parse_object(c).map(|m| Lit::Other(Value::Object(m))),
        '[' => return parse_array(c).map(|a| Lit::Other(Value::Array(a))),
        '"' | '\'' => return parse_string_literal(c).map(Lit::Str),
        '/' => return parse_regex_literal(c).map(Lit::Other),
        '-' | '0'..='9' => return parse_number_literal(c).map(Lit::Num),
        _ => {}
    }
    let rest = &c.text[c.pos..];
    for (kw, v) in [("true", Value::Bool(true)), ("false", Value::Bool(false)), ("null", Value::Null)] {
        if rest.starts_with(kw) && !rest[kw.len()..].chars().next().is_some_and(is_ident_part) {
            c.pos += kw.len();
            return Some(Lit::Other(v));
        }
    }
    let ident = parse_identifier(c)?;
    c.skip_ws();
    if c.is('(') && CONSTRUCTORS.contains(&ident) {
        return parse_constructor_call(c, ident).map(Lit::Other);
    }
    None // bare identifier (a variable reference) — not a literal
}

/// Parses one literal value starting at byte `start`; `None` for anything outside the subset.
pub fn parse_mongosh_value(text: &str, start: usize, now_ms: i64) -> Option<LiteralParse> {
    let mut c = Cursor { text, pos: start, now_ms };
    let value = parse_value(&mut c)?.into_value();
    Some(LiteralParse { value, end: c.pos })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(s: &str) -> Value {
        parse_mongosh_value(s, 0, 0).expect("parses").value
    }
    fn fails(s: &str) -> bool {
        parse_mongosh_value(s, 0, 0).is_none()
    }

    #[test]
    fn parses_a_plain_object_with_quoted_keys() {
        assert_eq!(ok(r#"{ "status": "shipped" }"#), json!({"status": "shipped"}));
    }
    #[test]
    fn parses_unquoted_keys_single_quotes_nested_objects_and_arrays() {
        assert_eq!(
            ok("{ _id: '$region', total: { $sum: '$amount' }, tags: ['a', 'b'] }"),
            json!({"_id": "$region", "total": {"$sum": "$amount"}, "tags": ["a", "b"]})
        );
    }
    #[test]
    fn parses_numbers_booleans_and_null() {
        assert_eq!(
            ok("{ n: -1.5e2, ok: true, bad: false, missing: null }"),
            json!({"n": -150, "ok": true, "bad": false, "missing": null})
        );
    }
    #[test]
    fn parses_object_id() {
        assert_eq!(ok(r#"ObjectId("507f191e810c19729de860ea")"#), json!({"$oid": "507f191e810c19729de860ea"}));
    }
    #[test]
    fn rejects_a_malformed_object_id() {
        assert!(fails(r#"ObjectId("not-hex")"#));
    }
    #[test]
    fn parses_iso_date() {
        assert_eq!(ok(r#"ISODate("2024-01-01T00:00:00.000Z")"#), json!({"$date": {"$numberLong": "1704067200000"}}));
    }
    #[test]
    fn parses_number_long_decimal_int() {
        assert_eq!(ok(r#"NumberLong("123")"#), json!({"$numberLong": "123"}));
        assert_eq!(ok(r#"NumberDecimal("1.50")"#), json!({"$numberDecimal": "1.50"}));
        assert_eq!(ok("NumberInt(5)"), json!({"$numberInt": "5"}));
    }
    #[test]
    fn parses_timestamp() {
        assert_eq!(ok("Timestamp(1690000000, 3)"), json!({"$timestamp": {"t": 1690000000, "i": 3}}));
    }
    #[test]
    fn parses_timestamp_with_omitted_args_defaulting_to_0() {
        assert_eq!(ok("Timestamp()"), json!({"$timestamp": {"t": 0, "i": 0}}));
    }
    #[test]
    fn parses_min_key_max_key() {
        assert_eq!(ok("MinKey()"), json!({"$minKey": 1}));
        assert_eq!(ok("MaxKey()"), json!({"$maxKey": 1}));
    }
    #[test]
    fn rejects_min_key_max_key_with_arguments() {
        assert!(fails("MinKey(1)") && fails("MaxKey(1)"));
    }
    #[test]
    fn parses_uuid_into_binary_subtype_04() {
        // Buffer.from("d1b7e4b28c1a4e2a9f3d1a2b3c4d5e6f", "hex").toString("base64")
        assert_eq!(
            ok(r#"UUID("d1b7e4b2-8c1a-4e2a-9f3d-1a2b3c4d5e6f")"#),
            json!({"$binary": {"base64": "0bfksowaTiqfPRorPE1ebw==", "subType": "04"}})
        );
    }
    #[test]
    fn accepts_a_uuid_without_dashes_and_rejects_a_malformed_one() {
        assert!(!fails(r#"UUID("d1b7e4b28c1a4e2a9f3d1a2b3c4d5e6f")"#));
        assert!(fails(r#"UUID("not-a-uuid")"#));
    }
    #[test]
    fn parses_bin_data_hex_padding_the_subtype() {
        assert_eq!(ok(r#"BinData(0, "AQIDBA==")"#), json!({"$binary": {"base64": "AQIDBA==", "subType": "00"}}));
        assert_eq!(ok(r#"BinData(128, "AQIDBA==")"#)["$binary"]["subType"], "80");
    }
    #[test]
    fn parses_a_bare_regex_literal() {
        assert_eq!(ok("/^abc$/i"), json!({"$regularExpression": {"pattern": "^abc$", "options": "i"}}));
    }
    #[test]
    fn parses_a_regex_with_no_flags_and_an_escaped_slash() {
        assert_eq!(ok(r"/a\/b/"), json!({"$regularExpression": {"pattern": r"a\/b", "options": ""}}));
    }
    #[test]
    fn slash_inside_a_character_class_does_not_end_the_regex() {
        assert_eq!(ok("/[/]/g"), json!({"$regularExpression": {"pattern": "[/]", "options": "g"}}));
    }
    #[test]
    fn parses_a_regex_as_a_nested_field_value() {
        assert_eq!(ok("{ name: /^a/i }"), json!({"name": {"$regularExpression": {"pattern": "^a", "options": "i"}}}));
    }
    #[test]
    fn fails_on_an_unterminated_regex() {
        assert!(fails("/abc\ndef/"));
    }
    #[test]
    fn fails_on_a_bare_identifier() {
        assert!(fails("cutoff"));
    }
    #[test]
    fn fails_on_an_unwhitelisted_function_call() {
        assert!(fails(r#"someFunction("x")"#));
    }
    #[test]
    fn reports_end_right_after_the_value() {
        let text = "[1, 2] , more";
        let r = parse_mongosh_value(text, 0, 0).unwrap();
        assert_eq!(&text[r.end..], " , more");
    }

    // Rust-only
    #[test]
    fn iso_date_without_argument_uses_the_given_now() {
        assert_eq!(parse_mongosh_value("ISODate()", 0, 42).unwrap().value, json!({"$date": {"$numberLong": "42"}}));
    }
    #[test]
    fn unicode_escapes_join_surrogate_pairs() {
        assert_eq!(ok(r#""A😀""#), json!("A😀"));
    }
    #[test]
    fn starts_at_a_byte_offset() {
        let t = "xé [1]";
        let r = parse_mongosh_value(t, 4, 0).unwrap();
        assert_eq!((r.value, r.end), (json!([1]), t.len()));
    }
}

//! Filter chip codec. Port of `filterChips.ts`. Values are carried as their ORIGINAL JSON text
//! (never re-serialized), so big ints, `1.0` and ExtJSON wrappers survive byte-for-byte.
//!
//! - `filter_from_chips` output: `{"a": 1, "b": {"$ne": 2}}`; chip order = key order; no chips → `{}`.
//!   Chips sharing a field go into one top-level `$and` (at the field's first position);
//!   `chips_from_filter` reads that `$and` back.
//! - `ElemMatch` emits `"field": v` (parses back as `Eq`); `Before`/`After` parse back as `Lt`/`Gt`;
//!   `LastDays` as `Gte`; `Today` as `Between` with `upper_exclusive`.
//! - `Contains`/`StartsWith` values[0] is the JSON string of the literal text.
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::chip_text::{value_text_for, NUMBER_RE};
use crate::field_info::ChipValueType;
use crate::js::trim;
use crate::js_compat::{iso_from_ms, js_string, js_to_number, stringify};
use crate::local_time::{local_civil, local_fields, local_to_utc, utc_to_local, LocalCivil, OffsetFn};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChipOp {
    Eq,
    Ne,
    Contains,
    StartsWith,
    In,
    Exists,
    NotExists,
    Gt,
    Gte,
    Lt,
    Lte,
    Between,
    LastDays,
    Before,
    After,
    Today,
    ElemMatch,
    Size,
    IsTrue,
    IsFalse,
}

impl ChipOp {
    /// Legacy TS id (message keys, persisted state).
    pub fn as_str(self) -> &'static str {
        match self {
            ChipOp::Eq => "eq",
            ChipOp::Ne => "ne",
            ChipOp::Contains => "contains",
            ChipOp::StartsWith => "startsWith",
            ChipOp::In => "in",
            ChipOp::Exists => "exists",
            ChipOp::NotExists => "notExists",
            ChipOp::Gt => "gt",
            ChipOp::Gte => "gte",
            ChipOp::Lt => "lt",
            ChipOp::Lte => "lte",
            ChipOp::Between => "between",
            ChipOp::LastDays => "lastDays",
            ChipOp::Before => "before",
            ChipOp::After => "after",
            ChipOp::Today => "today",
            ChipOp::ElemMatch => "elemMatch",
            ChipOp::Size => "size",
            ChipOp::IsTrue => "isTrue",
            ChipOp::IsFalse => "isFalse",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chip {
    pub field: String,
    pub op: ChipOp,
    /// Original JSON text of each value.
    pub values: Vec<String>,
    /// `Between` only: the end was written as `$lt` (never rewritten to `$lte`).
    pub upper_exclusive: bool,
}

impl Chip {
    pub fn new(field: impl Into<String>, op: ChipOp, values: Vec<String>) -> Self {
        Chip { field: field.into(), op, values, upper_exclusive: false }
    }
}

// ---------- scanner over JSON text (already validated) ----------
// Byte offsets: every structural character is ASCII, so slicing never splits a character.

fn skip_ws(t: &[u8], mut i: usize) -> usize {
    while i < t.len() && t[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

fn scan_value(t: &[u8], i: usize) -> usize {
    match t.get(i) {
        Some(b'"') => scan_string(t, i),
        Some(b'{') => scan_container(t, i, b'}'),
        Some(b'[') => scan_container(t, i, b']'),
        _ => {
            let mut j = i;
            while j < t.len() && !(t[j].is_ascii_whitespace() || matches!(t[j], b',' | b'}' | b']')) {
                j += 1;
            }
            j
        }
    }
}

fn scan_string(t: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    while j < t.len() {
        match t[j] {
            b'\\' => j += 2,
            b'"' => return j + 1,
            _ => j += 1,
        }
    }
    j
}

fn scan_container(t: &[u8], i: usize, close: u8) -> usize {
    let mut j = skip_ws(t, i + 1);
    if t.get(j) == Some(&close) {
        return j + 1;
    }
    loop {
        if close == b'}' {
            j = scan_string(t, j);
            j = skip_ws(t, j) + 1;
            j = skip_ws(t, j);
        }
        j = scan_value(t, j);
        j = skip_ws(t, j);
        if t.get(j) == Some(&b',') {
            j = skip_ws(t, j + 1);
        } else {
            return j + 1;
        }
    }
}

/// Members of the object starting at `i`, with raw value text.
fn object_entries(t: &str, i: usize) -> Vec<(String, &str)> {
    let b = t.as_bytes();
    let mut out = Vec::new();
    let mut j = skip_ws(b, i + 1);
    while j < b.len() && b[j] != b'}' {
        let k_end = scan_string(b, j);
        let key = serde_json::from_str::<String>(&t[j..k_end]).unwrap_or_default();
        j = skip_ws(b, skip_ws(b, k_end) + 1);
        let v_end = scan_value(b, j);
        out.push((key, &t[j..v_end]));
        j = skip_ws(b, v_end);
        if b.get(j) == Some(&b',') {
            j = skip_ws(b, j + 1);
        }
    }
    out
}

fn array_elements(raw: &str) -> Vec<&str> {
    let b = raw.as_bytes();
    let mut out = Vec::new();
    let mut j = skip_ws(b, 1);
    while j < b.len() && b[j] != b']' {
        let e = scan_value(b, j);
        out.push(&raw[j..e]);
        j = skip_ws(b, e);
        if b.get(j) == Some(&b',') {
            j = skip_ws(b, j + 1);
        }
    }
    out
}

// ---------- chips_from_filter ----------

const WRAPPERS: [&str; 7] =
    ["$oid", "$date", "$numberLong", "$numberDecimal", "$numberDouble", "$numberInt", "$regularExpression"];
const OPERATORS: [&str; 10] = ["$ne", "$in", "$exists", "$gt", "$gte", "$lt", "$lte", "$regex", "$options", "$size"];

fn regex_special(c: char) -> bool {
    matches!(c, '.' | '*' | '+' | '?' | '^' | '$' | '{' | '}' | '(' | ')' | '|' | '[' | ']' | '\\')
}

fn escape_regex(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if regex_special(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Inverse of `escape_regex`; `None` when `p` is not a pure escaped literal.
fn unescape_regex(p: &str) -> Option<String> {
    let mut out = String::new();
    let mut it = p.chars();
    while let Some(ch) = it.next() {
        if ch == '\\' {
            let nx = it.next().filter(|c| regex_special(*c))?;
            out.push(nx);
        } else if regex_special(ch) {
            return None;
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

fn str_json(s: &str) -> String {
    stringify(&Value::String(s.into()))
}

fn chip_from_value(field: &str, raw: &str) -> Option<Chip> {
    let parsed: Value = serde_json::from_str(raw).ok()?;
    let mk = |op, values: Vec<String>| Some(Chip::new(field, op, values));
    let obj: &Map<String, Value> = match &parsed {
        Value::Bool(true) => return mk(ChipOp::IsTrue, vec![]),
        Value::Bool(false) => return mk(ChipOp::IsFalse, vec![]),
        Value::Object(o) => o,
        _ => return mk(ChipOp::Eq, vec![raw.into()]),
    };
    let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    if keys.len() == 1 && WRAPPERS.contains(&keys[0]) {
        return mk(ChipOp::Eq, vec![raw.into()]);
    }
    if keys.is_empty() || !keys.iter().all(|k| OPERATORS.contains(k)) {
        return None;
    }
    let m: HashMap<String, &str> = object_entries(raw, 0).into_iter().collect();
    let has = |ks: &[&str]| keys.len() == ks.len() && ks.iter().all(|k| m.contains_key(*k));
    let one = |k: &str| m[k].to_string();

    if has(&["$ne"]) {
        return mk(ChipOp::Ne, vec![one("$ne")]);
    }
    if has(&["$in"]) {
        if !obj["$in"].is_array() {
            return None;
        }
        return mk(ChipOp::In, array_elements(m["$in"]).into_iter().map(String::from).collect());
    }
    if has(&["$exists"]) {
        let b = obj["$exists"].as_bool()?;
        return mk(if b { ChipOp::Exists } else { ChipOp::NotExists }, vec![]);
    }
    for (k, op) in [("$gt", ChipOp::Gt), ("$gte", ChipOp::Gte), ("$lt", ChipOp::Lt), ("$lte", ChipOp::Lte)] {
        if has(&[k]) {
            return mk(op, vec![one(k)]);
        }
    }
    if has(&["$gte", "$lte"]) {
        return mk(ChipOp::Between, vec![one("$gte"), one("$lte")]);
    }
    if has(&["$gte", "$lt"]) {
        let mut c = Chip::new(field, ChipOp::Between, vec![one("$gte"), one("$lt")]);
        c.upper_exclusive = true;
        return Some(c);
    }
    if has(&["$size"]) {
        return mk(ChipOp::Size, vec![one("$size")]);
    }
    if has(&["$regex"]) || has(&["$regex", "$options"]) {
        let re = obj["$regex"].as_str()?;
        if m.contains_key("$options") {
            if obj["$options"] != "i" {
                return None;
            }
            return mk(ChipOp::Contains, vec![str_json(&unescape_regex(re)?)]);
        }
        let rest = re.strip_prefix('^')?;
        return mk(ChipOp::StartsWith, vec![str_json(&unescape_regex(rest)?)]);
    }
    None
}

/// Parse a filter into chips; `None` when it cannot be expressed as chips (or is invalid JSON).
pub fn chips_from_filter(text: &str) -> Option<Vec<Chip>> {
    let t = trim(text);
    if t.is_empty() {
        return Some(vec![]);
    }
    if !serde_json::from_str::<Value>(t).ok()?.is_object() {
        return None;
    }
    let mut chips = Vec::new();
    let mut seen = HashSet::new();
    let mut and_fields = HashSet::new();
    for (key, raw) in object_entries(t, 0) {
        if !seen.insert(key.clone()) {
            return None;
        }
        if key == "$and" {
            // Only the shape filter_from_chips writes: single-field conditions on plain fields.
            if !raw.starts_with('[') {
                return None;
            }
            for el in array_elements(raw) {
                if !el.starts_with('{') {
                    return None;
                }
                let members = object_entries(el, 0);
                if members.len() != 1 || members[0].0.starts_with('$') {
                    return None;
                }
                chips.push(chip_from_value(&members[0].0, members[0].1)?);
                and_fields.insert(members[0].0.clone());
            }
            continue;
        }
        if key.starts_with('$') {
            return None;
        }
        chips.push(chip_from_value(&key, raw)?);
    }
    // A field both inside and outside `$and` cannot be told apart from a hand-written filter.
    if and_fields.iter().any(|f| seen.contains(f)) {
        return None;
    }
    Some(chips)
}

// ---------- filter_from_chips ----------

fn str_of(raw: &str) -> String {
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::String(s)) => s,
        Ok(v) => js_string(&v),
        Err(_) => raw.to_string(),
    }
}

fn date_json(ms: i64) -> String {
    // JS would throw on an out-of-range date; an empty $date is the closest non-crashing output.
    format!("{{\"$date\": {}}}", str_json(&iso_from_ms(ms as f64).unwrap_or_default()))
}

fn condition(chip: &Chip, now_ms: i64, off: OffsetFn) -> String {
    let v = &chip.values;
    let v0 = || v.first().cloned().unwrap_or_default();
    let v1 = || v.get(1).cloned().unwrap_or_default();
    match chip.op {
        ChipOp::Eq | ChipOp::ElemMatch => v0(),
        ChipOp::IsTrue => "true".into(),
        ChipOp::IsFalse => "false".into(),
        ChipOp::Ne => format!("{{\"$ne\": {}}}", v0()),
        ChipOp::In => format!("{{\"$in\": [{}]}}", v.join(", ")),
        ChipOp::Exists => "{\"$exists\": true}".into(),
        ChipOp::NotExists => "{\"$exists\": false}".into(),
        ChipOp::Gt | ChipOp::Gte | ChipOp::Lt | ChipOp::Lte => format!("{{\"${}\": {}}}", chip.op.as_str(), v0()),
        ChipOp::Before => format!("{{\"$lt\": {}}}", v0()),
        ChipOp::After => format!("{{\"$gt\": {}}}", v0()),
        ChipOp::Between => {
            format!("{{\"$gte\": {}, \"{}\": {}}}", v0(), if chip.upper_exclusive { "$lt" } else { "$lte" }, v1())
        }
        ChipOp::Contains => format!("{{\"$regex\": {}, \"$options\": \"i\"}}", str_json(&escape_regex(&str_of(&v0())))),
        ChipOp::StartsWith => format!("{{\"$regex\": {}}}", str_json(&format!("^{}", escape_regex(&str_of(&v0()))))),
        ChipOp::Size => format!("{{\"$size\": {}}}", v0()),
        ChipOp::LastDays => {
            // `d.setDate(d.getDate() - n)`: same local wall time, n calendar days earlier.
            let n = js_to_number(&v0());
            let n = if n.is_finite() { n.trunc() as i64 } else { 0 };
            let local = utc_to_local(now_ms, off) - n * 86_400_000;
            format!("{{\"$gte\": {}}}", date_json(local_to_utc(local, off)))
        }
        ChipOp::Today => {
            let (y, m, d, ..) = local_fields(now_ms, off);
            let at = |d: i64| local_civil(LocalCivil { y, m, d, ms_of_day: 0 }, off);
            format!("{{\"$gte\": {}, \"$lt\": {}}}", date_json(at(i64::from(d))), date_json(at(i64::from(d) + 1)))
        }
    }
}

/// Build compact filter text from chips (chip order = key order). `now_ms`/`off` resolve the
/// relative date operators (`LastDays`, `Today`) in the user's local time.
pub fn filter_from_chips(chips: &[Chip], now_ms: i64, off: OffsetFn) -> String {
    if chips.is_empty() {
        return "{}".into();
    }
    let member = |c: &Chip| format!("{}: {}", str_json(&c.field), condition(c, now_ms, off));
    let mut count: HashMap<&str, usize> = HashMap::new();
    for c in chips {
        *count.entry(c.field.as_str()).or_default() += 1;
    }
    let mut parts = Vec::new();
    let mut and_done = false;
    for c in chips {
        if count[c.field.as_str()] == 1 {
            parts.push(member(c));
        } else if !and_done {
            and_done = true;
            let repeated: Vec<String> =
                chips.iter().filter(|r| count[r.field.as_str()] > 1).map(|r| format!("{{{}}}", member(r))).collect();
            parts.push(format!("\"$and\": [{}]", repeated.join(", ")));
        }
    }
    format!("{{{}}}", parts.join(", "))
}

/// Two chips that "or" can join: same field, each an `Eq` or `In` condition.
pub fn can_join_or(a: &Chip, b: &Chip) -> bool {
    let ok = |c: &Chip| matches!(c.op, ChipOp::Eq | ChipOp::In);
    a.field == b.field && ok(a) && ok(b)
}

/// Join chips `i` and `i + 1` with "or" into one `In` chip (values de-duplicated by text).
/// Returns the chips unchanged when they cannot be joined.
pub fn join_or(chips: &[Chip], i: usize) -> Vec<Chip> {
    let (Some(a), Some(b)) = (chips.get(i), chips.get(i + 1)) else {
        return chips.to_vec();
    };
    if !can_join_or(a, b) {
        return chips.to_vec();
    }
    let mut values: Vec<String> = Vec::new();
    for v in a.values.iter().chain(&b.values) {
        if !values.contains(v) {
            values.push(v.clone());
        }
    }
    let mut out = chips[..i].to_vec();
    out.push(Chip::new(a.field.clone(), ChipOp::In, values));
    out.extend_from_slice(&chips[i + 2..]);
    out
}

// ---------- parse_quick_chip ----------

fn literal(v: &str, ty: ChipValueType, off: OffsetFn) -> String {
    if (v.starts_with('"') || v.starts_with('{')) && serde_json::from_str::<Value>(v).is_ok() {
        return v.to_string();
    }
    if ty != ChipValueType::Unknown {
        if let Some(typed) = value_text_for(ty, v, false, off) {
            return typed;
        }
    }
    if NUMBER_RE.is_match(v) || v == "true" || v == "false" || v == "null" {
        return v.to_string();
    }
    str_json(v)
}

static QUICK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([^\s:!<>=~]+)\s*(!=|>=|<=|:|>|<|~)\s*(.+)$").unwrap());

/// Parse quick syntax: `f:v`, `f!=v`, `f>v`, `f>=v`, `f<v`, `f<=v`, `f~text`, `f:[a,b]`.
/// `type_of` (the field's observed type) makes `_id:65a1…` an ObjectId and `zip:01234` a string.
pub fn parse_quick_chip(input: &str, type_of: &dyn Fn(&str) -> ChipValueType, off: OffsetFn) -> Option<Chip> {
    let caps = QUICK_RE.captures(trim(input))?;
    let field = &caps[1];
    let value = trim(&caps[3]);
    if value.is_empty() {
        return None;
    }
    let ty = type_of(field);
    let lit = |v: &str| literal(v, ty, off);
    let op = match &caps[2] {
        ":" => {
            if value.starts_with('[') && value.ends_with(']') && value.len() >= 2 {
                let parts: Vec<&str> = value[1..value.len() - 1].split(',').map(trim).collect();
                if parts.iter().any(|s| s.is_empty()) {
                    return None;
                }
                return Some(Chip::new(field, ChipOp::In, parts.into_iter().map(lit).collect()));
            }
            ChipOp::Eq
        }
        "!=" => ChipOp::Ne,
        ">" => ChipOp::Gt,
        ">=" => ChipOp::Gte,
        "<" => ChipOp::Lt,
        "<=" => ChipOp::Lte,
        "~" => return Some(Chip::new(field, ChipOp::Contains, vec![str_json(value)])),
        _ => return None,
    };
    Some(Chip::new(field, op, vec![lit(value)]))
}

// ---------- ops_for_type ----------

pub fn ops_for_type(t: ChipValueType) -> &'static [ChipOp] {
    use ChipOp::*;
    match t {
        ChipValueType::String => &[Eq, Ne, Contains, StartsWith, In, Exists, NotExists],
        ChipValueType::Number => &[Eq, Ne, Gt, Gte, Lt, Lte, Between, In, Exists, NotExists],
        ChipValueType::Date => &[LastDays, Before, After, Between, Today, Exists, NotExists],
        ChipValueType::Array => &[ElemMatch, Size, Exists, NotExists],
        ChipValueType::Bool => &[IsTrue, IsFalse, Exists, NotExists],
        ChipValueType::ObjectId => &[Eq, Ne, In, Exists, NotExists],
        ChipValueType::Unknown => &[Eq, Ne, Exists, NotExists],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn utc(_: i64) -> i32 {
        0
    }
    fn ict(_: i64) -> i32 {
        420
    }
    fn c(field: &str, op: ChipOp, values: &[&str]) -> Chip {
        Chip::new(field, op, values.iter().map(|s| s.to_string()).collect())
    }
    fn build(chips: &[Chip]) -> String {
        filter_from_chips(chips, 0, &utc)
    }
    fn j(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }
    fn unknown(_: &str) -> ChipValueType {
        ChipValueType::Unknown
    }
    fn quick(s: &str) -> Option<Chip> {
        parse_quick_chip(s, &unknown, &utc)
    }
    /// now = local 2026-10-15 13:30 at UTC+7 = 06:30Z.
    fn now() -> i64 {
        local_civil(LocalCivil { y: 2026, m: 10, d: 15, ms_of_day: (13 * 60 + 30) * 60_000 }, &ict)
    }

    fn cases() -> Vec<(&'static str, &'static str, Chip)> {
        use ChipOp::*;
        vec![
            ("eq string", r#"{"s": "shipped"}"#, c("s", Eq, &[r#""shipped""#])),
            ("eq number", r#"{"n": 5}"#, c("n", Eq, &["5"])),
            ("eq null", r#"{"n": null}"#, c("n", Eq, &["null"])),
            ("isTrue", r#"{"b": true}"#, c("b", IsTrue, &[])),
            ("isFalse", r#"{"b": false}"#, c("b", IsFalse, &[])),
            ("ne", r#"{"s": {"$ne": "x"}}"#, c("s", Ne, &[r#""x""#])),
            (
                "in",
                r#"{"s": {"$in": ["a", 2, {"$oid": "507f1f77bcf86cd799439011"}]}}"#,
                c("s", In, &[r#""a""#, "2", r#"{"$oid": "507f1f77bcf86cd799439011"}"#]),
            ),
            ("exists", r#"{"s": {"$exists": true}}"#, c("s", Exists, &[])),
            ("notExists", r#"{"s": {"$exists": false}}"#, c("s", NotExists, &[])),
            ("gt", r#"{"n": {"$gt": 1}}"#, c("n", Gt, &["1"])),
            ("gte", r#"{"n": {"$gte": 1}}"#, c("n", Gte, &["1"])),
            ("lt", r#"{"n": {"$lt": 1}}"#, c("n", Lt, &["1"])),
            ("lte", r#"{"n": {"$lte": 1}}"#, c("n", Lte, &["1"])),
            ("between", r#"{"n": {"$gte": 1, "$lte": 9}}"#, c("n", Between, &["1", "9"])),
            ("contains", r#"{"s": {"$regex": "ann", "$options": "i"}}"#, c("s", Contains, &[r#""ann""#])),
            ("startsWith", r#"{"s": {"$regex": "^ann"}}"#, c("s", StartsWith, &[r#""ann""#])),
            ("size", r#"{"t": {"$size": 3}}"#, c("t", Size, &["3"])),
            (
                "before→lt",
                r#"{"d": {"$lt": {"$date": "2026-01-01T00:00:00.000Z"}}}"#,
                c("d", Lt, &[r#"{"$date": "2026-01-01T00:00:00.000Z"}"#]),
            ),
            (
                "after→gt",
                r#"{"d": {"$gt": {"$date": "2026-01-01T00:00:00.000Z"}}}"#,
                c("d", Gt, &[r#"{"$date": "2026-01-01T00:00:00.000Z"}"#]),
            ),
        ]
    }

    #[test]
    fn each_op_parses() {
        for (name, text, chip) in cases() {
            assert_eq!(chips_from_filter(text), Some(vec![chip]), "{name}");
        }
    }

    #[test]
    fn before_after_elem_match_build() {
        let d = r#"{"$date":"2026-01-01T00:00:00.000Z"}"#;
        assert_eq!(build(&[c("d", ChipOp::Before, &[d])]), format!("{{\"d\": {{\"$lt\": {d}}}}}"));
        assert_eq!(build(&[c("d", ChipOp::After, &[d])]), format!("{{\"d\": {{\"$gt\": {d}}}}}"));
        assert_eq!(build(&[c("t", ChipOp::ElemMatch, &[r#""x""#])]), r#"{"t": "x"}"#);
    }

    #[test]
    fn each_op_builds_parse_equal() {
        for (name, text, chip) in cases() {
            if name.contains('→') {
                continue;
            }
            assert_eq!(j(&build(&[chip])), j(text), "{name}");
        }
    }

    #[test]
    fn documented_compact_format() {
        assert_eq!(build(&[c("a", ChipOp::Eq, &["1"]), c("b", ChipOp::Ne, &["2"])]), r#"{"a": 1, "b": {"$ne": 2}}"#);
    }

    #[test]
    fn regexes_escape_and_unescape() {
        let text = build(&[c("s", ChipOp::Contains, &[r#""a.b(c)""#])]);
        assert_eq!(j(&text), json!({ "s": { "$regex": "a\\.b\\(c\\)", "$options": "i" } }));
        assert_eq!(chips_from_filter(&text), Some(vec![c("s", ChipOp::Contains, &[r#""a.b(c)""#])]));
        let sw = build(&[c("s", ChipOp::StartsWith, &[r#""a+b""#])]);
        assert_eq!(j(&sw), json!({ "s": { "$regex": "^a\\+b" } }));
        assert_eq!(chips_from_filter(&sw), Some(vec![c("s", ChipOp::StartsWith, &[r#""a+b""#])]));
    }

    #[test]
    fn bool_and_exists_build() {
        assert_eq!(j(&build(&[c("b", ChipOp::IsTrue, &[]), c("x", ChipOp::IsFalse, &[])])), json!({ "b": true, "x": false }));
        assert_eq!(
            j(&build(&[c("b", ChipOp::Exists, &[]), c("x", ChipOp::NotExists, &[])])),
            json!({ "b": { "$exists": true }, "x": { "$exists": false } })
        );
    }

    #[test]
    fn last_days_relative_to_now() {
        let out = j(&filter_from_chips(&[c("d", ChipOp::LastDays, &["7"])], now(), &ict));
        assert_eq!(out, json!({ "d": { "$gte": { "$date": "2026-10-08T06:30:00.000Z" } } }));
    }

    #[test]
    fn last_days_parses_back_as_gte() {
        let text = filter_from_chips(&[c("d", ChipOp::LastDays, &["7"])], now(), &ict);
        assert_eq!(chips_from_filter(&text), Some(vec![c("d", ChipOp::Gte, &[r#"{"$date": "2026-10-08T06:30:00.000Z"}"#])]));
    }

    #[test]
    fn today_is_local_day_range_and_parses_back_as_between() {
        let text = filter_from_chips(&[c("d", ChipOp::Today, &[])], now(), &ict);
        let (start, next) = ("2026-10-14T17:00:00.000Z", "2026-10-15T17:00:00.000Z");
        assert_eq!(j(&text), json!({ "d": { "$gte": { "$date": start }, "$lt": { "$date": next } } }));
        let chips = chips_from_filter(&text).unwrap();
        let mut expected =
            c("d", ChipOp::Between, &[&format!("{{\"$date\": \"{start}\"}}"), &format!("{{\"$date\": \"{next}\"}}")]);
        expected.upper_exclusive = true;
        assert_eq!(chips, vec![expected]);
        assert_eq!(j(&filter_from_chips(&chips, now(), &ict)), j(&text));
    }

    #[test]
    fn lt_range_end_never_rewritten() {
        let chips = chips_from_filter(r#"{"age": {"$gte": 18, "$lt": 65}, "x": 1}"#).unwrap();
        assert_eq!(build(&chips[..1]), r#"{"age": {"$gte": 18, "$lt": 65}}"#);
    }

    #[test]
    fn same_field_chips_go_into_and() {
        let chips = vec![c("age", ChipOp::Gt, &["18"]), c("s", ChipOp::Eq, &[r#""a""#]), c("age", ChipOp::Lt, &["65"])];
        let text = build(&chips);
        assert_eq!(text, r#"{"$and": [{"age": {"$gt": 18}}, {"age": {"$lt": 65}}], "s": "a"}"#);
        assert_eq!(j(&text), json!({ "$and": [{ "age": { "$gt": 18 } }, { "age": { "$lt": 65 } }], "s": "a" }));
        assert_eq!(chips_from_filter(&text), Some(vec![chips[0].clone(), chips[2].clone(), chips[1].clone()]));
    }

    #[test]
    fn same_field_or_joins() {
        let chips = vec![c("s", ChipOp::Eq, &[r#""a""#]), c("s", ChipOp::In, &[r#""b""#, r#""a""#]), c("n", ChipOp::Eq, &["1"])];
        assert!(can_join_or(&chips[0], &chips[1]));
        assert!(!can_join_or(&chips[1], &chips[2]));
        assert!(!can_join_or(&c("n", ChipOp::Gt, &["1"]), &c("n", ChipOp::Eq, &["2"])));
        assert_eq!(join_or(&chips, 0), vec![c("s", ChipOp::In, &[r#""a""#, r#""b""#]), chips[2].clone()]);
        assert_eq!(join_or(&chips, 1), chips);
    }

    #[test]
    fn empty_chips() {
        assert_eq!(build(&[]), "{}");
    }

    #[test]
    fn empty_filters_give_no_chips() {
        for t in ["", "  ", "{}", "{ }"] {
            assert_eq!(chips_from_filter(t), Some(vec![]), "{t}");
        }
    }

    #[test]
    fn key_order_and_dotted_paths() {
        assert_eq!(
            chips_from_filter(r#"{"z": 1, "a.b": {"$ne": 2}}"#),
            Some(vec![c("z", ChipOp::Eq, &["1"]), c("a.b", ChipOp::Ne, &["2"])])
        );
    }

    #[test]
    fn extjson_wrappers_are_eq_values() {
        for w in [
            r#"{"$oid":"507f1f77bcf86cd799439011"}"#,
            r#"{"$date":"2026-01-01T00:00:00Z"}"#,
            r#"{"$numberLong":"9007199254740993"}"#,
            r#"{"$numberDecimal":"1.50"}"#,
            r#"{"$numberDouble":"1.5"}"#,
            r#"{"$numberInt":"3"}"#,
            r#"{"$regularExpression":{"pattern":"a","options":"i"}}"#,
        ] {
            assert_eq!(chips_from_filter(&format!("{{\"f\": {w}}}")), Some(vec![c("f", ChipOp::Eq, &[w])]));
        }
    }

    #[test]
    fn array_eq_raw_text() {
        assert_eq!(chips_from_filter(r#"{"t": ["a","b"]}"#), Some(vec![c("t", ChipOp::Eq, &[r#"["a","b"]"#])]));
    }

    #[test]
    fn extjson_in_range_keeps_raw_text() {
        assert_eq!(
            chips_from_filter(
                r#"{"d": {"$gte": {"$date":"2026-01-01T00:00:00Z"}, "$lte": {"$date":"2026-02-01T00:00:00Z"}}}"#
            ),
            Some(vec![c(
                "d",
                ChipOp::Between,
                &[r#"{"$date":"2026-01-01T00:00:00Z"}"#, r#"{"$date":"2026-02-01T00:00:00Z"}"#]
            )])
        );
    }

    #[test]
    fn between_accepts_lte_first() {
        assert_eq!(chips_from_filter(r#"{"n": {"$lte": 9, "$gte": 1}}"#), Some(vec![c("n", ChipOp::Between, &["1", "9"])]));
    }

    #[test]
    fn rejections() {
        let bad = [
            r#"{"$expr": {"$gt": ["$a", 1]}}"#,
            r#"{"$where": "this.a > 1"}"#,
            r#"{"$text": {"$search": "x"}}"#,
            r#"{"$or": [{"a": 1}, {"b": 2}]}"#,
            r#"{"$and": [{"$or": []}]}"#,
            r#"{"$and": [{"a": 1, "b": 2}]}"#,
            r#"{"a": 1, "$and": [{"a": 2}]}"#,
            r#"{"$and": {"a": 1}}"#,
            r#"{"$nor": [{"a": 1}]}"#,
            r#"{"a": {"$mod": [2, 0]}}"#,
            r#"{"a": {"$gt": 1, "$mod": [2, 0]}}"#,
            r#"{"a": {"$gt": 1, "$lt": 5}}"#,
            r#"{"a": {"$regex": "x", "$options": "m"}}"#,
            r#"{"a": {"$regex": "x", "$options": "is"}}"#,
            r#"{"a": {"$regex": "x"}}"#,
            r#"{"a": {"$regex": "a.*b", "$options": "i"}}"#,
            r#"{"a": {"b": 1}}"#,
            r#"{"a": {"$gt": 1, "b": 2}}"#,
            r#"{"a": 1, "a": 2}"#,
            r#"{"a": "#,
            "[1]",
            r#"{"a": {"$exists": 1}}"#,
            r#"{"a": {"$in": 1}}"#,
            r#"{"a": {"$options": "i"}}"#,
        ];
        for t in bad {
            assert_eq!(chips_from_filter(t), None, "{t}");
        }
    }

    #[test]
    fn round_trip_keeps_value_text() {
        let texts = [
            r#"{"n": 9007199254740993}"#,
            r#"{"n": 1.0}"#,
            r#"{"id": {"$oid": "507f1f77bcf86cd799439011"}}"#,
            r#"{"d": {"$date": "2026-01-01T00:00:00Z"}}"#,
            r#"{"n": {"$in": [9007199254740993, 1.0]}}"#,
            r#"{"n": {"$gte": 1.0, "$lte": 9007199254740993}}"#,
            r#"{"a": "x", "b": {"$ne": 2.50}, "c": {"$exists": true}, "s": {"$regex": "a\\.b", "$options": "i"}}"#,
        ];
        for t in texts {
            let out = build(&chips_from_filter(t).unwrap());
            assert_eq!(j(&out), j(t), "{t}");
            for raw in ["9007199254740993", "1.0", "2.50", r#"{"$oid": "507f1f77bcf86cd799439011"}"#, r#"{"$date": "2026-01-01T00:00:00Z"}"#] {
                if t.contains(raw) {
                    assert!(out.contains(raw), "{t} lost {raw}");
                }
            }
        }
    }

    #[test]
    fn quick_leading_zero_stays_string() {
        assert_eq!(quick("zip:01234"), Some(c("zip", ChipOp::Eq, &[r#""01234""#])));
        assert!(serde_json::from_str::<Value>(&build(&[quick("zip:01234").unwrap()])).is_ok());
    }

    #[test]
    fn quick_uses_field_type() {
        let type_of = |f: &str| match f {
            "_id" => ChipValueType::ObjectId,
            "code" => ChipValueType::String,
            _ => ChipValueType::Unknown,
        };
        let q = |s: &str| parse_quick_chip(s, &type_of, &utc);
        assert_eq!(q("_id:65A1b2c3d4e5f60718293a4b"), Some(c("_id", ChipOp::Eq, &[r#"{"$oid":"65a1b2c3d4e5f60718293a4b"}"#])));
        assert_eq!(q("code:42"), Some(c("code", ChipOp::Eq, &[r#""42""#])));
        assert_eq!(
            q("_id:[65a1b2c3d4e5f60718293a4b, nothex]").unwrap().values,
            vec![r#"{"$oid":"65a1b2c3d4e5f60718293a4b"}"#, r#""nothex""#]
        );
    }

    #[test]
    fn quick_eq_literals_and_strings() {
        assert_eq!(quick("status:shipped"), Some(c("status", ChipOp::Eq, &[r#""shipped""#])));
        assert_eq!(quick(" status : shipped "), Some(c("status", ChipOp::Eq, &[r#""shipped""#])));
        assert_eq!(quick("n:5"), Some(c("n", ChipOp::Eq, &["5"])));
        assert_eq!(quick("n:1.0"), Some(c("n", ChipOp::Eq, &["1.0"])));
        assert_eq!(quick("b:true"), Some(c("b", ChipOp::Eq, &["true"])));
        assert_eq!(quick("b:null"), Some(c("b", ChipOp::Eq, &["null"])));
        assert_eq!(quick(r#"s:"hello world""#), Some(c("s", ChipOp::Eq, &[r#""hello world""#])));
        assert_eq!(quick("s:hello world"), Some(c("s", ChipOp::Eq, &[r#""hello world""#])));
        assert_eq!(
            quick(r#"id:{"$oid":"507f1f77bcf86cd799439011"}"#),
            Some(c("id", ChipOp::Eq, &[r#"{"$oid":"507f1f77bcf86cd799439011"}"#]))
        );
    }

    #[test]
    fn quick_comparisons() {
        assert_eq!(quick("total>100"), Some(c("total", ChipOp::Gt, &["100"])));
        assert_eq!(quick("total>=100"), Some(c("total", ChipOp::Gte, &["100"])));
        assert_eq!(quick("total<100"), Some(c("total", ChipOp::Lt, &["100"])));
        assert_eq!(quick("total <= 100"), Some(c("total", ChipOp::Lte, &["100"])));
        assert_eq!(quick("total!=100"), Some(c("total", ChipOp::Ne, &["100"])));
        assert_eq!(quick("s!=x"), Some(c("s", ChipOp::Ne, &[r#""x""#])));
    }

    #[test]
    fn quick_contains_and_in() {
        assert_eq!(quick("name~ann"), Some(c("name", ChipOp::Contains, &[r#""ann""#])));
        assert_eq!(quick("name~123"), Some(c("name", ChipOp::Contains, &[r#""123""#])));
        assert_eq!(quick("tags:[a,b]"), Some(c("tags", ChipOp::In, &[r#""a""#, r#""b""#])));
        assert_eq!(quick("n:[1, 2]"), Some(c("n", ChipOp::In, &["1", "2"])));
    }

    #[test]
    fn quick_dotted_fields() {
        assert_eq!(quick("a.b.c:1"), Some(c("a.b.c", ChipOp::Eq, &["1"])));
    }

    #[test]
    fn quick_invalid() {
        for s in ["", "  ", "abc", ":x", "a:", "a>", "a~", ">5", "a=b", "a:[]", "a:[x,]", "a b:c"] {
            assert_eq!(quick(s), None, "{s}");
        }
    }

    #[test]
    fn ops_per_type() {
        use ChipOp::*;
        assert_eq!(ops_for_type(ChipValueType::String), &[Eq, Ne, Contains, StartsWith, In, Exists, NotExists]);
        assert_eq!(ops_for_type(ChipValueType::Number), &[Eq, Ne, Gt, Gte, Lt, Lte, Between, In, Exists, NotExists]);
        assert_eq!(ops_for_type(ChipValueType::Date), &[LastDays, Before, After, Between, Today, Exists, NotExists]);
        assert_eq!(ops_for_type(ChipValueType::Array), &[ElemMatch, Size, Exists, NotExists]);
        assert_eq!(ops_for_type(ChipValueType::Bool), &[IsTrue, IsFalse, Exists, NotExists]);
        assert_eq!(ops_for_type(ChipValueType::ObjectId), &[Eq, Ne, In, Exists, NotExists]);
        assert_eq!(ops_for_type(ChipValueType::Unknown), &[Eq, Ne, Exists, NotExists]);
    }
}

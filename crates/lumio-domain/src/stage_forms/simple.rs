//! The small codecs: `$limit`/`$skip`, `$count`, `$sample`, `$sortByCount`, `$replaceRoot`,
//! `$unset`, `$sort`, `$unwind`, `$lookup`. Ports of `limitSkip.ts`, `count.ts`, `sample.ts`,
//! `fieldRef.ts`, `sort.ts`, `unwind.ts`, `lookup.ts`.
//!
//! Every `parse_*` returns `None` for any body the form cannot represent EXACTLY (so `build` of the
//! result is the same body, key order included).

use serde_json::{json, Value};

use super::field_path;
use crate::js_compat::{js_num_str, js_number_value};

fn non_negative_integer(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.fract() == 0.0 && *n >= 0.0)
}

// $limit / $skip
pub fn parse_limit_skip(body: &Value) -> Option<f64> {
    non_negative_integer(body)
}
pub fn build_limit_skip(m: f64) -> Value {
    js_number_value(m)
}
pub fn summarize_limit_skip(m: f64) -> String {
    js_num_str(m)
}

// $count
pub fn parse_count(body: &Value) -> Option<String> {
    body.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}
pub fn build_count(m: &str) -> Value {
    Value::from(m)
}
pub fn summarize_count(m: &str) -> String {
    format!("as {m}")
}

// $sample: { size } ↔ the size
pub fn parse_sample(body: &Value) -> Option<f64> {
    let o = body.as_object()?;
    if o.len() != 1 {
        return None;
    }
    non_negative_integer(o.get("size")?).filter(|n| *n >= 1.0)
}
pub fn build_sample(n: f64) -> Value {
    json!({ "size": js_number_value(n) })
}
pub fn summarize_sample(n: f64) -> String {
    format!("{} random", js_num_str(n))
}

// $sortByCount: "$path" ↔ the path
pub fn parse_sort_by_count(body: &Value) -> Option<String> {
    field_path(body)
}
pub fn build_sort_by_count(p: &str) -> Value {
    Value::from(format!("${p}"))
}
pub fn summarize_sort_by_count(p: &str) -> String {
    format!("by {p}")
}

// $replaceRoot: { newRoot: "$path" } ↔ the path (computed roots stay JSON)
pub fn parse_replace_root(body: &Value) -> Option<String> {
    let o = body.as_object()?;
    if o.len() != 1 {
        return None;
    }
    field_path(o.get("newRoot")?)
}
pub fn build_replace_root(p: &str) -> Value {
    json!({ "newRoot": format!("${p}") })
}
pub fn summarize_replace_root(p: &str) -> String {
    format!("promote {p}")
}

// $unset: "a" or ["a", "b"] ↔ the field list; a one-element array would rebuild as the bare string.
pub fn parse_unset(body: &Value) -> Option<Vec<String>> {
    match body {
        Value::String(s) => (!s.is_empty()).then(|| vec![s.clone()]),
        Value::Array(a) if a.len() >= 2 => {
            a.iter().map(|f| f.as_str().filter(|s| !s.is_empty()).map(str::to_string)).collect()
        }
        _ => None,
    }
}
pub fn build_unset(fields: &[String]) -> Value {
    if fields.len() == 1 {
        Value::from(fields[0].clone())
    } else {
        Value::from(fields.to_vec())
    }
}
pub fn summarize_unset(fields: &[String]) -> String {
    fields.join(", ")
}

// $sort
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortKey {
    pub field: String,
    /// 1 or -1.
    pub dir: i8,
}
pub type SortModel = Vec<SortKey>;

pub fn parse_sort(body: &Value) -> Option<SortModel> {
    let o = body.as_object()?;
    if o.is_empty() {
        return None; // an empty $sort is invalid in MongoDB
    }
    o.iter()
        .map(|(k, v)| match v.as_f64() {
            Some(1.0) => Some(SortKey { field: k.clone(), dir: 1 }),
            Some(-1.0) => Some(SortKey { field: k.clone(), dir: -1 }),
            _ => None,
        })
        .collect()
}
pub fn build_sort(m: &[SortKey]) -> Value {
    Value::Object(m.iter().map(|s| (s.field.clone(), Value::from(s.dir))).collect())
}
pub fn summarize_sort(m: &[SortKey]) -> String {
    m.iter().map(|s| format!("{} {}", s.field, if s.dir == -1 { "↓" } else { "↑" })).collect::<Vec<_>>().join(", ")
}

// $unwind
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnwindModel {
    pub path: String,
    pub preserve: bool,
}

fn dollar_path(v: &Value) -> Option<String> {
    let s = v.as_str()?;
    (s.chars().count() > 1 && s.starts_with('$')).then(|| s[1..].to_string())
}

pub fn parse_unwind(body: &Value) -> Option<UnwindModel> {
    if body.is_string() {
        return dollar_path(body).map(|path| UnwindModel { path, preserve: false });
    }
    let o = body.as_object()?;
    // Only `{path, preserveNullAndEmptyArrays: true}` in this order: `false` is built as the string
    // form and another order would not round-trip.
    let keys: Vec<&str> = o.keys().map(String::as_str).collect();
    if keys != ["path", "preserveNullAndEmptyArrays"] || o["preserveNullAndEmptyArrays"] != Value::Bool(true) {
        return None;
    }
    dollar_path(&o["path"]).map(|path| UnwindModel { path, preserve: true })
}
pub fn build_unwind(m: &UnwindModel) -> Value {
    if m.preserve {
        json!({ "path": format!("${}", m.path), "preserveNullAndEmptyArrays": true })
    } else {
        Value::from(format!("${}", m.path))
    }
}
pub fn summarize_unwind(m: &UnwindModel) -> String {
    format!("{}{}", m.path, if m.preserve { " (keep empty)" } else { "" })
}

// $lookup
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LookupModel {
    pub from: String,
    pub local_field: String,
    pub foreign_field: String,
    pub as_: String,
}

const LOOKUP_ORDER: [&str; 4] = ["from", "localField", "foreignField", "as"];

pub fn parse_lookup(body: &Value) -> Option<LookupModel> {
    let o = body.as_object()?;
    // exactly these four keys, in this order (other orders would not round-trip → JSON)
    if !o.keys().map(String::as_str).eq(LOOKUP_ORDER) {
        return None;
    }
    let s = |k: &str| o[k].as_str().map(str::to_string);
    Some(LookupModel { from: s("from")?, local_field: s("localField")?, foreign_field: s("foreignField")?, as_: s("as")? })
}
pub fn build_lookup(m: &LookupModel) -> Value {
    json!({ "from": m.from, "localField": m.local_field, "foreignField": m.foreign_field, "as": m.as_ })
}
pub fn summarize_lookup(m: &LookupModel) -> String {
    format!("{} → {}.{} as {}", m.local_field, m.from, m.foreign_field, m.as_)
}

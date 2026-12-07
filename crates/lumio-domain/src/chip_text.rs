//! Typed input ↔ chip value text, and the plain-language parts of a chip for display.
//! Port of `chipText.ts`. Local-time parts take an [`OffsetFn`] (JS used the process time zone).
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{json, Value};

use crate::field_info::ChipValueType;
use crate::filter_chips::{Chip, ChipOp};
use crate::js_compat::{iso_from_ms, js_to_number, stringify};
use crate::local_time::{local_civil, local_fields, parse_date_local, LocalCivil, OffsetFn};

/// Operators that take no value.
pub const OPS_WITHOUT_VALUE: [ChipOp; 5] = [ChipOp::Exists, ChipOp::NotExists, ChipOp::Today, ChipOp::IsTrue, ChipOp::IsFalse];

/// How many values an operator takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueCount {
    Zero,
    One,
    Two,
    Many,
}

pub fn value_count_for(op: ChipOp) -> ValueCount {
    if OPS_WITHOUT_VALUE.contains(&op) {
        ValueCount::Zero
    } else if op == ChipOp::Between {
        ValueCount::Two
    } else if op == ChipOp::In {
        ValueCount::Many
    } else {
        ValueCount::One
    }
}

pub(crate) static NUMBER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?$").unwrap());
static DAY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d{4})-(\d{2})-(\d{2})$").unwrap());
static OID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-fA-F]{24}$").unwrap());

fn str_json(s: &str) -> String {
    stringify(&Value::String(s.into()))
}

/// JSON text for what the user typed, by the field's type; `None` when it doesn't fit the type.
/// A bare day (`2024-01-31`) is local midnight, or the day's last millisecond with `end_of_day`.
pub fn value_text_for(ty: ChipValueType, raw: &str, end_of_day: bool, off: OffsetFn) -> Option<String> {
    let t = crate::js::trim(raw);
    match ty {
        ChipValueType::Number => NUMBER_RE.is_match(t).then(|| t.to_string()),
        ChipValueType::ObjectId => OID_RE.is_match(t).then(|| stringify(&json!({ "$oid": t.to_ascii_lowercase() }))),
        ChipValueType::Date => {
            if t.is_empty() {
                return None;
            }
            let ms = if let Some(day) = DAY_RE.captures(t) {
                let n = |i: usize| day[i].parse::<i64>().unwrap_or(0);
                let ms_of_day = if end_of_day { 86_400_000 - 1 } else { 0 };
                let m = u32::try_from(n(2)).ok().filter(|m| (1..=12).contains(m));
                // JS `new Date(y, 12, …)` rolls over; an out-of-range month here is treated as invalid.
                local_civil(LocalCivil { y: n(1), m: m?, d: n(3), ms_of_day }, off) as f64
            } else {
                parse_date_local(t, off)?
            };
            Some(stringify(&json!({ "$date": iso_from_ms(ms)? })))
        }
        ChipValueType::Bool => (t == "true" || t == "false").then(|| t.to_string()),
        ChipValueType::Unknown => Some(if NUMBER_RE.is_match(t) || t == "true" || t == "false" || t == "null" {
            t.to_string()
        } else {
            str_json(t)
        }),
        ChipValueType::String | ChipValueType::Array => Some(str_json(t)),
    }
}

/// Milliseconds of an ExtJSON `$date` (relaxed ISO string or canonical `{$numberLong}`).
fn date_ms(d: &Value, off: OffsetFn) -> Option<f64> {
    let ms = match d {
        Value::String(s) => parse_date_local(s, off)?,
        Value::Object(o) => js_to_number(o.get("$numberLong")?.as_str()?),
        _ => return None,
    };
    ms.is_finite().then_some(ms)
}

/// Local `YYYY-MM-DD` for a day boundary (midnight or the last ms), else `YYYY-MM-DD HH:mm[:ss]`.
fn local_date_text(ms: f64, off: OffsetFn) -> String {
    let (y, mo, d, h, mi, s, milli) = local_fields(ms as i64, off);
    let day = format!("{y}-{mo:02}-{d:02}");
    if (h, mi, s, milli) == (0, 0, 0, 0) || (h, mi, s, milli) == (23, 59, 59, 999) {
        return day;
    }
    let secs = if s != 0 || milli != 0 { format!(":{s:02}") } else { String::new() };
    format!("{day} {h:02}:{mi:02}{secs}")
}

/// A value's JSON text as a person would read it.
pub fn display_value(text: &str, off: OffsetFn) -> String {
    readable(text, false, off)
}

/// Like `display_value`, but complete enough to type back (full ObjectId hex) — for editors.
pub fn edit_value(text: &str, off: OffsetFn) -> String {
    readable(text, true, off)
}

fn readable(text: &str, full: bool, off: OffsetFn) -> String {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return text.to_string();
    };
    match &v {
        Value::String(s) => return s.clone(),
        Value::Object(o) => {
            if let Some(oid) = o.get("$oid").and_then(Value::as_str) {
                if full {
                    return oid.to_string();
                }
                let chars: Vec<char> = oid.chars().collect();
                let tail: String = chars[chars.len().saturating_sub(6)..].iter().collect();
                return format!("…{tail}");
            }
            if let Some(ms) = o.get("$date").and_then(|d| date_ms(d, off)) {
                return local_date_text(ms, off);
            }
            if let Some((k, Value::String(s))) = o.iter().next() {
                if k.starts_with("$number") {
                    return s.clone();
                }
            }
        }
        _ => {}
    }
    text.to_string()
}

/// Field, operator and value text of a chip for its label (the UI translates `op`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChipParts {
    pub field: String,
    pub op: ChipOp,
    pub value: String,
}

pub fn chip_parts(c: &Chip, off: OffsetFn) -> ChipParts {
    let vals: Vec<String> = c.values.iter().map(|v| display_value(v, off)).collect();
    let value = match c.op {
        _ if OPS_WITHOUT_VALUE.contains(&c.op) => String::new(),
        ChipOp::Between => vals.join(" – "),
        ChipOp::In => vals.join(", "),
        _ => vals.first().cloned().unwrap_or_default(),
    };
    ChipParts { field: c.field.clone(), op: c.op, value }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Tests run at UTC+7 (no DST) so local-time handling is visible.
    fn ict(_: i64) -> i32 {
        420
    }

    #[test]
    fn typed_input_to_value_text() {
        let v = |t, s| value_text_for(t, s, false, &ict);
        assert_eq!(v(ChipValueType::String, "ann").as_deref(), Some("\"ann\""));
        assert_eq!(v(ChipValueType::Number, "100").as_deref(), Some("100"));
        assert_eq!(v(ChipValueType::Number, "1.0").as_deref(), Some("1.0"));
        assert_eq!(v(ChipValueType::Number, "abc"), None);
        assert_eq!(v(ChipValueType::ObjectId, "652f1a9e0000000000000c41").as_deref(), Some("{\"$oid\":\"652f1a9e0000000000000c41\"}"));
        assert_eq!(v(ChipValueType::ObjectId, "xyz"), None);
        // A bare day is LOCAL midnight; end_of_day is its last ms.
        assert_eq!(v(ChipValueType::Date, "2026-10-01").as_deref(), Some("{\"$date\":\"2026-09-30T17:00:00.000Z\"}"));
        assert_eq!(
            value_text_for(ChipValueType::Date, "2026-10-01", true, &ict).as_deref(),
            Some("{\"$date\":\"2026-10-01T16:59:59.999Z\"}")
        );
        assert_eq!(v(ChipValueType::Date, "nope"), None);
        assert_eq!(v(ChipValueType::Unknown, "42").as_deref(), Some("42"));
        assert_eq!(v(ChipValueType::Unknown, "ok").as_deref(), Some("\"ok\""));
    }

    #[test]
    fn shows_values_plainly() {
        let d = |s: &str| display_value(s, &ict);
        assert_eq!(d("\"shipped\""), "shipped");
        assert_eq!(d("100"), "100");
        assert_eq!(d("{\"$oid\":\"652f1a9e0000000000000c41\"}"), "…000c41");
        assert_eq!(d("{\"$date\":\"2026-09-30T17:00:00.000Z\"}"), "2026-10-01");
        assert_eq!(d("{\"$date\":\"2026-10-01T16:59:59.999Z\"}"), "2026-10-01");
        // canonical ExtJSON from the backend: local 2026-10-01 14:05 = 07:05Z
        let ms = local_civil(LocalCivil { y: 2026, m: 10, d: 1, ms_of_day: (14 * 60 + 5) * 60_000 }, &ict);
        assert_eq!(d(&format!("{{\"$date\":{{\"$numberLong\":\"{ms}\"}}}}")), "2026-10-01 14:05");
        assert_eq!(edit_value("{\"$oid\":\"652f1a9e0000000000000c41\"}", &ict), "652f1a9e0000000000000c41");
        assert_eq!(d("{\"$numberLong\":\"9007199254740993\"}"), "9007199254740993");
    }

    #[test]
    fn chip_parts_and_value_counts() {
        let chip = |f: &str, op, vals: &[&str]| Chip::new(f, op, vals.iter().map(|s| s.to_string()).collect());
        assert_eq!(
            chip_parts(&chip("total", ChipOp::Between, &["1", "5"]), &ict),
            ChipParts { field: "total".into(), op: ChipOp::Between, value: "1 – 5".into() }
        );
        assert_eq!(chip_parts(&chip("s", ChipOp::In, &["\"a\"", "\"b\""]), &ict).value, "a, b");
        assert_eq!(chip_parts(&chip("s", ChipOp::Exists, &[]), &ict).value, "");
        assert!(OPS_WITHOUT_VALUE.contains(&ChipOp::Today));
        assert_eq!(value_count_for(ChipOp::Between), ValueCount::Two);
        assert_eq!(value_count_for(ChipOp::In), ValueCount::Many);
        assert_eq!(value_count_for(ChipOp::Eq), ValueCount::One);
        assert_eq!(value_count_for(ChipOp::IsTrue), ValueCount::Zero);
    }
}

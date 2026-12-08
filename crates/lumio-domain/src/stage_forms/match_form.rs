//! `$match` body ↔ the same chips as the Data tab filter. Port of `stageForms/match.ts`.
//!
//! Kept out of [`super::StageForm`] because building chips back into a body needs the clock and
//! the local time zone (relative date chips); callers pass `now_ms` / `off` like the filter bar.

use serde_json::Value;

use super::deep_equal_ordered;
use crate::chip_text::chip_parts;
use crate::filter_chips::{chips_from_filter, filter_from_chips, Chip, ChipOp};
use crate::local_time::OffsetFn;

/// Chips for a `$match` body, `None` unless the chips rebuild it exactly (key order included).
pub fn parse_match(body: &Value, now_ms: i64, off: OffsetFn) -> Option<Vec<Chip>> {
    if !body.is_object() {
        return None;
    }
    let chips = chips_from_filter(&body.to_string())?;
    let rebuilt: Value = serde_json::from_str(&filter_from_chips(&chips, now_ms, off)).ok()?;
    deep_equal_ordered(&rebuilt, body).then_some(chips)
}

/// The `$match` body of `chips`.
pub fn build_match(chips: &[Chip], now_ms: i64, off: OffsetFn) -> Value {
    serde_json::from_str(&filter_from_chips(chips, now_ms, off)).unwrap_or_else(|_| Value::Object(Default::default()))
}

fn op_text(op: ChipOp) -> &'static str {
    match op {
        ChipOp::Eq => "=",
        ChipOp::Ne => "≠",
        ChipOp::Gt => ">",
        ChipOp::Gte => "≥",
        ChipOp::Lt => "<",
        ChipOp::Lte => "≤",
        ChipOp::In => "in",
        ChipOp::Contains => "contains",
        ChipOp::StartsWith => "starts with",
        ChipOp::Exists => "exists",
        ChipOp::NotExists => "missing",
        ChipOp::Between => "between",
        ChipOp::Size => "size",
        ChipOp::IsTrue => "is true",
        ChipOp::IsFalse => "is false",
        other => other.as_str(),
    }
}

/// One-line English summary of a collapsed `$match` card (as in 0.6.0).
pub fn summarize_match(chips: &[Chip], off: OffsetFn) -> String {
    if chips.is_empty() {
        return "all documents".into();
    }
    chips
        .iter()
        .map(|c| {
            let p = chip_parts(c, off);
            let value = if p.value.is_empty() { String::new() } else { format!(" {}", p.value) };
            format!("{} {}{value}", p.field, op_text(p.op))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn utc(_: i64) -> i32 {
        0
    }

    // match.test.ts
    #[test]
    fn round_trips_chip_representable_bodies() {
        for b in [json!({}), json!({ "status": "shipped" }), json!({ "total": { "$gt": 100 }, "status": { "$in": ["a", "b"] } })] {
            let m = parse_match(&b, 0, &utc).unwrap_or_else(|| panic!("{b}"));
            assert!(deep_equal_ordered(&build_match(&m, 0, &utc), &b), "{b}");
        }
    }

    #[test]
    fn rejects_what_chips_cant_express() {
        assert_eq!(parse_match(&json!({ "$expr": { "$gt": ["$a", "$b"] } }), 0, &utc), None);
        assert_eq!(parse_match(&json!({ "$or": [{ "a": 1 }, { "b": 2 }] }), 0, &utc), None);
        assert_eq!(parse_match(&json!([1]), 0, &utc), None);
    }

    #[test]
    fn summarizes_in_words() {
        let m = parse_match(&json!({ "status": "shipped", "total": { "$gt": 100 } }), 0, &utc).unwrap();
        assert_eq!(summarize_match(&m, &utc), "status = shipped, total > 100");
        assert_eq!(summarize_match(&parse_match(&json!({}), 0, &utc).unwrap(), &utc), "all documents");
    }
}

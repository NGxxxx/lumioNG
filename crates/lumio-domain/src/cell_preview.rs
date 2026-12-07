//! Typed, length-capped one-line preview of a value for a grid cell. Port of `cellPreview.ts`.
//! Cost is bounded by `max`, not by the size of the value.
use serde_json::{Map, Value};

use crate::extjson::{bson_type_of, container_kind, date_iso_from_ext, describe_value, BsonType, ContainerKind};
use crate::js_compat::{civil_from_ms, clip_utf16, longer_than_utf16, parse_iso_ms, utf16_len};

/// Default preview length (UTF-16 units), as used by the legacy grid.
pub const DEFAULT_PREVIEW_MAX: usize = 120;

/// No single nested value needs more than this; the whole preview is capped at `max` anyway.
const NESTED_MAX: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellPreview {
    pub text: String,
    /// `None` = the field is missing from the document (legacy kind `"missing"`).
    pub kind: Option<BsonType>,
    /// Hover tooltip (full ISO UTC for dates).
    pub title: Option<String>,
    pub align: Align,
}

/// Text builder that tracks its length in UTF-16 units (JS `string.length`).
struct Out {
    s: String,
    units: usize,
}

impl Out {
    fn new(s: &str) -> Self {
        Out { s: s.to_string(), units: utf16_len(s) }
    }
    fn push(&mut self, t: &str) {
        self.s.push_str(t);
        self.units += utf16_len(t);
    }
}

/// A value nested inside a container preview: leaves show their text, containers collapse.
fn nested_text(v: &Value) -> String {
    match (container_kind(v), v) {
        (Some(ContainerKind::Array), _) => "[…]".into(),
        (Some(ContainerKind::Object), _) => "{…}".into(),
        // Clip long strings before concatenation: copying a multi-MB value only to slice it is the cost avoided.
        (None, Value::String(s)) => clip_utf16(s, NESTED_MAX).to_string(),
        _ => describe_value(v).display,
    }
}

/// `{ k: v, … }` built lazily — stops once `budget` units are used.
fn object_text(o: &Map<String, Value>, budget: usize) -> String {
    let mut out = Out::new("{ ");
    let mut first = true;
    for (k, v) in o {
        if out.units >= budget {
            out.push(", …");
            break;
        }
        if !first {
            out.push(", ");
        }
        out.push(k);
        out.push(": ");
        out.push(&nested_text(v));
        first = false;
    }
    if first {
        "{ }".into()
    } else {
        out.push(" }");
        out.s
    }
}

fn array_text(a: &[Value], budget: usize) -> String {
    if a.is_empty() {
        return "[ ]".into();
    }
    let mut out = Out::new(&format!("[{}] ", a.len()));
    for (i, el) in a.iter().enumerate() {
        if out.units >= budget {
            out.push(", …");
            break;
        }
        if i > 0 {
            out.push(", ");
        }
        match (container_kind(el), el) {
            (Some(ContainerKind::Object), Value::Object(o)) => out.push(&object_text(o, budget)),
            _ => out.push(&nested_text(el)),
        }
    }
    out.s
}

/// `YYYY-MM-DD HH:mm` in local time; `offset_minutes(ms)` gives the local UTC offset at that instant.
fn local_date_time(iso: &str, offset_minutes: &dyn Fn(i64) -> i32) -> Option<String> {
    let ms = parse_iso_ms(iso)? as i64;
    let local = ms + i64::from(offset_minutes(ms)) * 60_000;
    let (y, mo, d, h, mi, _, _) = civil_from_ms(local);
    // JS `getFullYear()` is not zero-padded.
    Some(format!("{y}-{mo:02}-{d:02} {h:02}:{mi:02}"))
}

/// Preview with dates shown in UTC. `value: None` = missing field.
pub fn preview_cell(value: Option<&Value>, max: usize) -> CellPreview {
    preview_cell_local(value, max, &|_| 0)
}

/// Preview with dates in local time. The legacy app used the browser's time zone; here the
/// caller supplies `offset_minutes(epoch_ms)` (minutes east of UTC, DST-aware if it likes).
pub fn preview_cell_local(value: Option<&Value>, max: usize, offset_minutes: &dyn Fn(i64) -> i32) -> CellPreview {
    let Some(value) = value else {
        return CellPreview { text: "—".into(), kind: None, title: None, align: Align::Left };
    };
    let kind = bson_type_of(value);
    let mut title = None;
    let (text, too_long) = match value {
        // Strings: never clone a multi-MB value only to clip it.
        Value::String(s) => (clip_utf16(s, max).to_string(), longer_than_utf16(s, max)),
        _ => {
            let t = match value {
                Value::Array(a) => array_text(a, max),
                Value::Object(o) if kind == BsonType::Object => object_text(o, max),
                _ if kind == BsonType::Date => {
                    let iso = date_iso_from_ext(value);
                    let local = iso.as_deref().and_then(|i| local_date_time(i, offset_minutes));
                    title = iso;
                    local.unwrap_or_else(|| describe_value(value).display)
                }
                _ => describe_value(value).display,
            };
            let long = longer_than_utf16(&t, max);
            (t, long)
        }
    };
    let text = if too_long { format!("{}…", clip_utf16(&text, max.saturating_sub(1))) } else { text };
    let align = if kind.is_numeric() { Align::Right } else { Align::Left };
    CellPreview { text, kind: Some(kind), title, align }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn p(v: &Value) -> CellPreview {
        preview_cell(Some(v), DEFAULT_PREVIEW_MAX)
    }

    fn len(s: &str) -> usize {
        utf16_len(s)
    }

    #[test]
    fn object_key_value_pairs() {
        let r = p(&json!({"name": "Lena Fischer", "email": "a@b.c"}));
        assert_eq!(r.text, "{ name: Lena Fischer, email: a@b.c }");
        assert_eq!(r.kind, Some(BsonType::Object));
    }
    #[test]
    fn array_of_objects() {
        let items: Vec<Value> = (0..5).map(|_| json!({"sku": "S", "qty": {"$numberInt": "1"}})).collect();
        let r = p(&Value::Array(items));
        assert!(r.text.starts_with("[5] { sku: S, qty: 1 }"));
        assert_eq!(r.kind, Some(BsonType::Array));
    }
    #[test]
    fn empty_array() {
        assert_eq!(p(&json!([])).text, "[ ]");
    }
    #[test]
    fn nested_containers_collapse() {
        assert_eq!(p(&json!({"a": {"b": 1}, "c": [1]})).text, "{ a: {…}, c: […] }");
    }
    #[test]
    fn object_id_full_hex() {
        let r = p(&json!({"$oid": "652f0a1b2c3d4e5f60718293"}));
        assert_eq!(r.text, "652f0a1b2c3d4e5f60718293");
        assert_eq!(r.kind, Some(BsonType::ObjectId));
    }
    #[test]
    fn date_local_with_iso_title() {
        let v = json!({"$date": {"$numberLong": "1760277720000"}});
        let r = p(&v);
        let b = r.text.as_bytes();
        assert_eq!(r.text.len(), 16, "{}", r.text);
        assert!(b[4] == b'-' && b[7] == b'-' && b[10] == b' ' && b[13] == b':');
        assert_eq!(r.title.as_deref(), Some("2025-10-12T14:02:00.000Z"));
        assert_eq!(r.kind, Some(BsonType::Date));
        // Local offset is applied (here UTC+7).
        assert_eq!(preview_cell_local(Some(&v), 120, &|_| 420).text, "2025-10-12 21:02");
        assert_eq!(r.text, "2025-10-12 14:02");
    }
    #[test]
    fn long_keeps_digits_right_aligned() {
        let r = p(&json!({"$numberLong": "9007199254740993"}));
        assert_eq!(r.text, "9007199254740993");
        assert_eq!(r.align, Align::Right);
    }
    #[test]
    fn decimal_keeps_exact_text() {
        let r = p(&json!({"$numberDecimal": "0.10"}));
        assert_eq!(r.text, "0.10");
        assert_eq!(r.align, Align::Right);
    }
    #[test]
    fn strings_left_aligned() {
        assert_eq!(p(&json!("hi")).align, Align::Left);
    }
    #[test]
    fn null_and_missing() {
        let n = p(&Value::Null);
        assert_eq!((n.text.as_str(), n.kind), ("null", Some(BsonType::Null)));
        let m = preview_cell(None, DEFAULT_PREVIEW_MAX);
        assert_eq!((m.text.as_str(), m.kind), ("—", None));
    }
    #[test]
    fn huge_array_and_deep_nesting_capped_and_fast() {
        let big = Value::Array((0..10_000).map(|i| json!(i)).collect());
        let mut deep = json!(1);
        for _ in 0..50 {
            deep = json!({ "k": deep });
        }
        let t0 = std::time::Instant::now();
        let a = p(&big);
        let b = p(&deep);
        assert!(t0.elapsed().as_millis() < 50);
        assert!(len(&a.text) <= 120);
        assert!(len(&b.text) <= 120);
    }
    #[test]
    fn long_strings_truncated() {
        assert!(len(&p(&json!("x".repeat(500))).text) <= 120);
    }
    /// TS spies on `JSON.stringify`; Rust cannot. The container path never serializes values
    /// (only `nested_text` per key, which clips strings), so we assert output bound and speed.
    #[test]
    fn huge_value_inside_container_is_not_serialized() {
        let big = json!({"blob": "x".repeat(5_000_000), "n": 1});
        let t0 = std::time::Instant::now();
        let r = p(&big);
        assert!(t0.elapsed().as_millis() < 50);
        assert_eq!(r.kind, Some(BsonType::Object));
        assert!(len(&r.text) <= 120);
    }
    /// Rust strings cannot hold lone surrogates, so the check is the UTF-16 length bound plus the exact text.
    #[test]
    fn truncation_never_splits_a_pair() {
        for pad in 115..=122 {
            let t = p(&json!("a".repeat(pad) + &"😀".repeat(5))).text;
            assert!(len(&t) <= 120, "{pad}");
        }
        assert_eq!(p(&json!("a".repeat(118) + "😀zzz")).text, "a".repeat(118) + "…");
    }
    #[test]
    fn nested_long_strings_not_split() {
        let t = preview_cell(Some(&json!({"k": "a".repeat(199) + "😀"})), 1000).text;
        assert_eq!(t, format!("{{ k: {} }}", "a".repeat(199)));
    }
}

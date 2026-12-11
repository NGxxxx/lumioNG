//! Describe and display Canonical Extended JSON values; extract numeric wrapper values.
//! Port of the 0.6.0 `extjson.ts`.
use serde_json::{Map, Value};

use crate::js::{
    clip_utf16, iso_from_ms, js_number_str, js_string, js_to_number, longer_than_utf16, stringify, stringify_pretty,
    utf16_len,
};

/// BSON type of an ExtJSON value. `as_str` gives the legacy TS name (type badges, message keys).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BsonType {
    ObjectId,
    Date,
    Int,
    Long,
    Double,
    Decimal,
    Binary,
    String,
    Bool,
    Null,
    Object,
    Array,
    Unknown,
    Regex,
    Timestamp,
    MinKey,
    MaxKey,
    Code,
    Symbol,
    DbPointer,
    Undefined,
}

impl BsonType {
    pub fn as_str(self) -> &'static str {
        match self {
            BsonType::ObjectId => "objectId",
            BsonType::Date => "date",
            BsonType::Int => "int",
            BsonType::Long => "long",
            BsonType::Double => "double",
            BsonType::Decimal => "decimal",
            BsonType::Binary => "binary",
            BsonType::String => "string",
            BsonType::Bool => "bool",
            BsonType::Null => "null",
            BsonType::Object => "object",
            BsonType::Array => "array",
            BsonType::Unknown => "unknown",
            BsonType::Regex => "regex",
            BsonType::Timestamp => "timestamp",
            BsonType::MinKey => "minKey",
            BsonType::MaxKey => "maxKey",
            BsonType::Code => "code",
            BsonType::Symbol => "symbol",
            BsonType::DbPointer => "dbPointer",
            BsonType::Undefined => "undefined",
        }
    }

    /// `int`/`long`/`double`/`decimal`.
    pub fn is_numeric(self) -> bool {
        matches!(self, BsonType::Int | BsonType::Long | BsonType::Double | BsonType::Decimal)
    }
}

/// Type and one-line display text of a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueInfo {
    pub ty: BsonType,
    pub display: String,
}

const NUMERIC_KEYS: [&str; 4] = ["$numberInt", "$numberLong", "$numberDouble", "$numberDecimal"];

/// Keys that make an object an ExtJSON leaf wrapper rather than a plain container.
const WRAPPER_KEYS: [&str; 15] = [
    "$oid",
    "$date",
    "$numberInt",
    "$numberLong",
    "$numberDouble",
    "$numberDecimal",
    "$binary",
    "$regularExpression",
    "$timestamp",
    "$minKey",
    "$maxKey",
    "$code",
    "$symbol",
    "$dbPointer",
    "$undefined",
];

/// Number from an ExtJSON numeric wrapper or a raw number; `None` when unresolvable (including NaN after parse).
pub fn num_from_ext(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Object(o) => {
            let k = NUMERIC_KEYS.iter().find(|k| o.contains_key(**k))?;
            let n = js_to_number(&js_string(&o[*k]));
            (!n.is_nan()).then_some(n)
        }
        _ => None,
    }
}

/// Resolve `$date` (string form or `{ $date: { $numberLong } }`) to an ISO string; `None` if not `$date`-shaped.
pub fn date_iso_from_ext(v: &Value) -> Option<String> {
    match v.as_object()?.get("$date")? {
        Value::String(s) => Some(s.clone()),
        Value::Object(d) => iso_from_ms(js_to_number(&js_string(d.get("$numberLong")?))),
        _ => None,
    }
}

fn preview_json(v: &Value, max: usize) -> String {
    let s = stringify(v);
    if longer_than_utf16(&s, max) {
        format!("{}…", clip_utf16(&s, max - 1))
    } else {
        s
    }
}

/// Above this length, display text is truncated (display only; Copy/export use the original).
pub const MAX_DISPLAY_LEN: usize = 10_000;

/// Pretty-prints a string whose content is itself a JSON object/array, for read-only display; `None` otherwise.
pub fn nested_json_pretty(s: &str) -> Option<String> {
    let t = s.trim();
    if !t.starts_with('{') && !t.starts_with('[') {
        return None;
    }
    let parsed: Value = serde_json::from_str(t).ok()?;
    matches!(parsed, Value::Object(_) | Value::Array(_)).then(|| stringify_pretty(&parsed))
}

/// Truncate display text to `max` UTF-16 units plus `…`; a no-op under the threshold.
pub fn truncate_for_display(s: &str, max: usize) -> String {
    if longer_than_utf16(s, max) {
        format!("{}…", clip_utf16(s, max))
    } else {
        s.to_string()
    }
}

/// Plain container kind (expandable in a tree); ExtJSON wrappers are leaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerKind {
    Array,
    Object,
}

/// Cheap container check without computing `describe_value`'s display text.
pub fn container_kind(v: &Value) -> Option<ContainerKind> {
    match v {
        Value::Array(_) => Some(ContainerKind::Array),
        Value::Object(o) if !WRAPPER_KEYS.iter().any(|k| o.contains_key(*k)) => Some(ContainerKind::Object),
        _ => None,
    }
}

/// `describe_value(v).ty` without building the display text (no JSON preview of containers).
pub fn bson_type_of(v: &Value) -> BsonType {
    let Value::Object(o) = v else {
        return match v {
            Value::Null => BsonType::Null,
            Value::String(_) => BsonType::String,
            Value::Bool(_) => BsonType::Bool,
            Value::Number(_) => BsonType::Double,
            _ => BsonType::Array,
        };
    };
    // Same precedence as `describe_object`.
    const ORDER: [(&str, BsonType); 15] = [
        ("$oid", BsonType::ObjectId),
        ("$date", BsonType::Date),
        ("$numberInt", BsonType::Int),
        ("$numberLong", BsonType::Long),
        ("$numberDouble", BsonType::Double),
        ("$numberDecimal", BsonType::Decimal),
        ("$binary", BsonType::Binary),
        ("$regularExpression", BsonType::Regex),
        ("$timestamp", BsonType::Timestamp),
        ("$minKey", BsonType::MinKey),
        ("$maxKey", BsonType::MaxKey),
        ("$code", BsonType::Code),
        ("$symbol", BsonType::Symbol),
        ("$dbPointer", BsonType::DbPointer),
        ("$undefined", BsonType::Undefined),
    ];
    ORDER.iter().find(|(k, _)| o.contains_key(*k)).map_or(BsonType::Object, |(_, t)| *t)
}

/// BinData subtype 6 (what CSFLE produces). Port of `csfle.ts` `isEncryptedBinary`.
pub fn is_encrypted_binary(v: &Value) -> bool {
    let Some(sub) = v.get("$binary").and_then(|b| b.get("subType")).and_then(Value::as_str) else {
        return false;
    };
    sub.trim_start_matches('0') == "6"
}

/// Readable one-line summary of a BinData value for the document form's field tree: subtype (with
/// its name), decoded size and the head of the bytes (a UUID in full). Reads at most a few dozen
/// base64 characters, whatever the size. `None` when `v` is not `$binary`.
pub fn binary_summary(v: &Value) -> Option<String> {
    use base64::Engine as _;
    const HEAD_BYTES: usize = 16;
    let b = v.get("$binary")?;
    let b64 = b.get("base64").and_then(Value::as_str).unwrap_or("");
    let sub = b.get("subType").and_then(Value::as_str).unwrap_or("00");
    let code = u8::from_str_radix(sub, 16).ok();
    let name = match code {
        Some(0) => "generic",
        Some(1) => "function",
        Some(2) => "binary (old)",
        Some(3) => "UUID (old)",
        Some(4) => "UUID",
        Some(5) => "MD5",
        Some(6) => "encrypted",
        Some(7) => "compressed column",
        Some(8) => "sensitive",
        Some(9) => "vector",
        Some(0x80..=0xff) => "user defined",
        _ => "",
    };
    let pad = b64.bytes().rev().take_while(|&c| c == b'=').count().min(2);
    let size = (b64.len() / 4 * 3).saturating_sub(pad);
    let label = if code == Some(6) { "Encrypted" } else { "Binary" };
    let mut out = format!("{label} 0x{sub:0>2}");
    if !name.is_empty() {
        out.push(' ');
        out.push_str(name);
    }
    out.push_str(" · ");
    out.push_str(&crate::stats::format_bytes(Some(size as f64)));
    if code == Some(6) || size == 0 {
        return Some(out);
    }
    // Whole 4-char groups only: the head of valid base64 decodes on its own.
    let head = b64.get(..b64.len().min(HEAD_BYTES.div_ceil(3) * 4)).unwrap_or("");
    let Some(bytes) = base64::engine::general_purpose::STANDARD.decode(head).ok().filter(|b| !b.is_empty()) else { return Some(out) };
    out.push_str(" · ");
    if matches!(code, Some(3 | 4)) && size == 16 && bytes.len() == 16 {
        let h: String = bytes.iter().map(|x| format!("{x:02x}")).collect();
        out.push_str(&format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]));
    } else {
        let shown = &bytes[..bytes.len().min(HEAD_BYTES)];
        out.push_str(&shown.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" "));
        if size > shown.len() {
            out.push_str(" …");
        }
    }
    Some(out)
}

fn field_str(o: Option<&Value>, key: &str, default: &str) -> String {
    match o.and_then(|x| x.get(key)) {
        None | Some(Value::Null) => default.to_string(),
        Some(v) => js_string(v),
    }
}

/// Type and display text of an ExtJSON value. Arrays/objects display a 160-char JSON preview.
pub fn describe_value(v: &Value) -> ValueInfo {
    let info = |ty, display: String| ValueInfo { ty, display };
    match v {
        Value::Null => info(BsonType::Null, "null".into()),
        Value::String(s) => info(BsonType::String, s.clone()),
        Value::Bool(b) => info(BsonType::Bool, b.to_string()),
        Value::Number(n) => info(BsonType::Double, js_number_str(n)),
        Value::Array(_) => info(BsonType::Array, preview_json(v, 160)),
        Value::Object(o) => describe_object(v, o),
    }
}

fn describe_object(v: &Value, o: &Map<String, Value>) -> ValueInfo {
    let info = |ty, display: String| ValueInfo { ty, display };
    if let Some(x) = o.get("$oid") {
        return info(BsonType::ObjectId, js_string(x));
    }
    if let Some(d) = o.get("$date") {
        let display = match d {
            Value::String(s) => s.clone(),
            Value::Object(m) if m.contains_key("$numberLong") => {
                // Assumption: JS throws (RangeError) on an unparseable/out-of-range ms here; we fall
                // back to the raw JSON preview instead of failing the whole render.
                iso_from_ms(js_to_number(&js_string(&m["$numberLong"]))).unwrap_or_else(|| preview_json(d, 160))
            }
            _ => preview_json(d, 160),
        };
        return info(BsonType::Date, display);
    }
    for (k, ty) in [
        ("$numberInt", BsonType::Int),
        ("$numberLong", BsonType::Long),
        ("$numberDouble", BsonType::Double),
        ("$numberDecimal", BsonType::Decimal),
    ] {
        if let Some(x) = o.get(k) {
            return info(ty, js_string(x));
        }
    }
    if let Some(b) = o.get("$binary") {
        let len = b.get("base64").and_then(Value::as_str).map_or(0, utf16_len);
        let label = if is_encrypted_binary(v) { "Encrypted" } else { "Binary" };
        return info(BsonType::Binary, format!("{label}({len} b64 chars)"));
    }
    if let Some(r) = o.get("$regularExpression") {
        let r = Some(r);
        return info(BsonType::Regex, format!("/{}/{}", field_str(r, "pattern", ""), field_str(r, "options", "")));
    }
    if let Some(t) = o.get("$timestamp") {
        let t = Some(t);
        return info(BsonType::Timestamp, format!("Timestamp({}, {})", field_str(t, "t", "0"), field_str(t, "i", "0")));
    }
    if o.contains_key("$minKey") {
        return info(BsonType::MinKey, "MinKey()".into());
    }
    if o.contains_key("$maxKey") {
        return info(BsonType::MaxKey, "MaxKey()".into());
    }
    if let Some(c) = o.get("$code") {
        let scope = o.get("$scope").map(|s| format!(" {}", preview_json(s, 160))).unwrap_or_default();
        return info(BsonType::Code, format!("{}{scope}", js_string(c)));
    }
    if let Some(s) = o.get("$symbol") {
        return info(BsonType::Symbol, js_string(s));
    }
    if let Some(p) = o.get("$dbPointer") {
        let id = match p.get("$id") {
            Some(id) if id.get("$oid").is_some() => js_string(&id["$oid"]),
            Some(id) => preview_json(id, 160),
            // Assumption: JS would throw on a missing $id; show "undefined" instead.
            None => "undefined".into(),
        };
        return info(BsonType::DbPointer, format!("DBPointer({}, {id})", field_str(Some(p), "$ref", "")));
    }
    if o.contains_key("$undefined") {
        return info(BsonType::Undefined, "undefined".into());
    }
    info(BsonType::Object, preview_json(v, 160))
}

/// Full clipboard text: containers serialize to complete pretty JSON; leaves copy their display text.
pub fn clipboard_text_of(v: &Value) -> String {
    let info = describe_value(v);
    match info.ty {
        BsonType::Object | BsonType::Array => stringify_pretty(v),
        _ => info.display,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn binary_summary_names_the_subtype_size_and_head() {
        let bin = |b64: &str, sub: &str| json!({"$binary": {"base64": b64, "subType": sub}});
        assert_eq!(binary_summary(&bin("AQIDBA==", "00")).unwrap(), "Binary 0x00 generic · 4 B · 01 02 03 04");
        assert_eq!(
            binary_summary(&bin("EjRWeJASNFZ4kBI0VniQEg==", "04")).unwrap(),
            "Binary 0x04 UUID · 16 B · 12345678-9012-3456-7890-123456789012"
        );
        assert_eq!(binary_summary(&bin("", "00")).unwrap(), "Binary 0x00 generic · 0 B");
        assert_eq!(binary_summary(&bin("AQID", "6")).unwrap(), "Encrypted 0x06 encrypted · 3 B", "ciphertext shows no bytes");
        assert_eq!(binary_summary(&bin("AQID", "80")).unwrap(), "Binary 0x80 user defined · 3 B · 01 02 03");
        assert_eq!(binary_summary(&json!("x")), None);
    }

    #[test]
    fn binary_summary_reads_only_the_head_of_a_large_value() {
        use base64::Engine as _;
        let raw: Vec<u8> = (0..3 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
        let s = binary_summary(&json!({"$binary": {"base64": b64, "subType": "00"}})).unwrap();
        assert_eq!(s, "Binary 0x00 generic · 3.0 MB · 00 01 02 03 04 05 06 07 08 09 0a 0b 0c 0d 0e 0f …");
    }

    // describe("truncateForDisplay")
    #[test]
    fn truncate_leaves_short_text_unchanged() {
        assert_eq!(truncate_for_display("hello", MAX_DISPLAY_LEN), "hello");
    }
    #[test]
    fn truncate_over_threshold_appends_ellipsis() {
        let out = truncate_for_display(&"x".repeat(MAX_DISPLAY_LEN + 1000), MAX_DISPLAY_LEN);
        assert_eq!(utf16_len(&out), MAX_DISPLAY_LEN + 1);
        assert!(out.ends_with('…'));
    }
    #[test]
    fn truncate_16mb_string_to_threshold() {
        let out = truncate_for_display(&"x".repeat(16 * 1024 * 1024), MAX_DISPLAY_LEN);
        assert_eq!(utf16_len(&out), MAX_DISPLAY_LEN + 1);
    }

    // describe("numFromExt")
    #[test]
    fn num_raw_number() {
        assert_eq!(num_from_ext(&json!(42)), Some(42.0));
    }
    #[test]
    fn num_int() {
        assert_eq!(num_from_ext(&json!({"$numberInt": "7"})), Some(7.0));
    }
    #[test]
    fn num_long() {
        assert_eq!(num_from_ext(&json!({"$numberLong": "1500"})), Some(1500.0));
    }
    #[test]
    fn num_double() {
        assert_eq!(num_from_ext(&json!({"$numberDouble": "1.5"})), Some(1.5));
    }
    #[test]
    fn num_decimal() {
        assert_eq!(num_from_ext(&json!({"$numberDecimal": "9.99"})), Some(9.99));
    }
    #[test]
    fn num_non_numeric_is_none() {
        // JS `undefined` has no JSON equivalent; Null stands in for it.
        assert_eq!(num_from_ext(&Value::Null), None);
        assert_eq!(num_from_ext(&json!("abc")), None);
        assert_eq!(num_from_ext(&json!({"foo": 1})), None);
    }
    #[test]
    fn num_nan_guard() {
        assert_eq!(num_from_ext(&json!({"$numberInt": "abc"})), None);
        assert_eq!(num_from_ext(&json!({"$numberDouble": "x"})), None);
    }

    // describe("dateIsoFromExt")
    #[test]
    fn date_canonical_form() {
        assert_eq!(
            date_iso_from_ext(&json!({"$date": {"$numberLong": "1700000000000"}})).as_deref(),
            Some("2023-11-14T22:13:20.000Z")
        );
    }
    #[test]
    fn date_relaxed_form() {
        assert_eq!(
            date_iso_from_ext(&json!({"$date": "2024-01-15T09:30:00.000Z"})).as_deref(),
            Some("2024-01-15T09:30:00.000Z")
        );
    }
    #[test]
    fn date_non_date_is_none() {
        assert_eq!(date_iso_from_ext(&json!({"foo": 1})), None);
        assert_eq!(date_iso_from_ext(&Value::Null), None);
        assert_eq!(date_iso_from_ext(&json!("not a date")), None);
    }
    #[test]
    fn date_unparseable_long_is_none() {
        assert_eq!(date_iso_from_ext(&json!({"$date": {"$numberLong": "not-a-number"}})), None);
    }

    // describe("describeValue")
    #[test]
    fn describe_object_id() {
        let r = describe_value(&json!({"$oid": "507f1f77bcf86cd799439011"}));
        assert_eq!(r.ty, BsonType::ObjectId);
        assert_eq!(r.display, "507f1f77bcf86cd799439011");
    }
    #[test]
    fn describe_date_iso_string() {
        let r = describe_value(&json!({"$date": "2023-11-14T22:13:20Z"}));
        assert_eq!(r.ty, BsonType::Date);
        assert!(r.display.contains("2023"));
    }
    #[test]
    fn describe_date_number_long() {
        assert_eq!(describe_value(&json!({"$date": {"$numberLong": "1700000000000"}})).ty, BsonType::Date);
    }
    #[test]
    fn describe_int() {
        let r = describe_value(&json!({"$numberInt": "42"}));
        assert_eq!((r.ty, r.display.as_str()), (BsonType::Int, "42"));
    }
    #[test]
    fn describe_long() {
        let r = describe_value(&json!({"$numberLong": "9000000000"}));
        assert_eq!((r.ty, r.display.as_str()), (BsonType::Long, "9000000000"));
    }
    #[test]
    fn describe_double() {
        let r = describe_value(&json!({"$numberDouble": "3.14"}));
        assert_eq!((r.ty, r.display.as_str()), (BsonType::Double, "3.14"));
    }
    #[test]
    fn describe_decimal() {
        let r = describe_value(&json!({"$numberDecimal": "123.45"}));
        assert_eq!((r.ty, r.display.as_str()), (BsonType::Decimal, "123.45"));
    }
    #[test]
    fn describe_binary() {
        assert_eq!(describe_value(&json!({"$binary": {"base64": "AQIDBA==", "subType": "00"}})).ty, BsonType::Binary);
    }
    #[test]
    fn describe_regex() {
        let r = describe_value(&json!({"$regularExpression": {"pattern": "^a.*z$", "options": "im"}}));
        assert_eq!((r.ty, r.display.as_str()), (BsonType::Regex, "/^a.*z$/im"));
    }
    #[test]
    fn describe_timestamp() {
        let r = describe_value(&json!({"$timestamp": {"t": 1700000000, "i": 5}}));
        assert_eq!((r.ty, r.display.as_str()), (BsonType::Timestamp, "Timestamp(1700000000, 5)"));
    }
    #[test]
    fn describe_min_max_key() {
        assert_eq!(describe_value(&json!({"$minKey": 1})), ValueInfo { ty: BsonType::MinKey, display: "MinKey()".into() });
        assert_eq!(describe_value(&json!({"$maxKey": 1})), ValueInfo { ty: BsonType::MaxKey, display: "MaxKey()".into() });
    }
    #[test]
    fn describe_code_with_and_without_scope() {
        assert_eq!(
            describe_value(&json!({"$code": "function() {}"})),
            ValueInfo { ty: BsonType::Code, display: "function() {}".into() }
        );
        let w = describe_value(&json!({"$code": "function() {}", "$scope": {"x": 1}}));
        assert_eq!(w.ty, BsonType::Code);
        assert!(w.display.contains("function() {}"));
        assert!(w.display.contains("\"x\""));
    }
    #[test]
    fn describe_symbol() {
        let r = describe_value(&json!({"$symbol": "mySymbol"}));
        assert_eq!((r.ty, r.display.as_str()), (BsonType::Symbol, "mySymbol"));
    }
    #[test]
    fn describe_db_pointer() {
        let r = describe_value(&json!({"$dbPointer": {"$ref": "coll", "$id": {"$oid": "507f1f77bcf86cd799439011"}}}));
        assert_eq!((r.ty, r.display.as_str()), (BsonType::DbPointer, "DBPointer(coll, 507f1f77bcf86cd799439011)"));
    }
    #[test]
    fn describe_undefined() {
        let r = describe_value(&json!({"$undefined": true}));
        assert_eq!((r.ty, r.display.as_str()), (BsonType::Undefined, "undefined"));
    }
    #[test]
    fn describe_plain_string() {
        let r = describe_value(&json!("hello"));
        assert_eq!((r.ty, r.display.as_str()), (BsonType::String, "hello"));
    }
    #[test]
    fn describe_bool_and_null() {
        assert_eq!(describe_value(&json!(true)).ty, BsonType::Bool);
        assert_eq!(describe_value(&Value::Null).ty, BsonType::Null);
    }
    #[test]
    fn describe_nested_object_preview() {
        let r = describe_value(&json!({"name": "a", "age": {"$numberInt": "30"}}));
        assert_eq!(r.ty, BsonType::Object);
        assert!(r.display.starts_with('{'));
    }
    #[test]
    fn describe_array_preview() {
        let r = describe_value(&json!([1, 2, 3]));
        assert_eq!(r.ty, BsonType::Array);
        assert!(r.display.starts_with('['));
    }

    // describe("containerKind")
    #[test]
    fn container_kind_wrappers_are_leaves() {
        for v in [
            json!({"$oid": "507f1f77bcf86cd799439011"}),
            json!({"$binary": {"base64": "AQ==", "subType": "00"}}),
            json!({"$regularExpression": {"pattern": "a", "options": ""}}),
            json!({"$timestamp": {"t": 1, "i": 1}}),
            json!({"$minKey": 1}),
            json!({"$maxKey": 1}),
            json!({"$code": "function() {}"}),
            json!({"$symbol": "s"}),
            json!({"$dbPointer": {"$ref": "c", "$id": {"$oid": "507f1f77bcf86cd799439011"}}}),
            json!({"$undefined": true}),
        ] {
            assert_eq!(container_kind(&v), None, "{v}");
        }
    }
    #[test]
    fn container_kind_plain_containers() {
        assert_eq!(container_kind(&json!({"a": 1})), Some(ContainerKind::Object));
        assert_eq!(container_kind(&json!([1, 2])), Some(ContainerKind::Array));
        assert_eq!(container_kind(&json!("hello")), None);
    }

    // describe("nestedJsonPretty")
    #[test]
    fn nested_json_array() {
        let s = r#"[{"id":"8185","name":"Samac maintain"}]"#;
        assert_eq!(nested_json_pretty(s), Some(stringify_pretty(&serde_json::from_str(s).unwrap())));
    }
    #[test]
    fn nested_json_object() {
        let s = r#"{"a":1,"b":[1,2]}"#;
        assert_eq!(nested_json_pretty(s).as_deref(), Some("{\n  \"a\": 1,\n  \"b\": [\n    1,\n    2\n  ]\n}"));
    }
    #[test]
    fn nested_json_plain_string() {
        assert_eq!(nested_json_pretty("hello world"), None);
    }
    #[test]
    fn nested_json_primitives() {
        assert_eq!(nested_json_pretty("123"), None);
        assert_eq!(nested_json_pretty("true"), None);
        assert_eq!(nested_json_pretty("\"quoted\""), None);
    }
    #[test]
    fn nested_json_malformed() {
        assert_eq!(nested_json_pretty("[1, 2,"), None);
    }

    // describe("clipboardTextOf")
    #[test]
    fn clipboard_containers_full() {
        let big = json!({"a": "x".repeat(200), "b": [1, 2, 3]});
        let text = clipboard_text_of(&big);
        assert_eq!(text, stringify_pretty(&big));
        assert!(text.contains(&"x".repeat(200)));
    }
    #[test]
    fn clipboard_leaves_use_display() {
        assert_eq!(clipboard_text_of(&json!({"$oid": "aabbcc"})), "aabbcc");
        assert_eq!(clipboard_text_of(&json!("hi")), "hi");
        assert_eq!(clipboard_text_of(&Value::Null), "null");
    }

    #[test]
    fn bson_type_of_matches_describe_value() {
        for v in [
            json!(null),
            json!("s"),
            json!(true),
            json!(1.5),
            json!([1]),
            json!({"a": 1}),
            json!({"$oid": "x"}),
            json!({"$date": "2020-01-01T00:00:00Z"}),
            json!({"$numberInt": "1"}),
            json!({"$numberLong": "1"}),
            json!({"$numberDouble": "1"}),
            json!({"$numberDecimal": "1"}),
            json!({"$binary": {"base64": "", "subType": "00"}}),
            json!({"$regularExpression": {"pattern": "", "options": ""}}),
            json!({"$timestamp": {"t": 1, "i": 1}}),
            json!({"$minKey": 1}),
            json!({"$maxKey": 1}),
            json!({"$code": "x", "$scope": {}}),
            json!({"$symbol": "s"}),
            json!({"$dbPointer": {"$ref": "c", "$id": {"$oid": "x"}}}),
            json!({"$undefined": true}),
        ] {
            assert_eq!(bson_type_of(&v), describe_value(&v).ty, "{v}");
        }
    }

    #[test]
    fn encrypted_binary_label() {
        let r = describe_value(&json!({"$binary": {"base64": "AQID", "subType": "06"}}));
        assert_eq!(r.display, "Encrypted(4 b64 chars)");
    }
}

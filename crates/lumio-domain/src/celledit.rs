//! Inline-cell editing: editability, raw text, typed value rebuild, `$set` update, immutable
//! dot-path set. Port of `celledit.ts`.
use serde_json::{json, Map, Value};

pub use crate::bsonnum::RebuildResult;
/// Raw text to seed the input when starting an edit (defined in `bsontree`).
pub use crate::bsontree::edit_text_of;
use crate::bsonnum::{rebuild_number, NumericKind};
use crate::doc::Doc;
use crate::extjson::{bson_type_of, BsonType};
use crate::js_compat::{js_number_value, js_to_number, longer_than_utf16, stringify, stringify_pretty, utf16_len};

fn numeric_kind(value: &Value) -> Option<NumericKind> {
    let o = value.as_object()?;
    [
        ("$numberInt", NumericKind::Int),
        ("$numberLong", NumericKind::Long),
        ("$numberDouble", NumericKind::Double),
        ("$numberDecimal", NumericKind::Decimal),
    ]
    .into_iter()
    .find(|(k, _)| o.contains_key(*k))
    .map(|(_, kind)| kind)
}

/// Above this length (UTF-16 units) a single-line input is too slow per keystroke; such strings use the modal.
pub const MAX_INLINE_EDIT_LEN: usize = 5000;

/// Whether a cell can be edited inline; `_id`, non-scalar types and oversized strings cannot.
pub fn is_inline_editable(key: &str, value: &Value) -> bool {
    if key == "_id" {
        return false;
    }
    match value {
        Value::String(s) => !longer_than_utf16(s, MAX_INLINE_EDIT_LEN),
        Value::Bool(_) | Value::Number(_) => true,
        _ => numeric_kind(value).is_some(),
    }
}

/// Whether a cell is edited in the modal: a plain object/array, or an oversized string.
pub fn is_modal_editable(key: &str, value: &Value) -> bool {
    if key == "_id" {
        return false;
    }
    match value {
        Value::String(s) => longer_than_utf16(s, MAX_INLINE_EDIT_LEN),
        _ => matches!(bson_type_of(value), BsonType::Object | BsonType::Array),
    }
}

/// Parse arbitrary JSON for the object/array modal (the shape may change, e.g. object → array).
pub fn rebuild_json_value(text: &str) -> RebuildResult {
    serde_json::from_str(text).map_err(|_| "err_json_invalid")
}

/// Above this compact length, skip pretty-printing (roughly doubles size/CPU).
const MODAL_PRETTY_PRINT_CAP: usize = 200_000;

/// Modal seed text: a raw string as-is; objects/arrays pretty-printed (compact when huge).
pub fn seed_modal_edit_text(value: &Value) -> String {
    if let Value::String(s) = value {
        return s.clone();
    }
    let compact = stringify(value);
    if utf16_len(&compact) > MODAL_PRETTY_PRINT_CAP {
        compact
    } else {
        stringify_pretty(value)
    }
}

/// Modal commit: a string original commits the literal text; otherwise the text is parsed as JSON.
pub fn commit_modal_value(original: &Value, text: &str) -> RebuildResult {
    if original.is_string() {
        return Ok(Value::String(text.to_string()));
    }
    rebuild_json_value(text)
}

/// Rebuild a value with the same BSON type as `original` from user text.
pub fn rebuild_value(original: &Value, text: &str) -> RebuildResult {
    match original {
        Value::String(_) => Ok(Value::String(text.to_string())),
        Value::Bool(_) => match text {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => Err("err_bool_invalid"),
        },
        Value::Number(_) => {
            let n = js_to_number(text);
            if text.trim().is_empty() || !n.is_finite() {
                return Err("err_number_invalid");
            }
            Ok(js_number_value(n))
        }
        _ => match numeric_kind(original) {
            Some(kind) => rebuild_number(kind, text.trim(), false),
            None => Err("err_inline_unsupported"),
        },
    }
}

/// `{"$set":{key: value}}` (a dotted key addresses nested paths natively in MongoDB).
pub fn build_set_update(key: &str, value: &Value) -> String {
    stringify(&json!({ "$set": { key: value } }))
}

/// Immutably set a dot-path, cloning each object along the way; missing or non-object
/// intermediates (arrays included) become new objects.
pub fn set_by_path(doc: &Doc, path: &str, value: Value) -> Doc {
    let mut out = doc.clone();
    match path.split_once('.') {
        None => {
            out.insert(path.to_string(), value);
        }
        Some((key, rest)) => {
            let child = match doc.get(key) {
                Some(Value::Object(o)) => o.clone(),
                _ => Map::new(),
            };
            out.insert(key.to_string(), Value::Object(set_by_path(&child, rest, value)));
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::approx_constant)]
mod tests {
    use super::*;

    fn doc(v: Value) -> Doc {
        v.as_object().unwrap().clone()
    }

    // isInlineEditable
    #[test]
    fn inline_false_for_id() {
        assert!(!is_inline_editable("_id", &json!("abc")));
    }
    #[test]
    fn inline_true_for_scalars_and_numeric_wrappers() {
        for v in [
            json!("hello"),
            json!(true),
            json!(3.14),
            json!({"$numberInt": "2"}),
            json!({"$numberLong": "9000000000"}),
            json!({"$numberDouble": "3.14"}),
            json!({"$numberDecimal": "123.45"}),
        ] {
            assert!(is_inline_editable("a", &v), "{v}");
        }
    }
    #[test]
    fn inline_false_for_other_types() {
        for v in [
            json!({"$oid": "507f1f77bcf86cd799439011"}),
            json!({"$date": "2020-01-01T00:00:00Z"}),
            json!({"$binary": {"base64": "AA==", "subType": "00"}}),
            json!({"x": 1}),
            json!([1, 2]),
            Value::Null,
        ] {
            assert!(!is_inline_editable("a", &v), "{v}");
        }
    }
    #[test]
    fn inline_false_over_length_cap() {
        assert!(is_inline_editable("a", &json!("x".repeat(5000))));
        assert!(!is_inline_editable("a", &json!("x".repeat(5001))));
    }

    // editTextOf
    #[test]
    fn edit_text_of_each_type() {
        assert_eq!(edit_text_of(&json!("hi")), "hi");
        assert_eq!(edit_text_of(&json!(true)), "true");
        assert_eq!(edit_text_of(&json!(3.14)), "3.14");
        assert_eq!(edit_text_of(&json!({"$numberInt": "2"})), "2");
        assert_eq!(edit_text_of(&json!({"$numberLong": "9000000000"})), "9000000000");
        assert_eq!(edit_text_of(&json!({"$numberDouble": "3.14"})), "3.14");
        assert_eq!(edit_text_of(&json!({"$numberDecimal": "123.45"})), "123.45");
    }

    // rebuildValue round-trip
    /// TS generates one `it` per case (7); here one test loops over the same 7 cases.
    #[test]
    fn rebuild_round_trip_preserves_type() {
        for original in [
            json!("hello"),
            json!(true),
            json!(false),
            json!({"$numberInt": "2"}),
            json!({"$numberLong": "9000000000"}),
            json!({"$numberDouble": "3.14"}),
            json!({"$numberDecimal": "123.45"}),
        ] {
            assert_eq!(rebuild_value(&original, &edit_text_of(&original)), Ok(original.clone()), "{original}");
        }
    }
    #[test]
    fn rebuild_int_new_value() {
        assert_eq!(rebuild_value(&json!({"$numberInt": "2"}), "5"), Ok(json!({"$numberInt": "5"})));
    }
    #[test]
    fn rebuild_replaces_string() {
        assert_eq!(rebuild_value(&json!("a"), "b"), Ok(json!("b")));
    }

    // rebuildValue type errors
    #[test]
    fn rebuild_int_non_numeric() {
        assert!(rebuild_value(&json!({"$numberInt": "2"}), "abc").is_err());
    }
    #[test]
    fn rebuild_int_out_of_range() {
        assert!(rebuild_value(&json!({"$numberInt": "2"}), "3000000000").is_err());
    }
    #[test]
    fn rebuild_bool_other() {
        assert!(rebuild_value(&json!(true), "yes").is_err());
    }
    #[test]
    fn rebuild_decimal_bad() {
        assert!(rebuild_value(&json!({"$numberDecimal": "1.0"}), "1.2.3").is_err());
    }
    #[test]
    fn rebuild_int_min() {
        assert_eq!(rebuild_value(&json!({"$numberInt": "0"}), "-2147483648"), Ok(json!({"$numberInt": "-2147483648"})));
    }
    #[test]
    fn rebuild_long_overflow() {
        assert!(rebuild_value(&json!({"$numberLong": "1"}), "99999999999999999999999").is_err());
    }

    // isModalEditable
    #[test]
    fn modal_true_for_containers() {
        assert!(is_modal_editable("a", &json!({"x": 1})));
        assert!(is_modal_editable("a", &json!([1, 2, 3])));
    }
    #[test]
    fn modal_false_for_id() {
        assert!(!is_modal_editable("_id", &json!({"$oid": "507f1f77bcf86cd799439011"})));
    }
    #[test]
    fn modal_false_for_wrappers() {
        for v in [
            json!({"$oid": "507f1f77bcf86cd799439011"}),
            json!({"$date": "2020-01-01T00:00:00Z"}),
            json!({"$binary": {"base64": "AA==", "subType": "00"}}),
            json!({"$numberDecimal": "1.5"}),
        ] {
            assert!(!is_modal_editable("a", &v), "{v}");
        }
    }
    #[test]
    fn modal_false_for_short_scalars() {
        assert!(!is_modal_editable("a", &json!("hello")));
        assert!(!is_modal_editable("a", &json!(42)));
        assert!(!is_modal_editable("a", &Value::Null));
    }
    #[test]
    fn modal_true_for_oversized_string() {
        assert!(!is_modal_editable("a", &json!("x".repeat(5000))));
        assert!(is_modal_editable("a", &json!("x".repeat(5001))));
    }
    #[test]
    fn modal_false_for_id_long_string() {
        assert!(!is_modal_editable("_id", &json!("x".repeat(5001))));
    }

    // seedModalEditText
    #[test]
    fn seed_string_as_is() {
        assert_eq!(seed_modal_edit_text(&json!("he said \"hi\"")), "he said \"hi\"");
    }
    #[test]
    fn seed_pretty_prints() {
        assert_eq!(seed_modal_edit_text(&json!({"a": 1})), "{\n  \"a\": 1\n}");
    }
    #[test]
    fn seed_compact_above_cap() {
        let big = json!({"a": "x".repeat(250_000)});
        assert_eq!(seed_modal_edit_text(&big), stringify(&big));
    }

    // commitModalValue
    #[test]
    fn commit_string_literal() {
        assert_eq!(
            commit_modal_value(&json!("x".repeat(5001)), "raw \"text\" with quotes"),
            Ok(json!("raw \"text\" with quotes"))
        );
    }
    #[test]
    fn commit_parses_json() {
        assert_eq!(commit_modal_value(&json!({"a": 1}), r#"{"a":2}"#), Ok(json!({"a": 2})));
    }
    #[test]
    fn commit_malformed() {
        assert!(commit_modal_value(&json!({"a": 1}), "{bad").is_err());
    }

    // rebuildJsonValue
    #[test]
    fn json_object() {
        assert_eq!(rebuild_json_value(r#"{"a":1}"#), Ok(json!({"a": 1})));
    }
    #[test]
    fn json_array() {
        assert_eq!(rebuild_json_value("[1,2,3]"), Ok(json!([1, 2, 3])));
    }
    #[test]
    fn json_shape_change() {
        assert_eq!(rebuild_json_value("[1]"), Ok(json!([1])));
    }
    #[test]
    fn json_malformed() {
        assert!(rebuild_json_value("{bad").is_err());
    }

    // buildSetUpdate
    #[test]
    fn set_scalar() {
        assert_eq!(build_set_update("name", &json!("Z")), r#"{"$set":{"name":"Z"}}"#);
        assert_eq!(build_set_update("ok", &json!(true)), r#"{"$set":{"ok":true}}"#);
        assert_eq!(build_set_update("n", &json!(3.14)), r#"{"$set":{"n":3.14}}"#);
    }
    #[test]
    fn set_numeric_wrapper() {
        assert_eq!(
            build_set_update("n", &json!({"$numberLong": "9000000000"})),
            r#"{"$set":{"n":{"$numberLong":"9000000000"}}}"#
        );
    }
    #[test]
    fn set_dotted_key() {
        assert_eq!(build_set_update("address.city", &json!("Hanoi")), r#"{"$set":{"address.city":"Hanoi"}}"#);
    }

    // setByPath
    #[test]
    fn set_top_level() {
        assert_eq!(set_by_path(&doc(json!({"a": 1, "b": 2})), "a", json!(9)), doc(json!({"a": 9, "b": 2})));
    }
    #[test]
    fn set_nested_keeps_siblings() {
        let d = doc(json!({"address": {"city": "Hue", "zip": "1000"}, "name": "x"}));
        assert_eq!(
            set_by_path(&d, "address.city", json!("Hanoi")),
            doc(json!({"address": {"city": "Hanoi", "zip": "1000"}, "name": "x"}))
        );
    }
    #[test]
    fn set_deep() {
        let d = doc(json!({"a": {"b": {"c": 1, "d": 2}}}));
        assert_eq!(set_by_path(&d, "a.b.c", json!(99)), doc(json!({"a": {"b": {"c": 99, "d": 2}}})));
    }
    #[test]
    fn set_creates_intermediates() {
        assert_eq!(set_by_path(&Doc::new(), "a.b", json!(1)), doc(json!({"a": {"b": 1}})));
    }
    /// Rust borrows make mutation of the input impossible; this checks the original is unchanged.
    #[test]
    fn set_does_not_mutate() {
        let d = doc(json!({"address": {"city": "Hue"}}));
        let next = set_by_path(&d, "address.city", json!("Hanoi"));
        assert_eq!(d, doc(json!({"address": {"city": "Hue"}})));
        assert_ne!(next, d);
    }
}

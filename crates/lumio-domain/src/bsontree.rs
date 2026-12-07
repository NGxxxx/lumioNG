//! Tree-editor helpers: leaf types, raw-text extraction, value rebuild, field validation.
//! Port of `bsontree.ts`.
use serde_json::{json, Value};

use crate::bsonnum::{rebuild_number, NumericKind, RebuildResult};
use crate::extjson::{bson_type_of, BsonType};
use crate::js_compat::{iso_from_ms, js_number_str, js_string, js_to_number, parse_iso_ms};

/// Leaf types that have a dedicated input cell in the tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeafInputType {
    String,
    Bool,
    Int,
    Long,
    Double,
    Decimal,
    Date,
    ObjectId,
}

/// Types available when adding a new field or element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddableType {
    Leaf(LeafInputType),
    Null,
    Object,
    Array,
}

/// Order shown in the "add field" type picker.
pub const ADDABLE_TYPES: [AddableType; 11] = [
    AddableType::Leaf(LeafInputType::String),
    AddableType::Leaf(LeafInputType::Int),
    AddableType::Leaf(LeafInputType::Long),
    AddableType::Leaf(LeafInputType::Double),
    AddableType::Leaf(LeafInputType::Decimal),
    AddableType::Leaf(LeafInputType::Bool),
    AddableType::Leaf(LeafInputType::Date),
    AddableType::Leaf(LeafInputType::ObjectId),
    AddableType::Null,
    AddableType::Object,
    AddableType::Array,
];

impl AddableType {
    /// Legacy TS name (`"objectId"`, `"null"`…).
    pub fn as_str(self) -> &'static str {
        match self {
            AddableType::Leaf(l) => l.bson_type().as_str(),
            AddableType::Null => "null",
            AddableType::Object => "object",
            AddableType::Array => "array",
        }
    }
}

impl LeafInputType {
    pub fn bson_type(self) -> BsonType {
        match self {
            LeafInputType::String => BsonType::String,
            LeafInputType::Bool => BsonType::Bool,
            LeafInputType::Int => BsonType::Int,
            LeafInputType::Long => BsonType::Long,
            LeafInputType::Double => BsonType::Double,
            LeafInputType::Decimal => BsonType::Decimal,
            LeafInputType::Date => BsonType::Date,
            LeafInputType::ObjectId => BsonType::ObjectId,
        }
    }

    /// The input type for a BSON type; `None` for types without an input cell.
    pub fn from_bson(t: BsonType) -> Option<Self> {
        Some(match t {
            BsonType::String => LeafInputType::String,
            BsonType::Bool => LeafInputType::Bool,
            BsonType::Int => LeafInputType::Int,
            BsonType::Long => LeafInputType::Long,
            BsonType::Double => LeafInputType::Double,
            BsonType::Decimal => LeafInputType::Decimal,
            BsonType::Date => LeafInputType::Date,
            BsonType::ObjectId => LeafInputType::ObjectId,
            _ => return None,
        })
    }
}

/// Whether the type has an editable input cell (binary/null/object/array/unknown: false).
pub fn has_input(t: BsonType) -> bool {
    LeafInputType::from_bson(t).is_some()
}

/// Raw text to load into the input when rendering a leaf cell ("" for non-leaf types).
pub fn edit_text_of(value: &Value) -> String {
    let field = |k: &str| value.get(k).map(js_string).unwrap_or_else(|| "undefined".into());
    match bson_type_of(value) {
        BsonType::String => value.as_str().unwrap_or_default().to_string(),
        BsonType::Bool => if value.as_bool() == Some(true) { "true" } else { "false" }.into(),
        BsonType::Int => field("$numberInt"),
        BsonType::Long => field("$numberLong"),
        BsonType::Double => match value {
            Value::Number(n) => js_number_str(n),
            _ => field("$numberDouble"),
        },
        BsonType::Decimal => field("$numberDecimal"),
        BsonType::ObjectId => field("$oid"),
        BsonType::Date => match &value["$date"] {
            Value::String(s) => s.clone(),
            // ASSUMPTION: JS throws on an invalid ms; an empty input is shown instead.
            Value::Object(d) if d.contains_key("$numberLong") => {
                iso_from_ms(js_to_number(&js_string(&d["$numberLong"]))).unwrap_or_default()
            }
            _ => String::new(),
        },
        _ => String::new(),
    }
}

/// Rebuild an ExtJSON value of `ty` from user text (superset of `celledit::rebuild_value`: also date/objectId).
pub fn rebuild_leaf(ty: LeafInputType, text: &str, prefer_bare: bool) -> RebuildResult {
    let t = text.trim();
    match ty {
        LeafInputType::String => Ok(Value::String(text.to_string())),
        LeafInputType::Bool => match t {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => Err("err_bool_invalid"),
        },
        LeafInputType::Int => rebuild_number(NumericKind::Int, t, prefer_bare),
        LeafInputType::Long => rebuild_number(NumericKind::Long, t, prefer_bare),
        LeafInputType::Double => rebuild_number(NumericKind::Double, t, prefer_bare),
        LeafInputType::Decimal => rebuild_number(NumericKind::Decimal, t, prefer_bare),
        LeafInputType::Date => {
            let b = t.as_bytes();
            let shape = b.len() >= 10
                && b[4] == b'-'
                && b[7] == b'-'
                && [0, 1, 2, 3, 5, 6, 8, 9].iter().all(|&i| b[i].is_ascii_digit());
            if !shape {
                return Err("err_date_invalid");
            }
            let ms = parse_iso_ms(t).ok_or("err_date_invalid")?;
            Ok(json!({ "$date": { "$numberLong": (ms as i64).to_string() } }))
        }
        LeafInputType::ObjectId => {
            if t.len() != 24 || !t.bytes().all(|c| c.is_ascii_hexdigit()) {
                return Err("err_objectid_invalid");
            }
            Ok(json!({ "$oid": t }))
        }
    }
}

/// Validate a new field name; returns a message key or `None` when valid.
pub fn validate_new_field_name<S: AsRef<str>>(name: &str, existing_keys: &[S]) -> Option<&'static str> {
    let n = name.trim();
    if n.is_empty() {
        return Some("err_field_name_empty");
    }
    if existing_keys.iter().any(|k| k.as_ref() == n) {
        return Some("err_field_name_duplicate");
    }
    None
}

/// Typed empty value for a new field/element (deterministic — no current time).
pub fn empty_value(ty: AddableType) -> Value {
    match ty {
        AddableType::Leaf(l) => match l {
            LeafInputType::String => json!(""),
            LeafInputType::Int => json!({"$numberInt": "0"}),
            LeafInputType::Long => json!({"$numberLong": "0"}),
            LeafInputType::Double => json!({"$numberDouble": "0"}),
            LeafInputType::Decimal => json!({"$numberDecimal": "0"}),
            LeafInputType::Bool => json!(false),
            LeafInputType::Date => json!({"$date": {"$numberLong": "0"}}),
            LeafInputType::ObjectId => json!({"$oid": "000000000000000000000000"}),
        },
        AddableType::Null => Value::Null,
        AddableType::Object => json!({}),
        AddableType::Array => json!([]),
    }
}

#[cfg(test)]
#[allow(clippy::approx_constant)]
mod tests {
    use super::*;
    use LeafInputType as L;

    #[test]
    fn has_input_by_type() {
        for t in [
            BsonType::String,
            BsonType::Bool,
            BsonType::Int,
            BsonType::Long,
            BsonType::Double,
            BsonType::Decimal,
            BsonType::Date,
            BsonType::ObjectId,
        ] {
            assert!(has_input(t));
        }
        for t in [BsonType::Binary, BsonType::Null, BsonType::Object, BsonType::Array, BsonType::Unknown] {
            assert!(!has_input(t));
        }
    }

    #[test]
    fn edit_text_of_each_leaf_type() {
        assert_eq!(edit_text_of(&json!("hi")), "hi");
        assert_eq!(edit_text_of(&json!(true)), "true");
        assert_eq!(edit_text_of(&json!(false)), "false");
        assert_eq!(edit_text_of(&json!({"$numberInt": "2"})), "2");
        assert_eq!(edit_text_of(&json!({"$numberLong": "9000000000"})), "9000000000");
        assert_eq!(edit_text_of(&json!({"$numberDouble": "3.14"})), "3.14");
        assert_eq!(edit_text_of(&json!({"$numberDecimal": "123.45"})), "123.45");
        assert_eq!(edit_text_of(&json!({"$oid": "507f1f77bcf86cd799439011"})), "507f1f77bcf86cd799439011");
        assert_eq!(edit_text_of(&json!({"$date": {"$numberLong": "0"}})), "1970-01-01T00:00:00.000Z");
        assert_eq!(edit_text_of(&json!({"$date": "2024-01-15T09:30:00Z"})), "2024-01-15T09:30:00Z");
        assert_eq!(edit_text_of(&json!(3.14)), "3.14");
    }

    /// TS generates one `it` per case (9); here one test loops over the same 9 cases.
    #[test]
    fn rebuild_leaf_round_trip_preserves_type() {
        let cases = [
            (L::String, json!("hello")),
            (L::Bool, json!(true)),
            (L::Bool, json!(false)),
            (L::Int, json!({"$numberInt": "2"})),
            (L::Long, json!({"$numberLong": "9000000000"})),
            (L::Double, json!({"$numberDouble": "3.14"})),
            (L::Decimal, json!({"$numberDecimal": "123.45"})),
            (L::ObjectId, json!({"$oid": "507f1f77bcf86cd799439011"})),
            (L::Date, json!({"$date": {"$numberLong": "1705311000000"}})),
        ];
        for (ty, v) in cases {
            assert_eq!(rebuild_leaf(ty, &edit_text_of(&v), false), Ok(v.clone()), "{ty:?} {v}");
        }
    }

    #[test]
    fn int_non_numeric() {
        assert!(rebuild_leaf(L::Int, "abc", false).is_err());
    }
    #[test]
    fn int_out_of_range() {
        assert!(rebuild_leaf(L::Int, "3000000000", false).is_err());
    }
    #[test]
    fn bool_other_text() {
        assert!(rebuild_leaf(L::Bool, "yes", false).is_err());
    }
    #[test]
    fn decimal_bad_format() {
        assert!(rebuild_leaf(L::Decimal, "1.2.3", false).is_err());
    }
    #[test]
    fn object_id_not_24_hex() {
        assert!(rebuild_leaf(L::ObjectId, "xyz", false).is_err());
        assert!(rebuild_leaf(L::ObjectId, "507f1f77bcf86cd7994390", false).is_err());
    }
    #[test]
    fn invalid_date_string() {
        assert!(rebuild_leaf(L::Date, "not a date", false).is_err());
    }
    #[test]
    fn date_without_full_prefix() {
        assert!(rebuild_leaf(L::Date, "2024", false).is_err());
    }

    #[test]
    fn prefer_bare_keeps_bare_number() {
        assert_eq!(rebuild_leaf(L::Double, "1", true), Ok(json!(1)));
    }
    #[test]
    fn no_prefer_bare_still_wraps() {
        assert_eq!(rebuild_leaf(L::Double, "1", false), Ok(json!({"$numberDouble": "1"})));
    }

    #[test]
    fn empty_values_are_typed() {
        use AddableType::*;
        assert_eq!(empty_value(Leaf(L::String)), json!(""));
        assert_eq!(empty_value(Leaf(L::Bool)), json!(false));
        assert_eq!(empty_value(Leaf(L::Int)), json!({"$numberInt": "0"}));
        assert_eq!(empty_value(Leaf(L::Long)), json!({"$numberLong": "0"}));
        assert_eq!(empty_value(Leaf(L::Double)), json!({"$numberDouble": "0"}));
        assert_eq!(empty_value(Leaf(L::Decimal)), json!({"$numberDecimal": "0"}));
        assert_eq!(empty_value(Leaf(L::Date)), json!({"$date": {"$numberLong": "0"}}));
        assert_eq!(empty_value(Leaf(L::ObjectId)), json!({"$oid": "000000000000000000000000"}));
        assert_eq!(empty_value(Null), Value::Null);
        assert_eq!(empty_value(Object), json!({}));
        assert_eq!(empty_value(Array), json!([]));
    }
    #[test]
    fn addable_types_set() {
        let names: Vec<&str> = ADDABLE_TYPES.iter().map(|t| t.as_str()).collect();
        assert_eq!(
            names,
            ["string", "int", "long", "double", "decimal", "bool", "date", "objectId", "null", "object", "array"]
        );
    }

    #[test]
    fn valid_name() {
        assert_eq!(validate_new_field_name("newf", &["a", "b"]), None);
    }
    #[test]
    fn trims_before_checking() {
        assert_eq!(validate_new_field_name("  newf  ", &["a"]), None);
        assert_eq!(validate_new_field_name("  a  ", &["a"]), Some("err_field_name_duplicate"));
    }
    #[test]
    fn empty_name() {
        assert_eq!(validate_new_field_name("", &["a"]), Some("err_field_name_empty"));
        assert_eq!(validate_new_field_name("   ", &["a"]), Some("err_field_name_empty"));
    }
    #[test]
    fn duplicate_name() {
        assert_eq!(validate_new_field_name("a", &["a", "b"]), Some("err_field_name_duplicate"));
    }
}

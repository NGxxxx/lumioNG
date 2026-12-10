//! What filter chips / builder forms know about a field: value type, presence, whether an index
//! leads with it, and distinct values seen in a sample. Port of `fieldInfo.ts`.
use std::collections::HashSet;

use serde_json::Value;

use crate::doc::Doc;
use crate::extjson::BsonType;
use crate::js::stringify;
use crate::schema::{get_by_path, ColumnField};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChipValueType {
    String,
    Number,
    Date,
    Array,
    Bool,
    ObjectId,
    Unknown,
}

impl ChipValueType {
    pub fn as_str(self) -> &'static str {
        match self {
            ChipValueType::String => "string",
            ChipValueType::Number => "number",
            ChipValueType::Date => "date",
            ChipValueType::Array => "array",
            ChipValueType::Bool => "bool",
            ChipValueType::ObjectId => "objectId",
            ChipValueType::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldInfo {
    pub path: String,
    pub ty: ChipValueType,
    pub presence: Option<f64>,
    pub indexed: bool,
}

pub fn chip_type_of(t: Option<BsonType>) -> ChipValueType {
    match t {
        Some(BsonType::Int | BsonType::Long | BsonType::Double | BsonType::Decimal) => ChipValueType::Number,
        Some(BsonType::Date) => ChipValueType::Date,
        Some(BsonType::ObjectId) => ChipValueType::ObjectId,
        Some(BsonType::Array) => ChipValueType::Array,
        Some(BsonType::Bool) => ChipValueType::Bool,
        Some(BsonType::String) => ChipValueType::String,
        _ => ChipValueType::Unknown,
    }
}

/// Single-key `$`-prefixed object (an ExtJSON wrapper).
fn is_wrapper(v: &Value) -> bool {
    v.as_object().is_some_and(|o| o.len() == 1 && o.keys().next().is_some_and(|k| k.starts_with('$')))
}

/// Distinct values of `path` as JSON text (first-seen order); empty when more than `max`.
/// Containers (other than ExtJSON wrappers) are skipped.
/// Stops reading `docs` past `max`, so a lazy iterator parses only what it needs.
pub fn distinct_value_texts<D: std::ops::Deref<Target = Doc>>(docs: impl IntoIterator<Item = D>, path: &str, max: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for d in docs {
        let Some(v) = get_by_path(&d, path) else { continue };
        if matches!(v, Value::Array(_) | Value::Object(_)) && !is_wrapper(v) {
            continue;
        }
        let text = stringify(v);
        if seen.insert(text.clone()) {
            out.push(text);
        }
        if out.len() > max {
            return Vec::new();
        }
    }
    out
}

/// First key of every index (raw `listIndexes` JSON) — fields a filter can use an index for.
/// Unreadable entries are ignored.
pub fn indexed_leading_fields<S: AsRef<str>>(raw_indexes: &[S]) -> HashSet<String> {
    raw_indexes
        .iter()
        .filter_map(|raw| {
            let v: Value = serde_json::from_str(raw.as_ref()).ok()?;
            let first = v.get("key")?.as_object()?.keys().next()?.clone();
            (!first.is_empty()).then_some(first)
        })
        .collect()
}

pub fn field_infos(columns: &[ColumnField], indexed: &HashSet<String>) -> Vec<FieldInfo> {
    columns
        .iter()
        .map(|c| FieldInfo {
            path: c.path.clone(),
            ty: chip_type_of(c.ty),
            presence: c.presence,
            indexed: indexed.contains(&c.path),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn docs(vs: Vec<Value>) -> Vec<Doc> {
        vs.into_iter().map(|v| v.as_object().unwrap().clone()).collect()
    }

    #[test]
    fn maps_bson_types_to_chip_types() {
        assert_eq!(chip_type_of(Some(BsonType::Int)), ChipValueType::Number);
        assert_eq!(chip_type_of(Some(BsonType::Decimal)), ChipValueType::Number);
        assert_eq!(chip_type_of(Some(BsonType::Date)), ChipValueType::Date);
        assert_eq!(chip_type_of(Some(BsonType::ObjectId)), ChipValueType::ObjectId);
        assert_eq!(chip_type_of(Some(BsonType::Array)), ChipValueType::Array);
        assert_eq!(chip_type_of(Some(BsonType::Bool)), ChipValueType::Bool);
        assert_eq!(chip_type_of(Some(BsonType::String)), ChipValueType::String);
        assert_eq!(chip_type_of(None), ChipValueType::Unknown);
    }

    #[test]
    fn distinct_values_keep_extjson_and_give_up_past_cap() {
        let d = docs(vec![
            json!({"s": "a"}),
            json!({"s": "b"}),
            json!({"s": "a"}),
            json!({"n": 1}),
            json!({"s": {"$numberLong": "9007199254740993"}}),
        ]);
        assert_eq!(distinct_value_texts(&d, "s", 20), [r#""a""#, r#""b""#, r#"{"$numberLong":"9007199254740993"}"#]);
        assert!(distinct_value_texts(&d, "s", 2).is_empty());
        assert_eq!(distinct_value_texts(&docs(vec![json!({"a": {"b": true}})]), "a.b", 20), ["true"]);
        let many = docs((0..100).map(|i| json!({ "s": i })).collect());
        let mut read = 0;
        assert!(distinct_value_texts(many.iter().inspect(|_| read += 1), "s", 3).is_empty());
        assert_eq!(read, 4, "stops reading once past the cap");
    }

    #[test]
    fn indexed_leading_fields_from_first_key() {
        let raw = [r#"{"v":2,"key":{"_id":1},"name":"_id_"}"#, r#"{"v":2,"key":{"status":1,"total":-1},"name":"s_t"}"#];
        let mut got: Vec<String> = indexed_leading_fields(&raw).into_iter().collect();
        got.sort();
        assert_eq!(got, ["_id", "status"]);
        assert!(indexed_leading_fields(&["not json"]).is_empty());
    }

    #[test]
    fn field_infos_join_columns_presence_indexes() {
        let cols = [
            ColumnField { path: "status".into(), ty: Some(BsonType::String), mixed: None, presence: Some(0.98) },
            ColumnField::new("x"),
        ];
        let indexed: HashSet<String> = ["status".to_string()].into();
        assert_eq!(
            field_infos(&cols, &indexed),
            [
                FieldInfo { path: "status".into(), ty: ChipValueType::String, presence: Some(0.98), indexed: true },
                FieldInfo { path: "x".into(), ty: ChipValueType::Unknown, presence: None, indexed: false },
            ]
        );
    }
}

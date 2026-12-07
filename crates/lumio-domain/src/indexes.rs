//! Parse, build, validate and display MongoDB index definitions. Port of `indexes.ts`.

use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::extjson::num_from_ext;
use crate::js_compat::{js_num_str, js_string, stringify};

/// An index key direction/type: a number (1, -1) or a string ("text", "2dsphere", "hashed", …).
#[derive(Debug, Clone, PartialEq)]
pub enum IndexKeyValue {
    Num(f64),
    Str(String),
}

impl std::fmt::Display for IndexKeyValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IndexKeyValue::Num(n) => f.write_str(&js_num_str(*n)),
            IndexKeyValue::Str(s) => f.write_str(s),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct IndexEntry {
    pub field: String,
    pub value: IndexKeyValue,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IndexInfo {
    pub name: String,
    /// Key fields in order.
    pub entries: Vec<IndexEntry>,
    pub unique: bool,
    pub sparse: bool,
    /// `expireAfterSeconds` when present.
    pub ttl: Option<f64>,
    /// `name == "_id_"`.
    pub is_id: bool,
    pub hidden: bool,
    /// Has a `partialFilterExpression`.
    pub partial: bool,
    /// JSON text of the collation spec.
    pub collation: Option<String>,
}

fn normalize_key_value(v: &Value) -> IndexKeyValue {
    num_from_ext(v).map_or_else(|| IndexKeyValue::Str(js_string(v)), IndexKeyValue::Num)
}

fn present(doc: &Map<String, Value>, k: &str) -> Option<Value> {
    doc.get(k).filter(|v| !v.is_null()).cloned()
}

/// One index document (Canonical ExtJSON object) → [`IndexInfo`].
pub fn index_info_from_doc(doc: &Map<String, Value>) -> IndexInfo {
    let name = doc.get("name").filter(|v| !v.is_null()).map(js_string).unwrap_or_default();
    let entries = doc
        .get("key")
        .and_then(Value::as_object)
        .map(|key| key.iter().map(|(f, v)| IndexEntry { field: f.clone(), value: normalize_key_value(v) }).collect())
        .unwrap_or_default();
    let flag = |k: &str| doc.get(k) == Some(&Value::Bool(true));
    IndexInfo {
        is_id: name == "_id_",
        name,
        entries,
        unique: flag("unique"),
        sparse: flag("sparse"),
        ttl: doc.get("expireAfterSeconds").and_then(num_from_ext),
        hidden: flag("hidden"),
        partial: present(doc, "partialFilterExpression").is_some(),
        collation: present(doc, "collation").map(|c| stringify(&c)),
    }
}

/// Parse index documents (Canonical ExtJSON text). JS threw on a malformed one; so does this.
pub fn parse_index_list<S: AsRef<str>>(json_strings: &[S]) -> Result<Vec<IndexInfo>, serde_json::Error> {
    json_strings
        .iter()
        .map(|s| serde_json::from_str::<Map<String, Value>>(s.as_ref()).map(|d| index_info_from_doc(&d)))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexField {
    pub field: String,
    /// 1 or -1.
    pub dir: i8,
}

/// ExtJSON keys text preserving field order; names are trimmed.
pub fn build_index_keys(fields: &[IndexField]) -> String {
    let parts: Vec<String> =
        fields.iter().map(|f| format!("{}:{}", stringify(&Value::from(crate::js::trim(&f.field))), f.dir)).collect();
    format!("{{{}}}", parts.join(","))
}

/// A message key or `None`: needs ≥1 non-empty field and no duplicates.
pub fn validate_index_fields(fields: &[IndexField]) -> Option<&'static str> {
    let names: Vec<&str> = fields.iter().map(|f| crate::js::trim(&f.field)).filter(|n| !n.is_empty()).collect();
    if names.is_empty() {
        return Some("err_index_no_field");
    }
    let mut seen = HashSet::new();
    names.iter().any(|n| !seen.insert(*n)).then_some("err_index_field_duplicate")
}

/// `{ email: 1, age: -1 }` for display.
pub fn describe_keys(entries: &[IndexEntry]) -> String {
    format!("{{ {} }}", entries.iter().map(|e| format!("{}: {}", e.field, e.value)).collect::<Vec<_>>().join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID_IDX: &str = r#"{"v":{"$numberInt":"2"},"key":{"_id":{"$numberInt":"1"}},"name":"_id_"}"#;
    const EMAIL_IDX: &str = r#"{"v":{"$numberInt":"2"},"key":{"email":{"$numberInt":"1"}},"name":"email_1","unique":true}"#;
    const COMPOUND_IDX: &str =
        r#"{"v":{"$numberInt":"2"},"key":{"age":{"$numberInt":"-1"},"name":{"$numberInt":"1"}},"name":"age_-1_name_1"}"#;
    const TTL_IDX: &str = r#"{"v":{"$numberInt":"2"},"key":{"createdAt":{"$numberInt":"1"}},"name":"createdAt_1","expireAfterSeconds":{"$numberInt":"3600"},"sparse":true}"#;
    const HIDDEN_PARTIAL_IDX: &str = r#"{"v":{"$numberInt":"2"},"key":{"status":{"$numberInt":"1"}},"name":"status_1","hidden":true,"partialFilterExpression":{"status":{"$exists":true}},"collation":{"locale":"en","strength":{"$numberInt":"2"}}}"#;
    const TEXT_IDX: &str = r#"{"v":{"$numberInt":"2"},"key":{"body":"text"},"name":"body_text"}"#;

    fn one(s: &str) -> IndexInfo {
        parse_index_list(&[s]).unwrap().remove(0)
    }
    fn e(field: &str, n: f64) -> IndexEntry {
        IndexEntry { field: field.into(), value: IndexKeyValue::Num(n) }
    }
    fn f(field: &str, dir: i8) -> IndexField {
        IndexField { field: field.into(), dir }
    }

    #[test]
    fn marks_the_id_index() {
        let r = one(ID_IDX);
        assert_eq!(r.name, "_id_");
        assert!(r.is_id);
        assert_eq!(r.entries, [e("_id", 1.0)]);
    }
    #[test]
    fn unique_flag() {
        let r = one(EMAIL_IDX);
        assert!(r.unique && !r.is_id);
    }
    #[test]
    fn compound_preserves_order_and_direction() {
        assert_eq!(one(COMPOUND_IDX).entries, [e("age", -1.0), e("name", 1.0)]);
    }
    #[test]
    fn ttl_and_sparse() {
        let r = one(TTL_IDX);
        assert_eq!(r.ttl, Some(3600.0));
        assert!(r.sparse);
    }
    #[test]
    fn hidden_partial_and_collation() {
        let r = one(HIDDEN_PARTIAL_IDX);
        assert!(r.hidden && r.partial);
        assert_eq!(r.collation.as_deref(), Some(r#"{"locale":"en","strength":{"$numberInt":"2"}}"#));
    }
    #[test]
    fn defaults_not_hidden_not_partial_no_collation() {
        let r = one(EMAIL_IDX);
        assert!(!r.hidden && !r.partial);
        assert_eq!(r.collation, None);
    }
    #[test]
    fn non_numeric_key_value_is_a_string() {
        assert_eq!(one(TEXT_IDX).entries, [IndexEntry { field: "body".into(), value: IndexKeyValue::Str("text".into()) }]);
    }

    #[test]
    fn build_keys_preserves_field_order() {
        assert_eq!(build_index_keys(&[f("email", 1), f("age", -1)]), r#"{"email":1,"age":-1}"#);
    }
    #[test]
    fn build_keys_trims_field_names() {
        assert_eq!(build_index_keys(&[f("  x ", 1)]), r#"{"x":1}"#);
    }

    #[test]
    fn validate_valid_is_none() {
        assert_eq!(validate_index_fields(&[f("email", 1)]), None);
    }
    #[test]
    fn validate_no_non_empty_field() {
        assert_eq!(validate_index_fields(&[f("  ", 1)]), Some("err_index_no_field"));
    }
    #[test]
    fn validate_duplicate_field() {
        assert_eq!(validate_index_fields(&[f("a", 1), f("a", -1)]), Some("err_index_field_duplicate"));
    }

    #[test]
    fn describe_keys_formats_for_display() {
        assert_eq!(describe_keys(&[e("email", 1.0), e("age", -1.0)]), "{ email: 1, age: -1 }");
    }
}

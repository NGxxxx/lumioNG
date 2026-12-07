//! Update-document validation and filter helpers for bulk (updateMany/deleteMany) operations.
//! Port of `bulk.ts`.

use serde_json::Value;

/// Validates an updateMany document: a non-empty object whose every top-level key starts with
/// `$` (prevents an accidental full replace). `Ok` = the trimmed text; `Err` = a message key.
pub fn parse_update_doc(text: &str) -> Result<String, &'static str> {
    let trimmed = crate::js::trim(text);
    if trimmed.is_empty() {
        return Err("err_update_empty");
    }
    let parsed: Value = serde_json::from_str(trimmed).map_err(|_| "err_update_invalid_json")?;
    let Value::Object(o) = parsed else { return Err("err_update_not_object") };
    if o.is_empty() {
        return Err("err_update_empty");
    }
    if !o.keys().all(|k| k.starts_with('$')) {
        return Err("err_update_operator_required");
    }
    Ok(trimmed.to_string())
}

/// True when the ExtJSON filter text is `{}` — drives the whole-collection confirmation.
pub fn is_empty_filter(json: &str) -> bool {
    crate::js::trim(json) == "{}"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_a_valid_operator_document() {
        assert_eq!(parse_update_doc(r#"{"$set":{"a":1}}"#), Ok(r#"{"$set":{"a":1}}"#.to_string()));
    }
    #[test]
    fn rejects_empty_input() {
        assert_eq!(parse_update_doc("   "), Err("err_update_empty"));
    }
    #[test]
    fn rejects_invalid_json() {
        assert_eq!(parse_update_doc("{bad"), Err("err_update_invalid_json"));
    }
    #[test]
    fn rejects_non_object_input() {
        assert_eq!(parse_update_doc("[1,2]"), Err("err_update_not_object"));
    }
    #[test]
    fn rejects_empty_object() {
        assert_eq!(parse_update_doc("{}"), Err("err_update_empty"));
    }
    #[test]
    fn rejects_non_operator_keys() {
        assert!(parse_update_doc(r#"{"a":1}"#).is_err());
    }
    #[test]
    fn rejects_mixed_operator_and_plain_keys() {
        assert!(parse_update_doc(r#"{"$set":{},"x":1}"#).is_err());
    }

    #[test]
    fn empty_braces_are_empty() {
        assert!(is_empty_filter("{}"));
    }
    #[test]
    fn whitespace_around_braces_is_still_empty() {
        assert!(is_empty_filter(" {} "));
    }
    #[test]
    fn a_filter_with_a_field_is_not_empty() {
        assert!(!is_empty_filter(r#"{"a":1}"#));
    }
}

//! Parse user-supplied JSON text into a document. Port of `docparse.ts`.
use crate::doc::Doc;
use serde_json::Value;

/// Failure with a message key (`err_doc_syntax` + parser detail, or `err_doc_not_object`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocParseError {
    pub error: &'static str,
    pub detail: Option<String>,
}

/// Parse JSON text into a document (must be a JSON object).
pub fn parse_document_text(text: &str) -> Result<Doc, DocParseError> {
    match serde_json::from_str::<Value>(text) {
        Err(e) => Err(DocParseError { error: "err_doc_syntax", detail: Some(e.to_string()) }),
        Ok(Value::Object(o)) => Ok(o),
        Ok(_) => Err(DocParseError { error: "err_doc_not_object", detail: None }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn not_object() -> Result<Doc, DocParseError> {
        Err(DocParseError { error: "err_doc_not_object", detail: None })
    }

    #[test]
    fn valid_object() {
        assert_eq!(parse_document_text(r#"{"a":1}"#), Ok(json!({"a": 1}).as_object().unwrap().clone()));
    }
    #[test]
    fn extjson_passes_through() {
        let r = parse_document_text(r#"{"_id":{"$oid":"abc"},"n":{"$numberInt":"2"}}"#);
        assert_eq!(r, Ok(json!({"_id": {"$oid": "abc"}, "n": {"$numberInt": "2"}}).as_object().unwrap().clone()));
    }
    #[test]
    fn syntax_error_has_detail() {
        let e = parse_document_text("{ bad json").unwrap_err();
        assert_eq!(e.error, "err_doc_syntax");
        assert!(e.detail.is_some_and(|d| !d.is_empty()));
    }
    #[test]
    fn array_is_not_object() {
        assert_eq!(parse_document_text("[1,2]"), not_object());
    }
    #[test]
    fn scalar_is_not_object() {
        assert_eq!(parse_document_text("42"), not_object());
    }
    #[test]
    fn null_is_not_object() {
        assert_eq!(parse_document_text("null"), not_object());
    }
}

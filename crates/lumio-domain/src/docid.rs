//! Port of `docid.ts`.
use crate::doc::Doc;

/// A document's `_id` serialized back to a Canonical Extended JSON string; `None` if absent.
pub fn id_json(doc: &Doc) -> Option<String> {
    doc.get("_id").map(crate::js_compat::stringify)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc(v: serde_json::Value) -> Doc {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn serializes_id_as_canonical_extjson() {
        assert_eq!(
            id_json(&doc(json!({"_id": {"$oid": "507f1f77bcf86cd799439011"}, "x": 1}))).as_deref(),
            Some(r#"{"$oid":"507f1f77bcf86cd799439011"}"#)
        );
    }
    #[test]
    fn no_id_is_none() {
        assert_eq!(id_json(&doc(json!({"x": 1}))), None);
    }
}

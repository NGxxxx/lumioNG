//! Rows of the GridFS file browser. Port of `gridfsFiles.ts`.
use serde_json::Value;

use crate::doc::Doc;
use crate::extjson::{date_iso_from_ext, num_from_ext};

#[derive(Debug, Clone, PartialEq)]
pub struct GridfsFileRow {
    /// The raw document, kept for `id_json(&row.doc)` when invoking preview/download.
    pub doc: Doc,
    pub filename: Option<String>,
    pub length: Option<f64>,
    pub content_type: Option<String>,
    pub upload_date_iso: Option<String>,
}

/// Escapes regex metacharacters so a raw filename search term is matched literally.
pub fn escape_regex_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '.' | '*' | '+' | '?' | '^' | '$' | '{' | '}' | '(' | ')' | '|' | '[' | ']' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Shapes one raw `<bucket>.files` document into the displayed fields. `metadata.contentType` is a
/// GridFS convention, not a guaranteed field.
pub fn to_gridfs_file_row(doc: Doc) -> GridfsFileRow {
    GridfsFileRow {
        filename: doc.get("filename").and_then(Value::as_str).map(String::from),
        length: doc.get("length").and_then(num_from_ext),
        content_type: doc.get("metadata").and_then(|m| m.get("contentType")).and_then(Value::as_str).map(String::from),
        upload_date_iso: doc.get("uploadDate").and_then(date_iso_from_ext),
        doc,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc(v: Value) -> Doc {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn extracts_fields() {
        let d = doc(json!({
            "_id": { "$oid": "507f191e810c19729de860ea" },
            "filename": "photo.png",
            "length": { "$numberLong": "12345" },
            "uploadDate": { "$date": { "$numberLong": "1700000000000" } },
            "metadata": { "contentType": "image/png" }
        }));
        let row = to_gridfs_file_row(d.clone());
        assert_eq!(row.filename.as_deref(), Some("photo.png"));
        assert_eq!(row.length, Some(12345.0));
        assert_eq!(row.upload_date_iso.as_deref(), Some("2023-11-14T22:13:20.000Z"));
        assert_eq!(row.content_type.as_deref(), Some("image/png"));
        assert_eq!(row.doc, d);
    }

    #[test]
    fn bare_length_and_no_metadata() {
        let row = to_gridfs_file_row(doc(json!({ "filename": "a.txt", "length": 10, "uploadDate": { "$date": { "$numberLong": "0" } } })));
        assert_eq!(row.length, Some(10.0));
        assert_eq!(row.content_type, None);
    }

    #[test]
    fn missing_fields() {
        let row = to_gridfs_file_row(Doc::new());
        assert_eq!((row.filename, row.length, row.upload_date_iso, row.content_type), (None, None, None, None));
    }

    #[test]
    fn non_string_content_type_ignored() {
        assert_eq!(to_gridfs_file_row(doc(json!({ "metadata": { "contentType": 123 } }))).content_type, None);
    }

    #[test]
    fn escapes_metacharacters() {
        assert_eq!(escape_regex_literal("a(b"), "a\\(b");
        assert_eq!(escape_regex_literal("report.v1"), "report\\.v1");
        assert_eq!(escape_regex_literal("a.b*c?d^e$f{g}h(i)j|k[l]m\\n"), "a\\.b\\*c\\?d\\^e\\$f\\{g\\}h\\(i\\)j\\|k\\[l\\]m\\\\n");
        assert_eq!(escape_regex_literal("photo_2024"), "photo_2024");
    }
}

//! A MongoDB document as parsed Canonical Extended JSON. Port of `doc.ts`.
//! Key order is the server's field order (serde_json `preserve_order`).

/// One document: an ordered JSON object.
pub type Doc = serde_json::Map<String, serde_json::Value>;

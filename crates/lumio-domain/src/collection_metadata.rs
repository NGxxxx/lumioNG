//! The collection metadata sidecar (indexes + validator/options) written alongside an exported data
//! file and restored alongside a matching import. Port of `collectionMetadata.ts`.
use serde_json::{json, Value};

use crate::js_compat::{stringify, stringify_pretty};

/// `<dir>/<name>.<ext>` → `<dir>/<name>.metadata.json`, whatever the data format's extension.
pub fn metadata_path_for(data_file_path: &str) -> String {
    let slash = data_file_path.rfind(['/', '\\']);
    let dot = data_file_path.rfind('.');
    let base = match (dot, slash) {
        (Some(d), Some(s)) if d > s => &data_file_path[..d],
        (Some(d), None) => &data_file_path[..d],
        _ => data_file_path,
    };
    format!("{base}.metadata.json")
}

/// Bundles `listIndexes` output (raw ExtJSON index docs) and a `listCollections` entry into one
/// pretty-printed sidecar document. `Err` when an input is not JSON (JS threw).
pub fn build_metadata_bundle<S: AsRef<str>>(indexes: &[S], coll_options_json: &str) -> Result<String, serde_json::Error> {
    let idx = indexes.iter().map(|s| serde_json::from_str::<Value>(s.as_ref())).collect::<Result<Vec<_>, _>>()?;
    let options: Value = serde_json::from_str(coll_options_json)?;
    Ok(stringify_pretty(&json!({ "indexes": idx, "options": options })))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMetadataBundle {
    /// ExtJSON array text of the index docs, ready for `createIndexesRaw`.
    pub indexes_json: String,
    /// ExtJSON object text of the validator, or `None` when the collection had none.
    pub validator_json: Option<String>,
    pub validation_level: String,
    pub validation_action: String,
}

/// Inverse of `build_metadata_bundle`; `None` for unreadable/malformed content ("no metadata").
pub fn parse_metadata_bundle(bundle_json: &str) -> Option<ParsedMetadataBundle> {
    let b: Value = serde_json::from_str(bundle_json).ok()?;
    let indexes = b.get("indexes").filter(|v| v.is_array())?;
    let opts = b.get("options").and_then(|o| o.get("options"));
    let s = |k: &str, default: &str| opts.and_then(|o| o.get(k)).and_then(Value::as_str).unwrap_or(default).to_string();
    Some(ParsedMetadataBundle {
        indexes_json: stringify(indexes),
        validator_json: opts.and_then(|o| o.get("validator")).map(stringify),
        validation_level: s("validationLevel", "strict"),
        validation_action: s("validationAction", "error"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swaps_extension() {
        assert_eq!(metadata_path_for("/tmp/orders.json"), "/tmp/orders.metadata.json");
        assert_eq!(metadata_path_for("C:\\out\\db.orders.csv"), "C:\\out\\db.orders.metadata.json");
        assert_eq!(metadata_path_for("/tmp/a.b/orders"), "/tmp/a.b/orders.metadata.json");
    }

    #[test]
    fn round_trips_indexes_and_validator() {
        let indexes = ["{\"v\":2,\"key\":{\"_id\":1},\"name\":\"_id_\"}", "{\"v\":2,\"key\":{\"status\":1},\"name\":\"status_1\"}"];
        let options = json!({
            "name": "orders", "type": "collection",
            "options": { "validator": { "status": { "$exists": true } }, "validationLevel": "strict", "validationAction": "error" }
        })
        .to_string();
        let parsed = parse_metadata_bundle(&build_metadata_bundle(&indexes, &options).unwrap()).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&parsed.indexes_json).unwrap(),
            json!([{ "v": 2, "key": { "_id": 1 }, "name": "_id_" }, { "v": 2, "key": { "status": 1 }, "name": "status_1" }])
        );
        assert_eq!(serde_json::from_str::<Value>(&parsed.validator_json.unwrap()).unwrap(), json!({ "status": { "$exists": true } }));
        assert_eq!(parsed.validation_level, "strict");
        assert_eq!(parsed.validation_action, "error");
    }

    #[test]
    fn no_validator() {
        let none: [&str; 0] = [];
        let parsed = parse_metadata_bundle(&build_metadata_bundle(&none, &json!({ "name": "orders", "options": {} }).to_string()).unwrap()).unwrap();
        assert_eq!(parsed.validator_json, None);
        assert_eq!(parsed.validation_level, "strict");
        assert_eq!(parsed.validation_action, "error");
    }

    #[test]
    fn malformed_or_missing_indexes() {
        assert_eq!(parse_metadata_bundle("not json"), None);
        assert_eq!(parse_metadata_bundle(&json!({ "options": {} }).to_string()), None);
    }
}

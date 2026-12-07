//! Parse and format MongoDB stats documents (collStats, dbStats, collOptions) and byte/count
//! display. Port of `stats.ts`. Parsers return `Err` where the TS code threw (invalid JSON).
use serde_json::Value;

use crate::extjson::num_from_ext;
use crate::js_compat::{js_num_str, js_string, stringify_pretty};
use crate::json_util::{js_round, locale_en, obj, parse_obj, to_fixed};

/// Bytes: `None`→"—", <1KB→"N B", otherwise KB/MB/GB/TB with one decimal.
pub fn format_bytes(n: Option<f64>) -> String {
    let Some(n) = n.filter(|n| !n.is_nan()) else {
        return "—".into();
    };
    if n < 1024.0 {
        return format!("{} B", js_num_str(n));
    }
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    let mut val = n / 1024.0;
    let mut i = 0;
    while val >= 1024.0 && i < UNITS.len() - 1 {
        val /= 1024.0;
        i += 1;
    }
    format!("{} {}", to_fixed(val, 1), UNITS[i])
}

/// Count: `None`→"—", thousands-grouped (`1,234,567`).
pub fn format_count(n: Option<f64>) -> String {
    n.filter(|n| !n.is_nan()).map_or_else(|| "—".into(), locale_en)
}

/// A 0..1 ratio as a rounded percent: 1→"100%", `None`→"—".
pub fn format_percent(ratio: Option<f64>) -> String {
    ratio.filter(|r| !r.is_nan()).map_or_else(|| "—".into(), |r| format!("{}%", js_num_str(js_round(r * 100.0))))
}

#[derive(Debug, Clone, PartialEq)]
pub struct IndexSize {
    pub name: String,
    pub bytes: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CollStatsInfo {
    pub ns: String,
    pub count: Option<f64>,
    pub size: Option<f64>,
    pub avg_obj_size: Option<f64>,
    pub storage_size: Option<f64>,
    pub total_index_size: Option<f64>,
    pub nindexes: Option<f64>,
    pub index_sizes: Vec<IndexSize>,
    pub capped: bool,
}

fn num(o: &serde_json::Map<String, Value>, k: &str) -> Option<f64> {
    o.get(k).and_then(num_from_ext)
}

/// `String(d.x ?? "")`.
fn string_or_empty(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(v) => js_string(v),
    }
}

pub fn parse_coll_stats(json: &str) -> Result<CollStatsInfo, serde_json::Error> {
    let d = parse_obj(json)?;
    Ok(CollStatsInfo {
        ns: string_or_empty(d.get("ns")),
        count: num(&d, "count"),
        size: num(&d, "size"),
        avg_obj_size: num(&d, "avgObjSize"),
        storage_size: num(&d, "storageSize"),
        total_index_size: num(&d, "totalIndexSize"),
        nindexes: num(&d, "nindexes"),
        index_sizes: obj(d.get("indexSizes"))
            .iter()
            .map(|(name, b)| IndexSize { name: name.clone(), bytes: num_from_ext(b) })
            .collect(),
        capped: d.get("capped") == Some(&Value::Bool(true)),
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct DbStatsInfo {
    pub db: String,
    pub collections: Option<f64>,
    pub objects: Option<f64>,
    pub data_size: Option<f64>,
    pub storage_size: Option<f64>,
    pub indexes: Option<f64>,
    pub index_size: Option<f64>,
}

pub fn parse_db_stats(json: &str) -> Result<DbStatsInfo, serde_json::Error> {
    let d = parse_obj(json)?;
    Ok(DbStatsInfo {
        db: string_or_empty(d.get("db")),
        collections: num(&d, "collections"),
        objects: num(&d, "objects"),
        data_size: num(&d, "dataSize"),
        storage_size: num(&d, "storageSize"),
        indexes: num(&d, "indexes"),
        index_size: num(&d, "indexSize"),
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct CollOptionsInfo {
    pub capped: bool,
    pub size: Option<f64>,
    pub max: Option<f64>,
    pub validation_level: Option<String>,
    pub validation_action: Option<String>,
    pub validator_json: Option<String>,
    pub raw_json: String,
}

pub fn parse_coll_options(json: &str) -> Result<CollOptionsInfo, serde_json::Error> {
    let d = parse_obj(json)?;
    let options = obj(d.get("options"));
    let s = |k: &str| options.get(k).and_then(Value::as_str).map(String::from);
    Ok(CollOptionsInfo {
        capped: options.get("capped") == Some(&Value::Bool(true)),
        size: num(options, "size"),
        max: num(options, "max"),
        validation_level: s("validationLevel"),
        validation_action: s("validationAction"),
        validator_json: options.get("validator").filter(|v| v.is_object() || v.is_array()).map(stringify_pretty),
        raw_json: stringify_pretty(&Value::Object(options.clone())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bytes() {
        assert_eq!(format_bytes(None), "—");
        assert_eq!(format_bytes(Some(0.0)), "0 B");
        assert_eq!(format_bytes(Some(512.0)), "512 B");
        assert_eq!(format_bytes(Some(1536.0)), "1.5 KB");
        assert_eq!(format_bytes(Some(5.0 * 1024.0 * 1024.0)), "5.0 MB");
        assert_eq!(format_bytes(Some(3.0 * 1024.0 * 1024.0 * 1024.0)), "3.0 GB");
    }

    #[test]
    fn counts() {
        assert_eq!(format_count(None), "—");
        assert_eq!(format_count(Some(1_234_567.0)), "1,234,567");
    }

    fn coll_stats_json() -> String {
        json!({
            "ns": "shop.users",
            "count": { "$numberLong": "1500" },
            "size": { "$numberLong": "204800" },
            "avgObjSize": { "$numberInt": "136" },
            "storageSize": { "$numberLong": "81920" },
            "totalIndexSize": { "$numberLong": "36864" },
            "nindexes": { "$numberInt": "2" },
            "indexSizes": { "_id_": { "$numberLong": "20480" }, "email_1": { "$numberLong": "16384" } },
            "capped": false
        })
        .to_string()
    }

    #[test]
    fn coll_stats_all_fields() {
        let s = parse_coll_stats(&coll_stats_json()).unwrap();
        assert_eq!(s.ns, "shop.users");
        assert_eq!(s.count, Some(1500.0));
        assert_eq!(s.avg_obj_size, Some(136.0));
        assert_eq!(s.nindexes, Some(2.0));
        assert!(!s.capped);
        assert_eq!(s.size, Some(204_800.0));
        assert_eq!(s.storage_size, Some(81920.0));
        assert_eq!(s.total_index_size, Some(36864.0));
        assert_eq!(
            s.index_sizes,
            vec![
                IndexSize { name: "_id_".into(), bytes: Some(20480.0) },
                IndexSize { name: "email_1".into(), bytes: Some(16384.0) }
            ]
        );
    }

    #[test]
    fn coll_stats_missing_fields() {
        let s = parse_coll_stats("{}").unwrap();
        assert_eq!(s.count, None);
        assert_eq!(s.storage_size, None);
        assert!(s.index_sizes.is_empty());
        assert!(!s.capped);
    }

    #[test]
    fn db_stats() {
        let j = json!({
            "db": "shop",
            "collections": { "$numberInt": "5" },
            "objects": { "$numberLong": "12000" },
            "dataSize": { "$numberLong": "1048576" },
            "storageSize": { "$numberLong": "524288" },
            "indexes": { "$numberInt": "8" },
            "indexSize": { "$numberLong": "131072" }
        })
        .to_string();
        let s = parse_db_stats(&j).unwrap();
        assert_eq!(s.db, "shop");
        assert_eq!(s.collections, Some(5.0));
        assert_eq!(s.objects, Some(12000.0));
        assert_eq!(s.data_size, Some(1_048_576.0));
        assert_eq!(s.indexes, Some(8.0));
        assert_eq!(parse_db_stats("{}").unwrap().objects, None);
    }

    #[test]
    fn percent() {
        assert_eq!(format_percent(Some(1.0)), "100%");
        assert_eq!(format_percent(Some(0.5)), "50%");
        assert_eq!(format_percent(Some(0.333)), "33%");
        assert_eq!(format_percent(None), "—");
        assert_eq!(format_percent(Some(f64::NAN)), "—");
    }

    #[test]
    fn coll_options_with_validator() {
        let j = json!({
            "name": "users",
            "type": "collection",
            "options": {
                "validator": { "$jsonSchema": { "bsonType": "object", "required": ["email"] } },
                "validationLevel": "strict",
                "validationAction": "error"
            }
        })
        .to_string();
        let o = parse_coll_options(&j).unwrap();
        assert_eq!(o.validation_level.as_deref(), Some("strict"));
        assert_eq!(o.validation_action.as_deref(), Some("error"));
        let v = o.validator_json.unwrap();
        assert!(v.contains("$jsonSchema"));
        assert!(v.contains('\n'));
        assert!(!o.capped);
    }

    #[test]
    fn coll_options_without_validator() {
        let o = parse_coll_options(&json!({ "name": "x", "type": "collection", "options": {} }).to_string()).unwrap();
        assert_eq!(o.validator_json, None);
        assert_eq!(o.raw_json, "{}");
    }

    #[test]
    fn coll_options_capped() {
        let j = json!({ "name": "logs", "options": { "capped": true, "size": { "$numberLong": "1048576" }, "max": { "$numberInt": "1000" } } })
            .to_string();
        let o = parse_coll_options(&j).unwrap();
        assert!(o.capped);
        assert_eq!(o.size, Some(1_048_576.0));
        assert_eq!(o.max, Some(1000.0));
        assert!(o.raw_json.contains('\n'));
    }

    #[test]
    fn coll_options_empty_doc() {
        let o = parse_coll_options("{}").unwrap();
        assert!(!o.capped);
        assert_eq!(o.validator_json, None);
        assert_eq!(o.raw_json, "{}");
    }
}

//! Synthetic documents for the demo and the perf test: `n` docs × `fields` mixed-type fields
//! (Canonical Extended JSON, like the core's pages), plus `_id`.
use lumio_domain::doc::Doc;
use serde_json::{json, Map, Value};

const WORDS: [&str; 8] = ["alpha", "Hà Nội", "gamma", "delta", "epsilon", "Sài Gòn", "omega", "kappa"];

#[allow(dead_code)]
pub fn synthetic_docs(n: usize, fields: usize) -> Vec<Doc> {
    (0..n).map(|i| synthetic_doc(i, fields)).collect()
}

/// The same documents as Canonical ExtJSON text, like the core's `Vec<RawDoc>` page (each
/// document is built, serialized and dropped one at a time).
#[allow(dead_code)]
pub fn synthetic_raw_docs(n: usize, fields: usize) -> Vec<String> {
    (0..n).map(|i| serde_json::to_string(&synthetic_doc(i, fields)).unwrap()).collect()
}

fn synthetic_doc(i: usize, fields: usize) -> Doc {
    let mut d = Map::new();
    d.insert("_id".into(), json!({"$oid": format!("{:024x}", 0x6500_0000_0000_0000_u64 + i as u64)}));
    for f in 0..fields {
        let key = format!("f{f:02}");
        let v: Value = match f % 10 {
            0 => json!(format!("{} {}", WORDS[(i + f) % WORDS.len()], i)),
            1 => json!({"$numberInt": ((i * 7 + f) % 100_000).to_string()}),
            2 => json!({"$numberLong": (i as i64 * 1_000_003 + f as i64).to_string()}),
            3 => json!({"$numberDouble": format!("{}", (i as f64) * 0.25 + f as f64)}),
            4 => json!((i + f).is_multiple_of(2)),
            5 => json!({"$date": {"$numberLong": (1_700_000_000_000_i64 + i as i64 * 60_000).to_string()}}),
            6 => json!({"$oid": format!("{:024x}", i * 31 + f)}),
            7 => {
                if i.is_multiple_of(3) {
                    Value::Null
                } else {
                    json!(format!("note {i}"))
                }
            }
            8 => json!({"city": WORDS[i % WORDS.len()], "zip": {"$numberInt": (10_000 + i % 900).to_string()}}),
            _ => json!([{"$numberInt": "1"}, {"$numberInt": (i % 10).to_string()}, "x"]),
        };
        // Some fields missing in some docs (sparse columns).
        if f % 13 == 12 && i.is_multiple_of(4) {
            continue;
        }
        d.insert(key, v);
    }
    d
}

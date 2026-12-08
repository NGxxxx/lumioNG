//! Remembered "this field points at that collection" choices for following a reference (port of
//! `refMemory.ts`, reference part): prefs key `lumio.refTargets.v1`, a JSON
//! object `{ "<conn>|<db>|<coll>|<path>": { "coll": "<target>", "at": <ms> } }`, capped at 500
//! entries (oldest dropped); corrupt data is ignored. Keys come from
//! `lumio_domain::ref_target::memory_key`.

use serde_json::{json, Map, Value};

pub const KEY: &str = "lumio.refTargets.v1";
pub const REF_MEMORY_CAP: usize = 500;

fn read(stored: Option<&str>) -> Map<String, Value> {
    let Some(Value::Object(all)) = stored.and_then(|s| serde_json::from_str::<Value>(s).ok()) else { return Map::new() };
    all.into_iter()
        .filter(|(_, e)| e.get("coll").is_some_and(Value::is_string) && e.get("at").is_some_and(Value::is_number))
        .map(|(k, e)| (k, json!({ "coll": e["coll"], "at": e["at"] })))
        .collect()
}

/// The remembered target collection for `key`.
pub fn get_remembered(stored: Option<&str>, key: &str) -> Option<String> {
    read(stored).get(key)?.get("coll")?.as_str().map(String::from)
}

/// The new prefs value with `key → coll` (stamped `now`), oldest entries beyond the cap dropped.
pub fn remember(stored: Option<&str>, key: &str, coll: &str, now: i64) -> String {
    let mut all = read(stored);
    all.insert(key.to_string(), json!({ "coll": coll, "at": now }));
    if all.len() > REF_MEMORY_CAP {
        let mut keys: Vec<(String, f64)> = all.iter().map(|(k, e)| (k.clone(), e["at"].as_f64().unwrap_or(0.0))).collect();
        keys.sort_by(|a, b| a.1.total_cmp(&b.1));
        for (k, _) in keys.into_iter().take(all.len() - REF_MEMORY_CAP) {
            all.remove(&k);
        }
    }
    Value::Object(all).to_string()
}

/// The new prefs value without `key`.
pub fn forget(stored: Option<&str>, key: &str) -> String {
    let mut all = read(stored);
    all.remove(key);
    Value::Object(all).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Ported from legacy/web/src/lib/stores/refMemory.test.ts (reference part).
    #[test]
    fn remembers_overwrites_and_forgets_a_target() {
        let s = remember(None, "1|app|orders|customerId", "customers", 10);
        assert_eq!(get_remembered(Some(&s), "1|app|orders|customerId").as_deref(), Some("customers"));
        let s = remember(Some(&s), "1|app|orders|customerId", "clients", 11);
        assert_eq!(get_remembered(Some(&s), "1|app|orders|customerId").as_deref(), Some("clients"), "overwrites");
        let s = forget(Some(&s), "1|app|orders|customerId");
        assert_eq!(get_remembered(Some(&s), "1|app|orders|customerId"), None);
    }

    #[test]
    fn corrupt_storage_is_ignored() {
        assert_eq!(get_remembered(Some("not json"), "k"), None);
        assert_eq!(get_remembered(Some("[1,2]"), "k"), None);
        assert_eq!(get_remembered(Some(r#"{"k":{"coll":5,"at":1}}"#), "k"), None);
        let s = remember(Some(r#"{"bad":{"coll":"x"},"k":{"coll":"c","at":1}}"#), "n", "m", 2);
        assert_eq!(get_remembered(Some(&s), "bad"), None, "entries without a time are dropped");
        assert_eq!(get_remembered(Some(&s), "k").as_deref(), Some("c"));
    }

    #[test]
    fn caps_the_memory_dropping_the_oldest() {
        let mut s = String::new();
        for i in 0..=REF_MEMORY_CAP {
            s = remember(Some(&s), &format!("k{i}"), "c", i as i64);
        }
        assert_eq!(get_remembered(Some(&s), "k0"), None);
        assert_eq!(get_remembered(Some(&s), &format!("k{REF_MEMORY_CAP}")).as_deref(), Some("c"));
        assert_eq!(read(Some(&s)).len(), REF_MEMORY_CAP);
    }
}

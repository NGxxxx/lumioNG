//! Relationship-diagram edge decisions (port of the diagram part of `stores/refMemory.ts`): prefs
//! key `lumio.refEdges.v1`, a JSON object `{ "<conn>|<db>|<from.path->to>": { "state":
//! "confirmed" | "removed", "at": <ms> } }`, capped at 500 entries (oldest dropped); corrupt data is
//! ignored.

use std::collections::HashMap;

use serde_json::{json, Map, Value};

pub const KEY: &str = "lumio.refEdges.v1";
const CAP: usize = super::super::ref_memory::REF_MEMORY_CAP;

/// The user's verdict on one inferred edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Confirmed,
    Removed,
}

impl Decision {
    fn as_str(self) -> &'static str {
        match self {
            Decision::Confirmed => "confirmed",
            Decision::Removed => "removed",
        }
    }
}

/// Key of one diagram edge (`edge_id` is `from.path->to`); `-` for an ad-hoc connection.
pub fn edge_key(conn_id: Option<u32>, db: &str, edge_id: &str) -> String {
    format!("{}|{db}|{edge_id}", conn_id.map_or_else(|| "-".to_string(), |c| c.to_string()))
}

fn read(stored: Option<&str>) -> Map<String, Value> {
    let Some(Value::Object(all)) = stored.and_then(|s| serde_json::from_str::<Value>(s).ok()) else { return Map::new() };
    all.into_iter()
        .filter(|(_, e)| matches!(e.get("state").and_then(Value::as_str), Some("confirmed" | "removed")) && e.get("at").is_some_and(Value::is_number))
        .map(|(k, e)| (k, json!({ "state": e["state"], "at": e["at"] })))
        .collect()
}

/// Every decision of one connection + database, by edge id.
pub fn decisions(stored: Option<&str>, conn_id: Option<u32>, db: &str) -> HashMap<String, Decision> {
    let prefix = edge_key(conn_id, db, "");
    read(stored)
        .into_iter()
        .filter_map(|(k, e)| {
            let id = k.strip_prefix(&prefix)?.to_string();
            let d = if e["state"] == "removed" { Decision::Removed } else { Decision::Confirmed };
            Some((id, d))
        })
        .collect()
}

/// The new prefs value with `key` set to `d` (stamped `now`), oldest entries beyond the cap dropped.
pub fn set(stored: Option<&str>, key: &str, d: Decision, now: i64) -> String {
    let mut all = read(stored);
    all.insert(key.to_string(), json!({ "state": d.as_str(), "at": now }));
    if all.len() > CAP {
        let mut keys: Vec<(String, f64)> = all.iter().map(|(k, e)| (k.clone(), e["at"].as_f64().unwrap_or(0.0))).collect();
        keys.sort_by(|a, b| a.1.total_cmp(&b.1));
        for (k, _) in keys.into_iter().take(all.len() - CAP) {
            all.remove(&k);
        }
    }
    Value::Object(all).to_string()
}

/// The new prefs value without `key` ("Restore").
pub fn clear(stored: Option<&str>, key: &str) -> String {
    let mut all = read(stored);
    all.remove(key);
    Value::Object(all).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    // refMemory.test.ts "keeps diagram edge decisions per connection and database"
    #[test]
    fn keeps_diagram_edge_decisions_per_connection_and_database() {
        let s = set(None, &edge_key(Some(1), "shop", "orders.userId->users"), Decision::Confirmed, 1);
        let s = set(Some(&s), &edge_key(Some(1), "shop", "orders.itemId->items"), Decision::Removed, 2);
        let s = set(Some(&s), &edge_key(Some(2), "shop", "orders.userId->users"), Decision::Removed, 3);
        let d = decisions(Some(&s), Some(1), "shop");
        assert_eq!(d.len(), 2);
        assert_eq!(d["orders.userId->users"], Decision::Confirmed);
        assert_eq!(d["orders.itemId->items"], Decision::Removed);
        let s = clear(Some(&s), &edge_key(Some(1), "shop", "orders.itemId->items"));
        assert_eq!(decisions(Some(&s), Some(1), "shop").len(), 1);
        assert_eq!(decisions(Some(&s), Some(2), "shop")["orders.userId->users"], Decision::Removed);
        assert!(decisions(Some("garbage"), Some(1), "shop").is_empty());
        assert!(decisions(Some(r#"{"1|shop|a->b":{"state":"maybe","at":1}}"#), Some(1), "shop").is_empty());
        assert_eq!(edge_key(None, "d", "x"), "-|d|x");
    }

    #[test]
    fn caps_at_the_oldest_entries() {
        let mut s = String::new();
        for i in 0..=CAP {
            s = set(Some(&s), &format!("1|d|e{i}"), Decision::Removed, i as i64);
        }
        let d = decisions(Some(&s), Some(1), "d");
        assert_eq!(d.len(), CAP);
        assert!(!d.contains_key("e0"), "the oldest decision goes");
    }
}

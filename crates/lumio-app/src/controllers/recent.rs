//! Collections opened lately (port of `recentCollections.svelte.ts`): the command palette's "Recent"
//! group. Same prefs key and JSON as 0.6.0 — `[{connId: number | null, db, coll}]`, newest first,
//! at most 20.

use lumio_domain::palette::RecentCollection;
use serde_json::{json, Value};

/// 0.6.0 `RECENT_COLLECTIONS_KEY`.
pub const KEY: &str = "lumio.recentCollections.v1";
const CAP: usize = 20;

/// The stored list; entries of the wrong shape are skipped, an unreadable value is empty.
pub fn read(raw: Option<&str>) -> Vec<RecentCollection> {
    let Some(Value::Array(items)) = raw.and_then(|r| serde_json::from_str::<Value>(r).ok()) else { return Vec::new() };
    items
        .iter()
        .filter_map(|c| {
            let db = c.get("db")?.as_str()?;
            let coll = c.get("coll")?.as_str()?;
            let conn_id = match c.get("connId")? {
                Value::Null => None,
                Value::Number(n) => Some(n.as_i64()?),
                _ => return None,
            };
            Some(RecentCollection { conn_id, db: db.into(), coll: coll.into() })
        })
        .take(CAP)
        .collect()
}

/// The list after opening `db.coll` on `conn_id` (moved to the front, capped), as stored JSON;
/// `None` when it is already the newest entry (nothing to write).
pub fn touch(raw: Option<&str>, conn_id: Option<i64>, db: &str, coll: &str) -> Option<String> {
    let list = read(raw);
    let same = |c: &RecentCollection| c.conn_id == conn_id && c.db == db && c.coll == coll;
    if list.first().is_some_and(same) {
        return None;
    }
    let mut next = vec![RecentCollection { conn_id, db: db.into(), coll: coll.into() }];
    next.extend(list.into_iter().filter(|c| !same(c)));
    next.truncate(CAP);
    let v: Vec<Value> = next.iter().map(|c| json!({ "connId": c.conn_id, "db": c.db, "coll": c.coll })).collect();
    Some(Value::Array(v).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touch_moves_an_entry_to_the_front_without_duplicates() {
        let a = touch(None, Some(1), "shop", "orders").unwrap();
        let b = touch(Some(&a), None, "logs", "events").unwrap();
        let c = touch(Some(&b), Some(1), "shop", "orders").unwrap();
        let list = read(Some(&c));
        assert_eq!(list.len(), 2);
        assert_eq!((list[0].conn_id, list[0].db.as_str(), list[0].coll.as_str()), (Some(1), "shop", "orders"));
        assert_eq!(list[1].conn_id, None, "ad-hoc sessions are kept with a null connId");
        assert_eq!(touch(Some(&c), Some(1), "shop", "orders"), None, "already the newest: nothing written");
    }

    #[test]
    fn the_list_is_capped_at_twenty() {
        let mut raw: Option<String> = None;
        for i in 0..25 {
            raw = touch(raw.as_deref(), Some(1), "d", &format!("c{i}"));
        }
        let list = read(raw.as_deref());
        assert_eq!(list.len(), 20);
        assert_eq!(list[0].coll, "c24");
    }

    #[test]
    fn keeps_the_0_6_0_json_and_skips_bad_entries() {
        let raw = r#"[{"connId":3,"db":"a","coll":"b"},{"db":"x"},{"connId":"7","db":"a","coll":"c"},{"connId":null,"db":"a","coll":"d"}]"#;
        let list = read(Some(raw));
        assert_eq!(list.iter().map(|c| c.coll.as_str()).collect::<Vec<_>>(), ["b", "d"]);
        assert!(read(Some("not json")).is_empty());
        assert!(read(Some(r#"{"db":"a"}"#)).is_empty());
        let out = touch(Some(raw), Some(3), "a", "z").unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v[0], json!({ "connId": 3, "db": "a", "coll": "z" }));
        assert_eq!(v[2], json!({ "connId": null, "db": "a", "coll": "d" }));
    }
}

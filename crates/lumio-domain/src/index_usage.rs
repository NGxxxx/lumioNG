//! Classify index usage (`$indexStats`), detect redundant indexes, order rows for the Indexes
//! table. Port of `indexUsage.ts`. Times are epoch milliseconds as `f64` (JS numbers).

use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::extjson::{date_iso_from_ext, num_from_ext};
use crate::indexes::IndexInfo;
use crate::js_compat::{js_string, parse_iso_ms};

const DAY_MS: f64 = 86_400_000.0;

/// Below this many days of usage data, conclusions are low-confidence (no "suggested" badge).
pub const LOW_CONFIDENCE_DAYS: u32 = 7;

#[derive(Debug, Clone, PartialEq)]
pub struct IndexUsage {
    pub name: String,
    pub ops: f64,
    pub since: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexStatus {
    InUse,
    Rare,
    Unused,
    Hidden,
    ProtectedId,
    ProtectedUnique,
    ProtectedTtl,
    ProtectedShardKey,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IndexRow {
    pub info: IndexInfo,
    pub usage: Option<IndexUsage>,
    pub size: Option<f64>,
    pub status: IndexStatus,
    pub redundant_with: Option<String>,
}

fn since_ms(v: Option<&Value>) -> f64 {
    v.and_then(date_iso_from_ext).and_then(|iso| parse_iso_ms(&iso)).unwrap_or(0.0)
}

/// Parse `$indexStats` entries (ExtJSON text). Same-name entries (one per shard) are merged:
/// ops summed, latest `since`. Order follows first appearance. JS threw on malformed text; so does this.
pub fn parse_index_stats<S: AsRef<str>>(texts: &[S]) -> Result<Vec<IndexUsage>, serde_json::Error> {
    let mut out: Vec<IndexUsage> = Vec::new();
    for t in texts {
        let doc: Map<String, Value> = serde_json::from_str(t.as_ref())?;
        let name = doc.get("name").filter(|v| !v.is_null()).map(js_string).unwrap_or_default();
        let acc = doc.get("accesses");
        let ops = acc.and_then(|a| a.get("ops")).and_then(num_from_ext).unwrap_or(0.0);
        let since = since_ms(acc.and_then(|a| a.get("since")));
        match out.iter_mut().find(|u| u.name == name) {
            Some(prev) => {
                prev.ops += ops;
                prev.since = prev.since.max(since);
            }
            None => out.push(IndexUsage { name, ops, since }),
        }
    }
    Ok(out)
}

fn is_shard_key_prefix<S: AsRef<str>>(idx: &IndexInfo, shard_key: Option<&[S]>) -> bool {
    match shard_key {
        Some(k) if !k.is_empty() && k.len() <= idx.entries.len() => {
            k.iter().zip(&idx.entries).all(|(f, e)| e.field == f.as_ref())
        }
        _ => false,
    }
}

/// Status of one index. Precedence: `_id_`, hidden, unique, TTL, shard-key prefix, then usage.
/// Without usage data the index is `InUse` (never suggested). Rare = < 1 op/day since `since`
/// and larger than the mean index size.
pub fn classify<S: AsRef<str>>(
    idx: &IndexInfo,
    usage: Option<&IndexUsage>,
    size_bytes: Option<f64>,
    mean_size: f64,
    now: f64,
    shard_key: Option<&[S]>,
) -> IndexStatus {
    if idx.is_id {
        return IndexStatus::ProtectedId;
    }
    if idx.hidden {
        return IndexStatus::Hidden;
    }
    if idx.unique {
        return IndexStatus::ProtectedUnique;
    }
    if idx.ttl.is_some() {
        return IndexStatus::ProtectedTtl;
    }
    if is_shard_key_prefix(idx, shard_key) {
        return IndexStatus::ProtectedShardKey;
    }
    let Some(u) = usage else { return IndexStatus::InUse };
    if u.ops == 0.0 {
        return IndexStatus::Unused;
    }
    let days = ((now - u.since) / DAY_MS).max(1.0);
    if u.ops / days < 1.0 && size_bytes.is_some_and(|s| s > mean_size) {
        IndexStatus::Rare
    } else {
        IndexStatus::InUse
    }
}

fn excluded_from_redundancy(i: &IndexInfo) -> bool {
    i.is_id || i.unique || i.partial || i.sparse || i.ttl.is_some()
}

/// Name of the first index (list order) whose key pattern strictly extends `idx`'s with the same
/// fields, directions and collation. Unique/partial/sparse/TTL/`_id_` indexes are never compared
/// (either side); a hidden index never covers another.
pub fn redundant_with(idx: &IndexInfo, all: &[IndexInfo]) -> Option<String> {
    if excluded_from_redundancy(idx) {
        return None;
    }
    let n = idx.entries.len();
    all.iter()
        .filter(|o| !std::ptr::eq(*o, idx) && o.name != idx.name)
        .filter(|o| !excluded_from_redundancy(o) && !o.hidden && o.entries.len() > n && o.collation == idx.collation)
        .find(|o| idx.entries.iter().zip(&o.entries).all(|(e, oe)| oe.field == e.field && oe.value == e.value))
        .map(|o| o.name.clone())
}

/// Whole days of usage data (from the latest `since`); `None` without usage data.
pub fn data_days(usage: &[IndexUsage], now: f64) -> Option<u64> {
    let latest = usage.iter().map(|u| u.since).fold(None, |m: Option<f64>, s| Some(m.map_or(s, |m| m.max(s))))?;
    Some(((now - latest) / DAY_MS).floor().max(0.0) as u64)
}

fn status_rank(s: IndexStatus) -> u8 {
    match s {
        IndexStatus::Unused => 0,
        IndexStatus::Rare => 1,
        _ => 2,
    }
}

/// Join index info, usage and sizes into rows: unused first, then rare, then by size desc
/// (size-less last), ties in input order.
pub fn build_index_rows<S: AsRef<str>>(
    infos: &[IndexInfo],
    usage: &[IndexUsage],
    sizes: &HashMap<String, f64>,
    now: f64,
    shard_key: Option<&[S]>,
) -> Vec<IndexRow> {
    let known: Vec<f64> = infos.iter().filter_map(|i| sizes.get(&i.name).copied()).collect();
    let mean_size = if known.is_empty() { 0.0 } else { known.iter().sum::<f64>() / known.len() as f64 };
    let mut rows: Vec<IndexRow> = infos
        .iter()
        .map(|info| {
            let u = usage.iter().rev().find(|u| u.name == info.name).cloned(); // Map: last wins
            let size = sizes.get(&info.name).copied();
            IndexRow {
                status: classify(info, u.as_ref(), size, mean_size, now, shard_key),
                redundant_with: redundant_with(info, infos),
                info: info.clone(),
                usage: u,
                size,
            }
        })
        .collect();
    // stable sort keeps input order on ties
    rows.sort_by(|a, b| {
        status_rank(a.status).cmp(&status_rank(b.status)).then_with(|| {
            let (sa, sb) = (a.size.unwrap_or(-1.0), b.size.unwrap_or(-1.0));
            sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal)
        })
    });
    rows
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnusedSummary {
    pub count: usize,
    pub bytes: f64,
}

/// Count and total size of the unused rows.
pub fn unused_summary(rows: &[IndexRow]) -> UnusedSummary {
    let unused = rows.iter().filter(|r| r.status == IndexStatus::Unused);
    UnusedSummary { count: unused.clone().count(), bytes: unused.map(|r| r.size.unwrap_or(0.0)).sum() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Topology {
    Replica,
    Sharded,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerTraits {
    /// Hidden indexes need MongoDB 4.4+ (wire version 9).
    pub can_hide: bool,
    pub topology: Option<Topology>,
    /// The member whose counters `$indexStats` reports (replica sets count on this node only).
    pub host: Option<String>,
}

/// From a `hello`/`isMaster` reply (ExtJSON text). Unknown → hiding allowed, no topology.
pub fn parse_server_traits(text: Option<&str>) -> ServerTraits {
    let unknown = ServerTraits { can_hide: true, topology: None, host: None };
    let Some(Ok(Value::Object(d))) = text.filter(|t| !t.is_empty()).map(serde_json::from_str::<Value>) else {
        return unknown;
    };
    let wire = d.get("maxWireVersion").and_then(num_from_ext);
    let topology = if d.get("msg").and_then(Value::as_str) == Some("isdbgrid") {
        Some(Topology::Sharded)
    } else if d.get("setName").is_some_and(Value::is_string) {
        Some(Topology::Replica)
    } else {
        None
    };
    ServerTraits {
        can_hide: wire.is_none_or(|w| w >= 9.0),
        topology,
        host: d.get("me").and_then(Value::as_str).map(str::to_string),
    }
}

/// Shard key fields from a `config.collections` document; `None` when absent/unreadable.
pub fn parse_shard_key(text: Option<&str>) -> Option<Vec<String>> {
    let v: Value = serde_json::from_str(text.filter(|t| !t.is_empty())?).ok()?;
    Some(v.get("key")?.as_object()?.keys().cloned().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexes::{IndexEntry, IndexKeyValue};
    use serde_json::json;

    const DAY: f64 = 86_400_000.0;
    fn now() -> f64 {
        parse_iso_ms("2026-10-15").unwrap()
    }
    const NO_KEY: Option<&[&str]> = None;

    fn idx(name: &str, entries: &[(&str, f64)]) -> IndexInfo {
        IndexInfo {
            name: name.into(),
            entries: entries.iter().map(|(f, v)| IndexEntry { field: f.to_string(), value: IndexKeyValue::Num(*v) }).collect(),
            unique: false,
            sparse: false,
            ttl: None,
            is_id: name == "_id_",
            hidden: false,
            partial: false,
            collation: None,
        }
    }
    fn use_(name: &str, ops: f64, days_ago: f64) -> IndexUsage {
        IndexUsage { name: name.into(), ops, since: now() - days_ago * DAY }
    }
    fn stat_text(name: &str, ops: &str, since: Value, shard: Option<&str>) -> String {
        let mut v = json!({"name": name, "key": {"a": {"$numberInt": "1"}}, "host": "h:27017"});
        if let Some(s) = shard {
            v["shard"] = s.into();
        }
        v["accesses"] = json!({"ops": {"$numberLong": ops}, "since": since});
        v.to_string()
    }
    fn date_long(ms: f64) -> Value {
        json!({"$date": {"$numberLong": (ms as i64).to_string()}})
    }

    #[test]
    fn parses_canonical_entries() {
        let since = now() - 5.0 * DAY;
        assert_eq!(
            parse_index_stats(&[stat_text("a_1", "42", date_long(since), None)]).unwrap(),
            [IndexUsage { name: "a_1".into(), ops: 42.0, since }]
        );
    }
    #[test]
    fn accepts_relaxed_iso_date() {
        let r = parse_index_stats(&[stat_text("a_1", "1", json!({"$date": "2026-10-10T00:00:00Z"}), None)]).unwrap();
        assert_eq!(r[0].since, parse_iso_ms("2026-10-10T00:00:00Z").unwrap());
    }
    #[test]
    fn sums_two_shards_and_takes_the_later_since() {
        let (early, late) = (now() - 9.0 * DAY, now() - 2.0 * DAY);
        let r = parse_index_stats(&[
            stat_text("a_1", "3", date_long(early), Some("s0")),
            stat_text("a_1", "4", date_long(late), Some("s1")),
            stat_text("_id_", "1", date_long(early), Some("s0")),
        ])
        .unwrap();
        assert_eq!(r, [IndexUsage { name: "a_1".into(), ops: 7.0, since: late }, IndexUsage { name: "_id_".into(), ops: 1.0, since: early }]);
    }

    fn cls(i: &IndexInfo, u: Option<&IndexUsage>, size: f64, mean: f64, key: Option<&[&str]>) -> IndexStatus {
        classify(i, u, Some(size), mean, now(), key)
    }

    #[test]
    fn protected_indexes_are_never_unused() {
        assert_eq!(cls(&idx("_id_", &[("_id", 1.0)]), Some(&use_("_id_", 0.0, 10.0)), 1e9, 1.0, None), IndexStatus::ProtectedId);
        let u = IndexInfo { unique: true, ..idx("e_1", &[("e", 1.0)]) };
        assert_eq!(cls(&u, Some(&use_("e_1", 0.0, 10.0)), 1e9, 1.0, None), IndexStatus::ProtectedUnique);
        let t = IndexInfo { ttl: Some(3600.0), ..idx("t_1", &[("t", 1.0)]) };
        assert_eq!(cls(&t, Some(&use_("t_1", 0.0, 10.0)), 1e9, 1.0, None), IndexStatus::ProtectedTtl);
        let r = idx("r_1_x_1", &[("r", 1.0), ("x", 1.0)]);
        assert_eq!(cls(&r, Some(&use_("r_1_x_1", 0.0, 10.0)), 1e9, 1.0, Some(&["r"])), IndexStatus::ProtectedShardKey);
    }
    #[test]
    fn shard_key_must_be_a_prefix_in_order() {
        let i = idx("x_1_r_1", &[("x", 1.0), ("r", 1.0)]);
        let u = use_("x_1_r_1", 0.0, 10.0);
        assert_eq!(cls(&i, Some(&u), 10.0, 1.0, Some(&["r"])), IndexStatus::Unused);
        assert_eq!(cls(&i, Some(&u), 10.0, 1.0, Some(&["x", "r"])), IndexStatus::ProtectedShardKey);
        assert_eq!(cls(&i, Some(&u), 10.0, 1.0, Some(&[])), IndexStatus::Unused);
        assert_eq!(cls(&i, Some(&u), 10.0, 1.0, None), IndexStatus::Unused);
    }
    #[test]
    fn unused_when_0_ops() {
        assert_eq!(cls(&idx("a_1", &[("a", 1.0)]), Some(&use_("a_1", 0.0, 10.0)), 10.0, 100.0, None), IndexStatus::Unused);
    }
    #[test]
    fn rare_2_ops_over_10_days_and_size_over_mean() {
        assert_eq!(cls(&idx("a_1", &[("a", 1.0)]), Some(&use_("a_1", 2.0, 10.0)), 500.0, 100.0, None), IndexStatus::Rare);
    }
    #[test]
    fn not_rare_when_size_at_most_mean() {
        assert_eq!(cls(&idx("a_1", &[("a", 1.0)]), Some(&use_("a_1", 2.0, 10.0)), 100.0, 100.0, None), IndexStatus::InUse);
    }
    #[test]
    fn in_use_with_at_least_1_op_per_day() {
        assert_eq!(cls(&idx("a_1", &[("a", 1.0)]), Some(&use_("a_1", 50.0, 10.0)), 500.0, 100.0, None), IndexStatus::InUse);
    }
    #[test]
    fn days_is_at_least_1() {
        let u = IndexUsage { name: "a_1".into(), ops: 0.5, since: now() - DAY / 2.0 };
        assert_eq!(cls(&idx("a_1", &[("a", 1.0)]), Some(&u), 500.0, 100.0, None), IndexStatus::Rare);
    }
    #[test]
    fn hidden_wins_over_unused() {
        let h = IndexInfo { hidden: true, ..idx("a_1", &[("a", 1.0)]) };
        assert_eq!(cls(&h, Some(&use_("a_1", 0.0, 10.0)), 10.0, 1.0, None), IndexStatus::Hidden);
    }
    #[test]
    fn no_usage_data_is_in_use() {
        assert_eq!(cls(&idx("a_1", &[("a", 1.0)]), None, 1e9, 1.0, None), IndexStatus::InUse);
    }

    #[test]
    fn a_hidden_index_never_covers_another() {
        let a = idx("a_1", &[("a", 1.0)]);
        let ab = IndexInfo { hidden: true, ..idx("a_1_b_1", &[("a", 1.0), ("b", 1.0)]) };
        assert_eq!(redundant_with(&a, &[a.clone(), ab]), None);
    }
    #[test]
    fn a_covered_by_a_b() {
        let a = idx("a_1", &[("a", 1.0)]);
        let ab = idx("a_1_b_1", &[("a", 1.0), ("b", 1.0)]);
        let all = [a.clone(), ab.clone()];
        assert_eq!(redundant_with(&a, &all).as_deref(), Some("a_1_b_1"));
        assert_eq!(redundant_with(&ab, &all), None);
    }
    #[test]
    fn different_direction_is_not_redundant() {
        let a = idx("a_-1", &[("a", -1.0)]);
        let ab = idx("a_1_b_1", &[("a", 1.0), ("b", 1.0)]);
        assert_eq!(redundant_with(&a, &[a.clone(), ab]), None);
    }
    #[test]
    fn equal_key_pattern_is_not_a_strict_prefix() {
        let a = idx("a_1", &[("a", 1.0)]);
        let a2 = idx("a_1_other", &[("a", 1.0)]);
        assert_eq!(redundant_with(&a, &[a.clone(), a2]), None);
    }
    #[test]
    fn partial_unique_sparse_ttl_are_never_compared() {
        let ab = idx("a_1_b_1", &[("a", 1.0), ("b", 1.0)]);
        let tweaks: [fn(IndexInfo) -> IndexInfo; 4] = [
            |i| IndexInfo { partial: true, ..i },
            |i| IndexInfo { unique: true, ..i },
            |i| IndexInfo { sparse: true, ..i },
            |i| IndexInfo { ttl: Some(60.0), ..i },
        ];
        for tw in tweaks {
            let a = tw(idx("a_1", &[("a", 1.0)]));
            assert_eq!(redundant_with(&a, &[a.clone(), ab.clone()]), None);
            let plain = idx("a_1", &[("a", 1.0)]);
            let coverer = tw(idx("a_1_b_1", &[("a", 1.0), ("b", 1.0)]));
            assert_eq!(redundant_with(&plain, &[plain.clone(), coverer]), None);
        }
    }
    #[test]
    fn id_is_never_redundant() {
        let id = idx("_id_", &[("_id", 1.0)]);
        let i2 = idx("_id_1_x_1", &[("_id", 1.0), ("x", 1.0)]);
        assert_eq!(redundant_with(&id, &[id.clone(), i2]), None);
    }
    #[test]
    fn different_collation_is_not_redundant() {
        let a = IndexInfo { collation: Some(r#"{"locale":"en"}"#.into()), ..idx("a_1", &[("a", 1.0)]) };
        let ab = idx("a_1_b_1", &[("a", 1.0), ("b", 1.0)]);
        assert_eq!(redundant_with(&a, &[a.clone(), ab.clone()]), None);
        let ab2 = IndexInfo { collation: Some(r#"{"locale":"en"}"#.into()), ..idx("a_1_b_1_en", &[("a", 1.0), ("b", 1.0)]) };
        assert_eq!(redundant_with(&a, &[a.clone(), ab, ab2]).as_deref(), Some("a_1_b_1_en"));
    }
    #[test]
    fn first_match_in_list_order() {
        let a = idx("a_1", &[("a", 1.0)]);
        let ac = idx("a_1_c_1", &[("a", 1.0), ("c", 1.0)]);
        let ab = idx("a_1_b_1", &[("a", 1.0), ("b", 1.0)]);
        assert_eq!(redundant_with(&a, &[a.clone(), ac, ab]).as_deref(), Some("a_1_c_1"));
    }

    #[test]
    fn data_days_3_2_is_3() {
        assert_eq!(data_days(&[use_("a", 1.0, 3.2)], now()), Some(3));
    }
    #[test]
    fn data_days_uses_the_latest_since() {
        assert_eq!(data_days(&[use_("a", 1.0, 30.0), use_("b", 1.0, 2.5)], now()), Some(2));
    }
    #[test]
    fn data_days_empty_is_none() {
        assert_eq!(data_days(&[], now()), None);
    }
    #[test]
    fn low_confidence_days_is_7() {
        assert_eq!(LOW_CONFIDENCE_DAYS, 7);
    }

    fn fixture() -> (Vec<IndexInfo>, Vec<IndexUsage>, HashMap<String, f64>) {
        let infos = vec![
            idx("_id_", &[("_id", 1.0)]),
            idx("small_used", &[("s", 1.0)]),
            idx("big_used", &[("b", 1.0)]),
            idx("rare_1", &[("r", 1.0)]),
            idx("unused_small", &[("u", 1.0)]),
            idx("unused_big", &[("v", 1.0)]),
            idx("u_1_z_1", &[("u", 1.0), ("z", 1.0)]),
        ];
        let usage = vec![
            use_("_id_", 1000.0, 10.0),
            use_("small_used", 1000.0, 10.0),
            use_("big_used", 1000.0, 10.0),
            use_("rare_1", 2.0, 10.0),
            use_("unused_small", 0.0, 10.0),
            use_("unused_big", 0.0, 10.0),
            use_("u_1_z_1", 1000.0, 10.0),
        ];
        let sizes = [
            ("_id_", 300.0),
            ("small_used", 50.0),
            ("big_used", 800.0),
            ("rare_1", 600.0),
            ("unused_small", 100.0),
            ("unused_big", 700.0),
            ("u_1_z_1", 200.0),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        (infos, usage, sizes)
    }

    #[test]
    fn rows_order_unused_rare_then_size_desc() {
        let (i, u, s) = fixture();
        let rows = build_index_rows(&i, &u, &s, now(), NO_KEY);
        let names: Vec<&str> = rows.iter().map(|r| r.info.name.as_str()).collect();
        assert_eq!(names, ["unused_big", "unused_small", "rare_1", "big_used", "_id_", "u_1_z_1", "small_used"]);
        use IndexStatus::*;
        assert_eq!(rows.iter().map(|r| r.status).collect::<Vec<_>>(), [Unused, Unused, Rare, InUse, ProtectedId, InUse, InUse]);
    }
    #[test]
    fn rows_fill_usage_size_and_redundancy() {
        let (i, u, s) = fixture();
        let rows = build_index_rows(&i, &u, &s, now(), NO_KEY);
        let us = rows.iter().find(|r| r.info.name == "unused_small").unwrap();
        assert_eq!(us.usage, Some(use_("unused_small", 0.0, 10.0)));
        assert_eq!(us.size, Some(100.0));
        assert_eq!(us.redundant_with.as_deref(), Some("u_1_z_1"));
    }
    #[test]
    fn rows_missing_usage_and_size_are_none_and_last() {
        let sizes = HashMap::from([("b_1".to_string(), 5.0)]);
        let rows = build_index_rows(&[idx("a_1", &[("a", 1.0)]), idx("b_1", &[("b", 1.0)])], &[], &sizes, now(), NO_KEY);
        let got: Vec<_> = rows.iter().map(|r| (r.info.name.as_str(), r.usage.is_none(), r.size, r.status)).collect();
        assert_eq!(got, [("b_1", true, Some(5.0), IndexStatus::InUse), ("a_1", true, None, IndexStatus::InUse)]);
    }
    #[test]
    fn rows_pass_the_shard_key_through() {
        let sizes = HashMap::from([("k_1".to_string(), 10.0)]);
        let rows = build_index_rows(&[idx("k_1", &[("k", 1.0)])], &[use_("k_1", 0.0, 10.0)], &sizes, now(), Some(&["k"]));
        assert_eq!(rows[0].status, IndexStatus::ProtectedShardKey);
    }
    #[test]
    fn unused_summary_counts_rows_and_bytes() {
        let (i, u, s) = fixture();
        assert_eq!(unused_summary(&build_index_rows(&i, &u, &s, now(), NO_KEY)), UnusedSummary { count: 2, bytes: 800.0 });
    }

    #[test]
    fn reads_hide_support_topology_and_host() {
        let t = |v: Value| parse_server_traits(Some(&v.to_string()));
        assert_eq!(
            t(json!({"maxWireVersion": {"$numberInt": "21"}, "setName": "rs0", "me": "db-1:27017"})),
            ServerTraits { can_hide: true, topology: Some(Topology::Replica), host: Some("db-1:27017".into()) }
        );
        assert_eq!(t(json!({"maxWireVersion": 8, "msg": "isdbgrid"})), ServerTraits { can_hide: false, topology: Some(Topology::Sharded), host: None });
        let unknown = ServerTraits { can_hide: true, topology: None, host: None };
        assert_eq!(t(json!({"maxWireVersion": 9})), unknown);
        assert_eq!(parse_server_traits(None), unknown);
        assert_eq!(parse_server_traits(Some("bad")), unknown);
    }
    #[test]
    fn shard_key_fields_in_order() {
        let t = json!({"_id": "shop.orders", "key": {"customerId": 1, "_id": "hashed"}}).to_string();
        assert_eq!(parse_shard_key(Some(&t)), Some(vec!["customerId".to_string(), "_id".to_string()]));
        assert_eq!(parse_shard_key(None), None);
        assert_eq!(parse_shard_key(Some("{}")), None);
    }
}

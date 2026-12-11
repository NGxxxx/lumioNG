//! Query history: record runs, group by local day, search, tolerant load. Port of `queryHistory.ts`.
//! The JSON shape (camelCase) is the one 0.6.0 persisted.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutcomeKind {
    Docs,
    Modified,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryOutcome {
    pub kind: OutcomeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// One run, without the fields `record_run` assigns (`id`, `runs`).
#[derive(Debug, Clone, PartialEq)]
pub struct RunRecord {
    pub tab_id: Option<i64>,
    pub session_label: String,
    pub conn_id: Option<i64>,
    pub db: String,
    pub script: String,
    /// Epoch milliseconds.
    pub at: i64,
    pub ms: Option<f64>,
    pub outcome: HistoryOutcome,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    pub id: String,
    pub tab_id: Option<i64>,
    pub session_label: String,
    pub conn_id: Option<i64>,
    pub db: String,
    pub script: String,
    pub at: i64,
    pub ms: Option<f64>,
    pub outcome: HistoryOutcome,
    pub runs: f64,
}

pub const HISTORY_CAP: usize = 200;
/// Largest script an entry keeps whole: the history lives in `prefs.json`, which is rewritten on
/// every change (0.6.0 had no limit).
pub const ENTRY_MAX_BYTES: usize = 64 * 1024;
/// Characters of a longer script kept as its preview.
const PREVIEW_CHARS: usize = 2_000;

/// The script as an entry keeps it: whole up to [`ENTRY_MAX_BYTES`]; a longer one becomes a block
/// comment with its size and its start, so opening it from the history never runs a cut script.
pub fn history_script(script: &str) -> String {
    if script.len() <= ENTRY_MAX_BYTES {
        return script.to_string();
    }
    let preview: String = script.chars().take(PREVIEW_CHARS).collect::<String>().replace("*/", "* /");
    format!(
        "/* Script not kept in the history: {} KB (the limit is {} KB). Its start:\n\n{preview}\n*/",
        script.len().div_ceil(1024),
        ENTRY_MAX_BYTES / 1024
    )
}

/// Records a run in a newest-first list. If the newest entry of the same (non-null) tab has the
/// same script and db, it is updated (runs+1, new at/ms/outcome/labels) and moved to the front;
/// otherwise a new entry is prepended. Capped to [`HISTORY_CAP`]; a long script is kept as
/// [`history_script`]. Never mutates `list`.
pub fn record_run(list: &[HistoryEntry], mut e: RunRecord, new_id: &mut dyn FnMut() -> String) -> Vec<HistoryEntry> {
    if e.script.len() > ENTRY_MAX_BYTES {
        e.script = history_script(&e.script);
    }
    let i = e.tab_id.and_then(|t| list.iter().position(|x| x.tab_id == Some(t)));
    let mut next: Vec<HistoryEntry> = Vec::with_capacity(list.len() + 1);
    let fill = |id: String, runs: f64, e: RunRecord| HistoryEntry {
        id,
        tab_id: e.tab_id,
        session_label: e.session_label,
        conn_id: e.conn_id,
        db: e.db,
        script: e.script,
        at: e.at,
        ms: e.ms,
        outcome: e.outcome,
        runs,
    };
    match i {
        Some(i) if list[i].script == e.script && list[i].db == e.db => {
            next.push(fill(list[i].id.clone(), list[i].runs + 1.0, e));
            next.extend(list[..i].iter().cloned());
            next.extend(list[i + 1..].iter().cloned());
        }
        _ => {
            next.push(fill(new_id(), 1.0, e));
            next.extend(list.iter().cloned());
        }
    }
    next.truncate(HISTORY_CAP);
    next
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DayKey {
    Today,
    Yesterday,
    Week,
    Older,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DayGroup {
    pub key: DayKey,
    pub entries: Vec<HistoryEntry>,
}

/// Groups a newest-first list by LOCAL calendar day relative to `now_ms`; empty groups omitted.
/// `offset_minutes(epoch_ms)` gives the local UTC offset at an instant (minutes east of UTC).
pub fn group_by_day(list: &[HistoryEntry], now_ms: i64, offset_minutes: &dyn Fn(i64) -> i32) -> Vec<DayGroup> {
    let day_num = |ms: i64| (ms + i64::from(offset_minutes(ms)) * 60_000).div_euclid(86_400_000);
    let today = day_num(now_ms);
    let order = [DayKey::Today, DayKey::Yesterday, DayKey::Week, DayKey::Older];
    let mut buckets: [Vec<HistoryEntry>; 4] = Default::default();
    for e in list {
        let age = today - day_num(e.at);
        let k = match age {
            ..=0 => 0,
            1 => 1,
            2..=6 => 2,
            _ => 3,
        };
        buckets[k].push(e.clone());
    }
    order.into_iter().zip(buckets).filter(|(_, v)| !v.is_empty()).map(|(key, entries)| DayGroup { key, entries }).collect()
}

/// Case-insensitive substring search over script and db, with optional tab / errors-only filters.
pub fn search_history(list: &[HistoryEntry], q: &str, tab_id: Option<i64>, errors_only: bool) -> Vec<HistoryEntry> {
    let needle = crate::js::trim(q).to_lowercase();
    list.iter()
        .filter(|e| {
            if tab_id.is_some() && e.tab_id != tab_id {
                return false;
            }
            if errors_only && e.outcome.kind != OutcomeKind::Error {
                return false;
            }
            needle.is_empty() || e.script.to_lowercase().contains(&needle) || e.db.to_lowercase().contains(&needle)
        })
        .cloned()
        .collect()
}

/// Tolerant parse of the persisted history; never fails, drops malformed entries.
pub fn parse_stored_history(raw: Option<&str>) -> Vec<HistoryEntry> {
    let Some(raw) = raw.filter(|r| !r.is_empty()) else { return Vec::new() };
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw) else { return Vec::new() };
    items.into_iter().filter_map(|v| serde_json::from_value::<HistoryEntry>(v).ok()).take(HISTORY_CAP).collect()
}

pub fn serialize_history(list: &[HistoryEntry]) -> String {
    serde_json::to_string(list).unwrap_or_else(|_| "[]".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> RunRecord {
        RunRecord {
            tab_id: Some(1),
            session_label: "local".into(),
            conn_id: Some(1),
            db: "shop".into(),
            script: "db.a.find()".into(),
            at: 1000,
            ms: Some(5.0),
            outcome: HistoryOutcome { kind: OutcomeKind::Docs, n: Some(3.0), message: None },
        }
    }
    fn entry(id: &str) -> HistoryEntry {
        let b = base();
        HistoryEntry {
            id: id.into(),
            tab_id: b.tab_id,
            session_label: b.session_label,
            conn_id: b.conn_id,
            db: b.db,
            script: b.script,
            at: b.at,
            ms: b.ms,
            outcome: b.outcome,
            runs: 1.0,
        }
    }
    fn ids() -> impl FnMut() -> String {
        let mut i = 0;
        move || {
            i += 1;
            format!("id{i}")
        }
    }
    fn err(msg: &str) -> HistoryOutcome {
        HistoryOutcome { kind: OutcomeKind::Error, n: None, message: Some(msg.into()) }
    }

    #[test]
    fn long_scripts_are_kept_as_a_commented_preview() {
        let small = "db.a.find()";
        assert_eq!(history_script(small), small);
        let exact = "x".repeat(ENTRY_MAX_BYTES);
        assert_eq!(history_script(&exact), exact, "up to the limit the script is kept whole");
        let big = format!("db.a.insertMany([/* */{}])", "{a: 1},".repeat(20_000));
        let kept = history_script(&big);
        assert!(kept.starts_with("/* Script not kept in the history: 137 KB (the limit is 64 KB)."), "{}", &kept[..80]);
        assert!(kept.ends_with("\n*/") && kept.contains("db.a.insertMany([/* * /{a: 1},"));
        assert_eq!(kept.matches("*/").count(), 1, "one comment: nothing of the script can run");
        assert!(kept.len() < 3_000);
        // Recording twice merges like any other script.
        let rec = RunRecord { script: big.clone(), ..base() };
        let once = record_run(&[], rec.clone(), &mut ids());
        assert_eq!(once[0].script, kept);
        let twice = record_run(&once, rec, &mut ids());
        assert_eq!((twice.len(), twice[0].runs), (1, 2.0));
    }

    #[test]
    fn prepends_a_new_entry_with_runs_1() {
        let out = record_run(&[], base(), &mut ids());
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].id.as_str(), out[0].runs, out[0].script.as_str()), ("id1", 1.0, "db.a.find()"));
    }
    #[test]
    fn does_not_merge_into_an_older_entry_when_the_tabs_newest_differs() {
        let list = [HistoryEntry { script: "other".into(), ..entry("x") }, HistoryEntry { at: 1, ms: Some(1.0), ..entry("y") }];
        let out = record_run(&list, RunRecord { at: 9, ms: Some(7.0), outcome: err("boom"), ..base() }, &mut ids());
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].id, "id1");
    }
    #[test]
    fn merges_when_the_tabs_newest_matches_even_if_other_tabs_are_newer() {
        let list = [
            HistoryEntry { tab_id: Some(2), script: "zzz".into(), ..entry("t2") },
            HistoryEntry { at: 1, ms: Some(1.0), runs: 2.0, ..entry("y") },
        ];
        let out = record_run(&list, RunRecord { at: 9, ms: Some(7.0), outcome: err("boom"), ..base() }, &mut ids());
        assert_eq!(out.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["y", "t2"]);
        assert_eq!((out[0].runs, out[0].at, out[0].ms, &out[0].outcome), (3.0, 9, Some(7.0), &err("boom")));
    }
    #[test]
    fn does_not_merge_on_different_db_script_or_null_tab() {
        let list = [entry("y")];
        assert_eq!(record_run(&list, RunRecord { db: "other".into(), ..base() }, &mut ids()).len(), 2);
        assert_eq!(record_run(&list, RunRecord { script: "db.a.find() ".into(), ..base() }, &mut ids()).len(), 2);
        let nul = [HistoryEntry { tab_id: None, ..entry("n") }];
        assert_eq!(record_run(&nul, RunRecord { tab_id: None, ..base() }, &mut ids()).len(), 2);
    }
    #[test]
    fn caps_at_history_cap_dropping_the_oldest() {
        let list: Vec<_> =
            (0..HISTORY_CAP).map(|i| HistoryEntry { tab_id: None, script: format!("s{i}"), ..entry(&format!("e{i}")) }).collect();
        let out = record_run(&list, RunRecord { script: "new".into(), ..base() }, &mut ids());
        assert_eq!(out.len(), HISTORY_CAP);
        assert_eq!(out[0].script, "new");
        assert_eq!(out.last().unwrap().id, format!("e{}", HISTORY_CAP - 2));
    }
    #[test]
    fn never_mutates_the_input() {
        // Enforced by the signature (`&[HistoryEntry]`); checked anyway.
        let list = vec![entry("y")];
        let snap = list.clone();
        record_run(&list, base(), &mut ids());
        record_run(&list, RunRecord { script: "q".into(), ..base() }, &mut ids());
        assert_eq!(list, snap);
    }

    // groupByDay: local time is UTC+7 here (JS used the machine zone).
    const OFF: i32 = 7 * 60;
    fn local(y: i64, mo: u32, d: u32, h: i64, mi: i64, s: i64, ms: i64) -> i64 {
        let days = crate::js::parse_iso_ms(&format!("{y:04}-{mo:02}-{d:02}")).unwrap() as i64;
        days + h * 3_600_000 + mi * 60_000 + s * 1000 + ms - i64::from(OFF) * 60_000
    }
    fn now() -> i64 {
        local(2026, 10, 15, 12, 0, 0, 0)
    }
    fn key(t: i64) -> DayKey {
        group_by_day(&[HistoryEntry { at: t, ..entry("e") }], now(), &|_| OFF)[0].key
    }

    #[test]
    fn buckets_by_local_calendar_day_with_boundaries() {
        assert_eq!(key(local(2026, 10, 15, 0, 0, 0, 0)), DayKey::Today);
        assert_eq!(key(local(2026, 10, 14, 23, 59, 59, 999)), DayKey::Yesterday);
        assert_eq!(key(local(2026, 10, 14, 0, 0, 0, 0)), DayKey::Yesterday);
        assert_eq!(key(local(2026, 10, 13, 23, 59, 59, 999)), DayKey::Week);
        assert_eq!(key(local(2026, 10, 9, 0, 0, 0, 0)), DayKey::Week);
        assert_eq!(key(local(2026, 10, 8, 23, 59, 59, 0)), DayKey::Older);
    }
    #[test]
    fn omits_empty_groups_and_keeps_order() {
        let list = [
            HistoryEntry { at: local(2026, 10, 15, 9, 0, 0, 0), ..entry("a") },
            HistoryEntry { at: local(2026, 10, 14, 9, 0, 0, 0), ..entry("b") },
            HistoryEntry { at: local(2026, 10, 1, 9, 0, 0, 0), ..entry("c") },
            HistoryEntry { at: local(2026, 9, 1, 9, 0, 0, 0), ..entry("d") },
        ];
        let g = group_by_day(&list, now(), &|_| OFF);
        assert_eq!(g.iter().map(|x| x.key).collect::<Vec<_>>(), [DayKey::Today, DayKey::Yesterday, DayKey::Older]);
        assert_eq!(g[2].entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["c", "d"]);
        assert!(group_by_day(&[], now(), &|_| OFF).is_empty());
    }

    fn search_list() -> Vec<HistoryEntry> {
        vec![
            HistoryEntry { script: "db.Orders.find()".into(), db: "shop".into(), tab_id: Some(1), ..entry("1") },
            HistoryEntry { script: "db.users.find()".into(), db: "crm".into(), tab_id: Some(2), outcome: err("x"), ..entry("2") },
            HistoryEntry { script: "db.users.count()".into(), db: "shop".into(), tab_id: Some(1), outcome: err("y"), ..entry("3") },
        ]
    }
    fn sids(v: Vec<HistoryEntry>) -> Vec<String> {
        v.into_iter().map(|e| e.id).collect()
    }
    #[test]
    fn empty_query_returns_all() {
        assert_eq!(search_history(&search_list(), "", None, false).len(), 3);
    }
    #[test]
    fn search_is_case_insensitive_over_script_and_db() {
        assert_eq!(sids(search_history(&search_list(), "ORDERS", None, false)), ["1"]);
        assert_eq!(sids(search_history(&search_list(), "CRM", None, false)), ["2"]);
    }
    #[test]
    fn filters_by_tab_and_errors_only() {
        let l = search_list();
        assert_eq!(sids(search_history(&l, "", Some(1), false)), ["1", "3"]);
        assert_eq!(sids(search_history(&l, "", None, true)), ["2", "3"]);
        assert_eq!(sids(search_history(&l, "users", Some(1), true)), ["3"]);
    }

    #[test]
    fn parse_returns_empty_for_null_garbage_and_non_arrays() {
        for raw in [None, Some("{not json"), Some(r#"{"a":1}"#), Some("42")] {
            assert!(parse_stored_history(raw).is_empty());
        }
    }
    #[test]
    fn parse_round_trips_valid_entries_and_drops_invalid_ones() {
        let good = HistoryEntry {
            tab_id: None,
            conn_id: None,
            ms: None,
            outcome: HistoryOutcome { kind: OutcomeKind::Modified, n: Some(2.0), message: None },
            ..entry("g")
        };
        let mut bad1 = serde_json::to_value(entry("bad1")).unwrap();
        bad1["script"] = 5.into();
        let mut bad2 = serde_json::to_value(entry("bad2")).unwrap();
        bad2["outcome"] = serde_json::json!({"kind": "weird"});
        let mut bad3 = serde_json::to_value(entry("bad3")).unwrap();
        bad3["at"] = "now".into();
        let raw = serde_json::json!([serde_json::to_value(&good).unwrap(), bad1, bad2, bad3, null, "str", {"id": "only"}]);
        assert_eq!(parse_stored_history(Some(&raw.to_string())), vec![good]);
    }
    #[test]
    fn parse_caps_to_history_cap() {
        let many: Vec<_> = (0..HISTORY_CAP + 20).map(|i| entry(&format!("e{i}"))).collect();
        assert_eq!(parse_stored_history(Some(&serialize_history(&many))).len(), HISTORY_CAP);
    }
}

//! Query history (port of `stores/queryHistory.svelte.ts` + `QueryHistoryPanel.svelte`): every
//! user-started run, kept in prefs under the 0.6.0 key `lumio.queryHistory.v1`; recording follows
//! the 0.6.0 setting `lumio.recordQueryHistory` (on unless "false").

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Mutex;

use lumio_domain::query_history::{group_by_day, parse_stored_history, record_run, search_history, serialize_history, DayKey, HistoryEntry, OutcomeKind, RunRecord};

use crate::bridge::lock;
use crate::msg::{msg, raw};
use crate::prefs::Prefs;
use crate::HistoryRow;

pub const HISTORY_KEY: &str = "lumio.queryHistory.v1";
pub const RECORD_KEY: &str = "lumio.recordQueryHistory";

pub fn record_enabled(prefs: &Prefs) -> bool {
    prefs.get(RECORD_KEY).as_deref() != Some("false")
}

pub struct History {
    list: Mutex<Vec<HistoryEntry>>,
    seq: AtomicI64,
}

/// JS `Number.prototype.toString(36)` of a non-negative integer.
fn base36(mut n: i64) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n <= 0 {
        return "0".into();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

impl History {
    pub fn load(prefs: &Prefs, now_ms: i64) -> History {
        History { list: Mutex::new(parse_stored_history(prefs.get(HISTORY_KEY).as_deref())), seq: AtomicI64::new(now_ms) }
    }

    pub fn entries(&self) -> Vec<HistoryEntry> {
        lock(&self.list).clone()
    }

    pub fn get(&self, id: &str) -> Option<HistoryEntry> {
        lock(&self.list).iter().find(|e| e.id == id).cloned()
    }

    /// One user-started run; ignored when recording is off.
    pub fn record(&self, prefs: &Prefs, e: RunRecord) {
        if !record_enabled(prefs) {
            return;
        }
        let text = {
            let mut list = lock(&self.list);
            let mut new_id = || format!("h{}", base36(self.seq.fetch_add(1, Ordering::Relaxed)));
            *list = record_run(&list, e, &mut new_id);
            serialize_history(&list)
        };
        prefs.set(HISTORY_KEY, &text);
    }

    pub fn clear(&self, prefs: &Prefs) {
        lock(&self.list).clear();
        prefs.set(HISTORY_KEY, "[]");
    }
}

fn first_line(s: &str) -> String {
    s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or(s).to_string()
}

fn group_key(k: DayKey) -> &'static str {
    match k {
        DayKey::Today => "history_today",
        DayKey::Yesterday => "history_yesterday",
        DayKey::Week => "history_week",
        DayKey::Older => "history_older",
    }
}

fn outcome_msg(e: &HistoryEntry) -> crate::Msg {
    match e.outcome.kind {
        OutcomeKind::Error => raw(e.outcome.message.clone().unwrap_or_else(|| "error".into())),
        OutcomeKind::Modified => msg("history_modified", &[&e.outcome.n.map_or("?".to_string(), |n| format!("{n}"))]),
        OutcomeKind::Docs => {
            let n = e.outcome.n.unwrap_or(0.0);
            if n == 1.0 {
                msg("history_docs_one", &["1"])
            } else {
                msg("history_docs", &[&format!("{n}")])
            }
        }
    }
}

/// The panel's rows: day headers and entries, filtered like 0.6.0 (search, this tab, errors only).
pub fn rows(list: &[HistoryEntry], q: &str, tab_id: Option<i64>, errors_only: bool, expanded: Option<&str>, now_ms: i64) -> Vec<HistoryRow> {
    let found = search_history(list, q, tab_id, errors_only);
    let mut out = Vec::new();
    for g in group_by_day(&found, now_ms, &crate::local_time::utc_offset_minutes) {
        out.push(HistoryRow { header: true, group: group_key(g.key).into(), ..Default::default() });
        for e in &g.entries {
            out.push(HistoryRow {
                header: false,
                group: Default::default(),
                id: e.id.as_str().into(),
                first_line: first_line(&e.script).into(),
                script: e.script.as_str().into(),
                db: e.db.as_str().into(),
                ms: e.ms.map(|m| format!("{m} ms")).unwrap_or_default().into(),
                outcome: outcome_msg(e),
                error: e.outcome.kind == OutcomeKind::Error,
                runs: if e.runs > 1.0 { format!("{}", e.runs).into() } else { Default::default() },
                expanded: expanded == Some(e.id.as_str()),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumio_domain::query_history::HistoryOutcome;

    fn rec(tab: i64, script: &str, at: i64, error: bool) -> RunRecord {
        RunRecord {
            tab_id: Some(tab),
            session_label: "local".into(),
            conn_id: Some(1),
            db: "shop".into(),
            script: script.into(),
            at,
            ms: Some(5.0),
            outcome: if error {
                HistoryOutcome { kind: OutcomeKind::Error, n: None, message: Some("boom".into()) }
            } else {
                HistoryOutcome { kind: OutcomeKind::Docs, n: Some(1.0), message: None }
            },
        }
    }

    #[test]
    fn ids_are_base36_like_0_6_0() {
        assert_eq!(base36(0), "0");
        assert_eq!(base36(35), "z");
        assert_eq!(base36(36), "10");
    }

    #[test]
    fn rows_group_by_day_and_filter() {
        let day = 86_400_000;
        let now = 100 * day;
        let mut id = 0;
        let mut new_id = || {
            id += 1;
            format!("h{id}")
        };
        let mut list = record_run(&[], rec(1, "db.old.find()", now - 10 * day, false), &mut new_id);
        list = record_run(&list, rec(2, "db.a.find()\n  .limit(1)", now - 1000, true), &mut new_id);
        let r = rows(&list, "", None, false, Some("h2"), now);
        assert_eq!(r.len(), 4, "two headers, two entries");
        assert!(r[0].header);
        assert_eq!(r[1].first_line, "db.a.find()");
        assert!(r[1].expanded && r[1].error);
        assert_eq!(r[1].outcome.arg, "boom");
        assert_eq!(r[3].outcome.key, "history_docs_one");
        assert_eq!(rows(&list, "", Some(1), false, None, now).len(), 2, "this tab only");
        assert_eq!(rows(&list, "", None, true, None, now).len(), 2, "errors only");
        assert_eq!(rows(&list, "OLD", None, false, None, now).len(), 2, "search");
    }
}

//! "Which tabs were open last time": what is saved on quit and how it is brought back.
//! Port of `workspaceSnapshot.ts`. Only locations and query/filter text are kept (URI passwords
//! masked); a tab names its saved connection by id; ad-hoc connections are never saved. The JSON
//! shape is unchanged, so 0.6.0 snapshots stay readable.
use serde_json::{json, Value};

use crate::environment::Environment;
use crate::uri::mask_uris_in_text;

pub const SNAPSHOT_VERSION: i64 = 1;

/// `Collection`: a session's collection/database page. `Query`: a Query tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotKind {
    Collection,
    Query,
}

impl SnapshotKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SnapshotKind::Collection => "collection",
            SnapshotKind::Query => "query",
        }
    }
}

/// A tab as the app has it open right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveTab {
    pub kind: SnapshotKind,
    /// Saved connection id; `None` for an ad-hoc connection.
    pub conn_id: Option<i64>,
    pub db: Option<String>,
    pub coll: Option<String>,
    /// Collection tab: the filter box text (not applied on restore).
    pub filter_text: String,
    /// Query tab: the editor text.
    pub script_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotTab {
    pub kind: SnapshotKind,
    pub conn_id: i64,
    pub db: Option<String>,
    pub coll: Option<String>,
    pub filter_text: String,
    pub script_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceSnapshot {
    pub tabs: Vec<SnapshotTab>,
    /// Index into `tabs` of the tab in focus.
    pub active_tab: Option<usize>,
}

/// The saved-connection fields a restore needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownConnection {
    pub id: i64,
    pub label: String,
    pub environment: Environment,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedConnection {
    pub conn_id: i64,
    pub label: String,
    pub environment: Environment,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestorePlan {
    /// Tabs that can be restored (their connection still exists).
    pub tabs: Vec<SnapshotTab>,
    pub active_tab: Option<usize>,
    /// Tabs dropped because their connection was deleted.
    pub dropped: usize,
    pub tab_count: usize,
    /// DEV / STAGING connections: reconnected without asking.
    pub auto: Vec<PlannedConnection>,
    /// PROD (and unlabeled, which may well be prod): only after one explicit confirmation.
    pub confirm: Vec<PlannedConnection>,
}

/// Snapshot of the open tabs; `active_index` indexes `tabs` before ad-hoc ones are removed.
pub fn snapshot(tabs: &[LiveTab], active_index: Option<usize>) -> WorkspaceSnapshot {
    let mut kept = Vec::new();
    let mut active_tab = None;
    for (i, t) in tabs.iter().enumerate() {
        let Some(conn_id) = t.conn_id else { continue };
        if Some(i) == active_index {
            active_tab = Some(kept.len());
        }
        kept.push(SnapshotTab {
            kind: t.kind,
            conn_id,
            db: t.db.clone(),
            coll: t.coll.clone(),
            filter_text: mask_uris_in_text(&t.filter_text),
            script_text: mask_uris_in_text(&t.script_text),
        });
    }
    WorkspaceSnapshot { tabs: kept, active_tab }
}

/// The stored JSON shape (`{version, tabs: [{kind, connId, db, coll, filterText, scriptText}], activeTab}`).
pub fn snapshot_to_json(s: &WorkspaceSnapshot) -> Value {
    let tabs: Vec<Value> = s
        .tabs
        .iter()
        .map(|t| {
            json!({ "kind": t.kind.as_str(), "connId": t.conn_id, "db": t.db, "coll": t.coll,
                    "filterText": t.filter_text, "scriptText": t.script_text })
        })
        .collect();
    json!({ "version": SNAPSHOT_VERSION, "tabs": tabs, "activeTab": s.active_tab })
}

/// Reads the stored JSON back; unreadable or another version gives `None`; bad tabs are skipped.
pub fn parse_snapshot(raw: Option<&str>) -> Option<WorkspaceSnapshot> {
    let v: Value = serde_json::from_str(raw.filter(|r| !r.is_empty())?).ok()?;
    if v.get("version").and_then(Value::as_f64) != Some(SNAPSHOT_VERSION as f64) {
        return None;
    }
    let raw_tabs = v.get("tabs")?.as_array()?;
    let active = v.get("activeTab").and_then(Value::as_f64);
    let mut tabs = Vec::new();
    let mut active_tab = None;
    for (i, t) in raw_tabs.iter().enumerate() {
        let kind = match t.get("kind").and_then(Value::as_str) {
            Some("collection") => SnapshotKind::Collection,
            Some("query") => SnapshotKind::Query,
            _ => continue,
        };
        // JS `typeof connId === "number"`; ids are integers.
        let Some(conn_id) = t.get("connId").and_then(Value::as_f64) else { continue };
        if active == Some(i as f64) {
            active_tab = Some(tabs.len());
        }
        let s = |k: &str| t.get(k).and_then(Value::as_str).map(String::from);
        tabs.push(SnapshotTab {
            kind,
            conn_id: conn_id as i64,
            db: s("db"),
            coll: s("coll"),
            filter_text: s("filterText").unwrap_or_default(),
            script_text: s("scriptText").unwrap_or_default(),
        });
    }
    Some(WorkspaceSnapshot { tabs, active_tab })
}

/// What to restore: tabs of deleted connections drop out; connections split into auto-connect
/// (dev/staging) and ask-first (prod/unlabeled), each listed once in first-seen order.
pub fn restore_plan(snap: &WorkspaceSnapshot, saved: &[KnownConnection]) -> RestorePlan {
    let mut tabs = Vec::new();
    let mut active_tab = None;
    let mut auto: Vec<PlannedConnection> = Vec::new();
    let mut confirm: Vec<PlannedConnection> = Vec::new();
    for (i, t) in snap.tabs.iter().enumerate() {
        let Some(c) = saved.iter().find(|c| c.id == t.conn_id) else { continue };
        if Some(i) == snap.active_tab {
            active_tab = Some(tabs.len());
        }
        tabs.push(t.clone());
        let planned = PlannedConnection { conn_id: c.id, label: c.label.clone(), environment: c.environment };
        let list = if matches!(c.environment, Environment::Dev | Environment::Staging) { &mut auto } else { &mut confirm };
        match list.iter_mut().find(|p| p.conn_id == c.id) {
            Some(p) => *p = planned,
            None => list.push(planned),
        }
    }
    RestorePlan { dropped: snap.tabs.len() - tabs.len(), tab_count: tabs.len(), tabs, active_tab, auto, confirm }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(conn_id: Option<i64>) -> LiveTab {
        LiveTab {
            kind: SnapshotKind::Query,
            conn_id,
            db: Some("shop".into()),
            coll: None,
            filter_text: String::new(),
            script_text: "db.a.find()".into(),
        }
    }
    fn conn(id: i64, environment: Environment, label: &str) -> KnownConnection {
        KnownConnection { id, label: label.into(), environment }
    }

    #[test]
    fn masks_uri_passwords_in_saved_text() {
        let t = LiveTab {
            script_text: "new MongoClient(\"mongodb+srv://bob:s3cret@h.example/db\"); mongodb://a:b@x".into(),
            db: Some("d".into()),
            ..live(Some(1))
        };
        let s = snapshot(&[t], None);
        assert_eq!(s.tabs[0].script_text, "new MongoClient(\"mongodb+srv://bob:****@h.example/db\"); mongodb://a:****@x");
        assert!(!snapshot_to_json(&s).to_string().contains("s3cret"));
    }

    #[test]
    fn leaves_text_without_credentials_alone() {
        let t = LiveTab {
            kind: SnapshotKind::Collection,
            coll: Some("c".into()),
            filter_text: "{\"a\":\"mongodb://host/db\"}".into(),
            script_text: String::new(),
            ..live(Some(1))
        };
        assert_eq!(snapshot(&[t], None).tabs[0].filter_text, "{\"a\":\"mongodb://host/db\"}");
    }

    #[test]
    fn excludes_adhoc_connections() {
        let s = snapshot(&[live(None), LiveTab { script_text: "keep".into(), ..live(Some(2)) }], Some(1));
        assert_eq!(s.tabs.len(), 1);
        assert_eq!(s.tabs[0].conn_id, 2);
        assert_eq!(s.active_tab, Some(0));
    }

    #[test]
    fn drops_active_marker_of_adhoc_tab() {
        assert_eq!(snapshot(&[live(None), live(Some(1))], Some(0)).active_tab, None);
    }

    #[test]
    fn keeps_only_text_and_location() {
        let s = snapshot(&[live(Some(1))], None);
        let j = snapshot_to_json(&s);
        let mut keys: Vec<&String> = j["tabs"][0].as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(keys, ["coll", "connId", "db", "filterText", "kind", "scriptText"]);
    }

    #[test]
    fn parse_round_trips_and_rejects_junk() {
        let s = snapshot(&[live(Some(1))], Some(0));
        assert_eq!(parse_snapshot(Some(&snapshot_to_json(&s).to_string())), Some(s));
        assert_eq!(parse_snapshot(None), None);
        assert_eq!(parse_snapshot(Some("{")), None);
        assert_eq!(parse_snapshot(Some("{\"version\":99,\"tabs\":[]}")), None);
        assert_eq!(parse_snapshot(Some("{\"version\":1,\"tabs\":[{\"kind\":\"x\"}]}")).unwrap().tabs, vec![]);
    }

    #[test]
    fn auto_connects_dev_and_staging() {
        let snap = snapshot(&[live(Some(1)), live(Some(2))], None);
        let plan = restore_plan(&snap, &[conn(1, Environment::Dev, "c1"), conn(2, Environment::Staging, "c2")]);
        assert_eq!(plan.auto.iter().map(|c| c.conn_id).collect::<Vec<_>>(), [1, 2]);
        assert!(plan.confirm.is_empty());
    }

    #[test]
    fn prod_tabs_require_confirmation() {
        let snap = snapshot(&[live(Some(1)), live(Some(3))], None);
        let plan = restore_plan(&snap, &[conn(1, Environment::Dev, "c1"), conn(3, Environment::Prod, "Live")]);
        assert_eq!(plan.auto.iter().map(|c| c.conn_id).collect::<Vec<_>>(), [1]);
        assert_eq!(plan.confirm, vec![PlannedConnection { conn_id: 3, label: "Live".into(), environment: Environment::Prod }]);
        assert_eq!(plan.tab_count, 2);
    }

    #[test]
    fn unlabeled_is_like_prod() {
        let plan = restore_plan(&snapshot(&[live(Some(1))], None), &[conn(1, Environment::Unset, "c1")]);
        assert!(plan.auto.is_empty());
        assert_eq!(plan.confirm.len(), 1);
    }

    #[test]
    fn drops_tabs_for_deleted_connections() {
        let snap = snapshot(&[live(Some(1)), live(Some(9))], Some(1));
        let plan = restore_plan(&snap, &[conn(1, Environment::Dev, "c1")]);
        assert_eq!(plan.tabs.iter().map(|t| t.conn_id).collect::<Vec<_>>(), [1]);
        assert_eq!(plan.dropped, 1);
        assert_eq!(plan.active_tab, None);
    }

    #[test]
    fn lists_each_connection_once_and_keeps_active() {
        let snap = snapshot(&[live(Some(1)), LiveTab { script_text: "b".into(), ..live(Some(1)) }], Some(1));
        let plan = restore_plan(&snap, &[conn(1, Environment::Dev, "c1")]);
        assert_eq!(plan.auto.len(), 1);
        assert_eq!(plan.active_tab, Some(1));
    }

    #[test]
    fn empty_snapshot_plans_nothing() {
        let plan = restore_plan(&WorkspaceSnapshot { tabs: vec![], active_tab: None }, &[conn(1, Environment::Dev, "c1")]);
        assert_eq!(plan.tab_count, 0);
    }
}

//! Pure helpers for comparing / syncing two collections (Compare tab). Port of `compare.ts`.
//! The plan types mirror `lumio_core::services::compare` (the domain crate cannot depend on core);
//! the UI layer maps between them field by field.
use std::collections::BTreeSet;

use serde_json::{json, Value};

use crate::doc::Doc;
use crate::doc_diff::{diff_docs, DocChange};
use crate::js::trim;
use crate::js_compat::{js_string, stringify};

/// A collection on a given session (the two sides may be on different clusters).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NsRef {
    pub session_id: String,
    pub db: String,
    pub coll: String,
}

/// `SrcToDst` writes into the destination, `DstToSrc` writes into the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    SrcToDst,
    DstToSrc,
}

impl Direction {
    pub fn as_str(self) -> &'static str {
        match self {
            Direction::SrcToDst => "srcToDst",
            Direction::DstToSrc => "dstToSrc",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncPlan {
    pub src: NsRef,
    pub dst: NsRef,
    pub key: String,
    pub filter: Option<String>,
    pub ignore_fields: Vec<String>,
    pub insert_missing: bool,
    pub replace_different: bool,
    pub delete_extra: bool,
    pub direction: Direction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyncCounts {
    pub insert: u64,
    pub replace: u64,
    pub delete: u64,
}

/// "a, b.c\n d" → ["a", "b.c", "d"].
pub fn parse_field_list(text: &str) -> Vec<String> {
    text.split([',', '\n']).map(trim).filter(|s| !s.is_empty()).map(String::from).collect()
}

/// Which side is read from and which is written to: `(from, to)`.
pub fn sync_ends(plan: &SyncPlan) -> (&NsRef, &NsRef) {
    match plan.direction {
        Direction::SrcToDst => (&plan.src, &plan.dst),
        Direction::DstToSrc => (&plan.dst, &plan.src),
    }
}

/// Stable identity of a plan: a dry run only counts for the plan it was run with.
pub fn plan_key(plan: &SyncPlan) -> String {
    let ignore: BTreeSet<&str> = plan.ignore_fields.iter().map(|f| trim(f)).filter(|f| !f.is_empty()).collect();
    let key = trim(&plan.key);
    stringify(&json!([
        plan.src.session_id,
        plan.src.db,
        plan.src.coll,
        plan.dst.session_id,
        plan.dst.db,
        plan.dst.coll,
        if key.is_empty() { "_id" } else { key },
        trim(plan.filter.as_deref().unwrap_or("")),
        ignore,
        plan.insert_missing,
        plan.replace_different,
        plan.delete_extra,
        plan.direction.as_str(),
    ]))
}

pub fn same_namespace(a: &NsRef, b: &NsRef) -> bool {
    a == b
}

pub fn planned_total(planned: &SyncCounts) -> u64 {
    planned.insert + planned.replace + planned.delete
}

/// Field changes the sync would make to the written side's document (empty for one-sided rows).
pub fn row_changes(src: Option<&Doc>, dst: Option<&Doc>, direction: Direction) -> Vec<DocChange> {
    let (Some(src), Some(dst)) = (src, dst) else {
        return vec![];
    };
    match direction {
        Direction::SrcToDst => diff_docs(dst, src),
        Direction::DstToSrc => diff_docs(src, dst),
    }
}

/// Short text for a key value in Canonical Extended JSON.
pub fn format_key(v: &Value) -> String {
    if let Some(o) = v.as_object() {
        if o.len() == 1 {
            let (k, x) = o.iter().next().expect("one entry");
            if matches!(k.as_str(), "$oid" | "$numberInt" | "$numberLong" | "$numberDouble" | "$numberDecimal") {
                return js_string(x);
            }
        }
    }
    stringify(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc_diff::ChangeKind;

    fn ns(s: &str) -> NsRef {
        NsRef { session_id: s.into(), db: "shop".into(), coll: "orders".into() }
    }
    fn plan() -> SyncPlan {
        SyncPlan {
            src: ns("a"),
            dst: ns("b"),
            key: "_id".into(),
            filter: None,
            ignore_fields: vec!["updatedAt".into()],
            insert_missing: true,
            replace_different: true,
            delete_extra: false,
            direction: Direction::SrcToDst,
        }
    }

    #[test]
    fn parses_field_list() {
        assert_eq!(parse_field_list(" updatedAt, meta.seen\n\n_v ,"), ["updatedAt", "meta.seen", "_v"]);
        assert!(parse_field_list("").is_empty());
    }

    #[test]
    fn direction_decides_written_side() {
        let p = plan();
        assert_eq!(sync_ends(&p), (&p.src, &p.dst));
        let r = SyncPlan { direction: Direction::DstToSrc, ..plan() };
        assert_eq!(sync_ends(&r), (&r.dst, &r.src));
    }

    #[test]
    fn plan_key_tracks_writes_not_field_order() {
        let k = plan_key(&plan());
        assert_eq!(plan_key(&SyncPlan { ignore_fields: vec!["updatedAt".into(), " ".into()], ..plan() }), k);
        assert_ne!(plan_key(&SyncPlan { direction: Direction::DstToSrc, ..plan() }), k);
        assert_ne!(plan_key(&SyncPlan { delete_extra: true, ..plan() }), k);
        assert_ne!(plan_key(&SyncPlan { filter: Some("{\"a\":1}".into()), ..plan() }), k);
        assert_ne!(plan_key(&SyncPlan { dst: ns("c"), ..plan() }), k);
        assert_eq!(
            plan_key(&SyncPlan { ignore_fields: vec!["b".into(), "a".into()], ..plan() }),
            plan_key(&SyncPlan { ignore_fields: vec!["a".into(), "b".into()], ..plan() })
        );
    }

    #[test]
    fn detects_same_namespace() {
        assert!(same_namespace(&plan().src, &plan().src.clone()));
        assert!(!same_namespace(&plan().src, &plan().dst));
    }

    #[test]
    fn sums_planned_writes() {
        assert_eq!(planned_total(&SyncCounts { insert: 2, replace: 3, delete: 4 }), 9);
    }

    #[test]
    fn row_changes_reuse_doc_diff() {
        let d = |v: Value| v.as_object().unwrap().clone();
        let src = d(json!({ "_id": 1, "a": 1, "b": 2 }));
        let dst = d(json!({ "b": 2, "_id": 1, "a": 5, "c": 1 }));
        let changes = row_changes(Some(&src), Some(&dst), Direction::SrcToDst);
        let got: Vec<(&str, ChangeKind)> = changes.iter().map(|c| (c.path.as_str(), c.kind)).collect();
        assert_eq!(got, [("a", ChangeKind::Changed), ("c", ChangeKind::Removed)]);
        assert!(row_changes(Some(&d(json!({ "_id": 1 }))), None, Direction::SrcToDst).is_empty());
    }

    #[test]
    fn formats_key_values() {
        assert_eq!(format_key(&json!({ "$oid": "65a000000000000000000001" })), "65a000000000000000000001");
        assert_eq!(format_key(&json!({ "$numberInt": "7" })), "7");
        assert_eq!(format_key(&json!("abc")), "\"abc\"");
    }
}

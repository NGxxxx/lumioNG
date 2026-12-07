//! Namespace tree filtering. Port of `legacy/web/src/lib/domain/nsfilter.ts`.

use crate::js::trim;
use crate::namespaces::DbInfo;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NsFilterResult {
    pub databases: Vec<DbInfo>,
    /// Databases to expand, in first-match order, no duplicates (TS `Set<string>`).
    pub expand: Vec<String>,
}

/// Filter a namespace tree by a case-insensitive substring over db + collection names.
pub fn filter_namespaces(databases: &[DbInfo], query: &str) -> NsFilterResult {
    let q = trim(query).to_lowercase();
    if q.is_empty() {
        return NsFilterResult { databases: databases.to_vec(), expand: Vec::new() };
    }
    let mut out = NsFilterResult::default();
    let expand = |name: &str, out: &mut NsFilterResult| {
        if !out.expand.iter().any(|e| e == name) {
            out.expand.push(name.to_string());
        }
    };
    for db in databases {
        let name_match = db.name.to_lowercase().contains(&q);
        let matched: Vec<String> = db.collections.iter().filter(|c| c.to_lowercase().contains(&q)).cloned().collect();
        if name_match {
            out.databases.push(db.clone());
            if !matched.is_empty() {
                expand(&db.name, &mut out);
            }
        } else if !matched.is_empty() {
            out.databases.push(DbInfo { name: db.name.clone(), collections: matched });
            expand(&db.name, &mut out);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dbs() -> Vec<DbInfo> {
        let db = |n: &str, c: &[&str]| DbInfo { name: n.into(), collections: c.iter().map(|s| s.to_string()).collect() };
        vec![db("shop", &["users", "orders", "userLogs"]), db("userspace", &["sessions"]), db("analytics", &["events"])]
    }
    fn find<'a>(r: &'a NsFilterResult, name: &str) -> Option<&'a DbInfo> {
        r.databases.iter().find(|d| d.name == name)
    }

    #[test]
    fn returns_input_unchanged_for_empty_query() {
        let r = filter_namespaces(&dbs(), "  ");
        assert_eq!(r.databases, dbs());
        assert!(r.expand.is_empty());
    }
    #[test]
    fn matches_collections_case_insensitively_and_keeps_only_matches() {
        let r = filter_namespaces(&dbs(), "USER");
        assert_eq!(find(&r, "shop").unwrap().collections, ["users", "userLogs"]);
        assert!(r.expand.contains(&"shop".to_string()));
    }
    #[test]
    fn keeps_a_db_whose_name_matches_with_all_its_collections() {
        let r = filter_namespaces(&dbs(), "userspace");
        assert_eq!(find(&r, "userspace").unwrap().collections, ["sessions"]);
    }
    #[test]
    fn drops_dbs_with_no_name_match_and_no_collection_match() {
        let r = filter_namespaces(&dbs(), "user");
        assert!(find(&r, "analytics").is_none());
    }
    #[test]
    fn expands_only_dbs_that_matched_via_a_collection() {
        let r = filter_namespaces(&dbs(), "sessions");
        assert_eq!(r.expand, ["userspace"]);
    }
}

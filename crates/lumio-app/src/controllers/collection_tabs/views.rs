//! Pure state of the data view: the one cached collection view per session (0.6.0 `collectionViews`),
//! the one-shot pending filter (`pendingFilter`), the workspace filter seed, and the staged cell
//! edits (`pendingEdits`, kept per namespace so they outlive the view).

use std::collections::{HashMap, HashSet};

use lumio_domain::pending_edits::{stage_edit, PendingEdit};

type Ns = (String, String, String);

fn ns(session: &str, db: &str, coll: &str) -> Ns {
    (session.into(), db.into(), coll.into())
}

/// At most one view per session; ids are never reused.
#[derive(Default)]
pub struct ViewCache {
    /// `(session, db, coll, version, view id)`.
    entries: Vec<(String, String, String, u64, u64)>,
    next: u64,
}

impl ViewCache {
    /// `(view id, is_new, evicted ids)`. A different collection or version replaces the session's view.
    pub fn get_or_create(&mut self, session: &str, db: &str, coll: &str, version: u64) -> (u64, bool, Vec<u64>) {
        if let Some(e) = self.entries.iter().find(|e| e.0 == session && e.1 == db && e.2 == coll && e.3 == version) {
            return (e.4, false, Vec::new());
        }
        let evicted = self.dispose_session(session);
        self.next += 1;
        let id = self.next;
        self.entries.push((session.into(), db.into(), coll.into(), version, id));
        (id, true, evicted)
    }

    /// Removes the session's view; returns its id.
    pub fn dispose_session(&mut self, session: &str) -> Vec<u64> {
        let ids = self.entries.iter().filter(|e| e.0 == session).map(|e| e.4).collect();
        self.entries.retain(|e| e.0 != session);
        ids
    }

    #[cfg(test)]
    pub fn id_of(&self, session: &str, db: &str, coll: &str) -> Option<u64> {
        self.entries.iter().find(|e| e.0 == session && e.1 == db && e.2 == coll).map(|e| e.4)
    }
}

/// A filter to apply when a namespace is next opened; taken once (0.6.0 `pendingFilter`).
#[derive(Default)]
pub struct PendingFilters(HashMap<Ns, String>);

impl PendingFilters {
    pub fn set(&mut self, session: &str, db: &str, coll: &str, filter: &str) {
        self.0.insert(ns(session, db, coll), filter.into());
    }

    pub fn take(&mut self, session: &str, db: &str, coll: &str) -> Option<String> {
        self.0.remove(&ns(session, db, coll))
    }
}

/// Workspace restore: a filter typed into the box but never applied. Taken once.
#[derive(Default)]
pub struct SeededFilters(HashMap<Ns, String>);

impl SeededFilters {
    pub fn set(&mut self, session: &str, db: &str, coll: &str, filter: &str) {
        self.0.insert(ns(session, db, coll), filter.into());
    }

    pub fn take(&mut self, session: &str, db: &str, coll: &str) -> Option<String> {
        self.0.remove(&ns(session, db, coll))
    }

    pub fn get(&self, session: &str, db: &str, coll: &str) -> Option<&str> {
        self.0.get(&ns(session, db, coll)).map(String::as_str)
    }
}

/// Staged cell edits per namespace; independent of the view cache, so they survive switching away.
/// `committing`: namespaces with a commit in flight (0.6.0 `pendingEdits.committing`).
#[derive(Default)]
pub struct PendingEdits(HashMap<Ns, Vec<PendingEdit>>, HashSet<Ns>);

impl PendingEdits {
    pub fn list(&self, session: &str, db: &str, coll: &str) -> &[PendingEdit] {
        self.0.get(&ns(session, db, coll)).map_or(&[], Vec::as_slice)
    }

    pub fn stage(&mut self, session: &str, db: &str, coll: &str, edit: PendingEdit) {
        let key = ns(session, db, coll);
        let next = stage_edit(self.0.get(&key).map_or(&[], Vec::as_slice), edit);
        if next.is_empty() {
            self.0.remove(&key);
        } else {
            self.0.insert(key, next);
        }
    }

    /// Starts a commit: the edits to write, or `None` if there are none or one is already in flight.
    pub fn begin_commit(&mut self, session: &str, db: &str, coll: &str) -> Option<Vec<PendingEdit>> {
        let key = ns(session, db, coll);
        let edits = self.0.get(&key).filter(|v| !v.is_empty())?.clone();
        self.1.insert(key).then_some(edits)
    }

    /// Ends the commit: removes the edits it attempted (written, or matched no document); a failed one
    /// and those after it stay, and so do edits staged meanwhile (0.6.0 `commit`).
    pub fn finish_commit(&mut self, session: &str, db: &str, coll: &str, attempted: &[PendingEdit]) {
        let key = ns(session, db, coll);
        self.1.remove(&key);
        if let Some(list) = self.0.get_mut(&key) {
            for a in attempted {
                if let Some(i) = list.iter().position(|p| p == a) {
                    list.remove(i);
                }
            }
            if list.is_empty() {
                self.0.remove(&key);
            }
        }
    }

    #[cfg(test)]
    pub fn is_committing(&self, session: &str, db: &str, coll: &str) -> bool {
        self.1.contains(&ns(session, db, coll))
    }

    pub fn discard(&mut self, session: &str, db: &str, coll: &str) {
        self.0.remove(&ns(session, db, coll));
    }

    pub fn drop_session(&mut self, session: &str) {
        self.0.retain(|k, _| k.0 != session);
    }

    /// All staged edits.
    pub fn count(&self) -> usize {
        self.0.values().map(Vec::len).sum()
    }

    pub fn count_of(&self, session: &str) -> usize {
        self.0.iter().filter(|(k, _)| k.0 == session).map(|(_, v)| v.len()).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn edit(id: &str, path: &str, before: i64, after: i64) -> PendingEdit {
        PendingEdit { id_json: id.into(), path: path.into(), before: Some(json!(before)), after: json!(after) }
    }

    // --- collectionViews.test.ts ---

    #[test]
    fn same_session_ns_version_reuses_the_view() {
        let mut c = ViewCache::default();
        let (a, new_a, _) = c.get_or_create("s1", "db1", "coll1", 0);
        let (b, new_b, ev) = c.get_or_create("s1", "db1", "coll1", 0);
        assert_eq!(a, b);
        assert!(new_a && !new_b && ev.is_empty());
    }

    #[test]
    fn different_collection_is_a_new_view() {
        let mut c = ViewCache::default();
        let (a, ..) = c.get_or_create("s1", "db1", "collA", 0);
        let (b, new, ev) = c.get_or_create("s1", "db1", "collB", 0);
        assert_ne!(a, b);
        assert!(new);
        assert_eq!(ev, [a]);
    }

    #[test]
    fn version_bump_is_a_new_view() {
        let mut c = ViewCache::default();
        let (a, ..) = c.get_or_create("s1", "db1", "coll1", 0);
        let (b, new, ev) = c.get_or_create("s1", "db1", "coll1", 1);
        assert!(new && b != a);
        assert_eq!(ev, [a]);
    }

    #[test]
    fn switching_collection_evicts_the_previous_view() {
        let mut c = ViewCache::default();
        let (a, ..) = c.get_or_create("s1", "db1", "collA", 0);
        c.get_or_create("s1", "db1", "collB", 0);
        assert_eq!(c.id_of("s1", "db1", "collA"), None);
        let (again, new, _) = c.get_or_create("s1", "db1", "collA", 0);
        assert!(new);
        assert_ne!(again, a, "ids are never reused");
    }

    #[test]
    fn other_sessions_views_are_kept() {
        let mut c = ViewCache::default();
        let (s2, ..) = c.get_or_create("s2", "db1", "collX", 0);
        c.get_or_create("s1", "db1", "collA", 0);
        let (_, _, ev) = c.get_or_create("s1", "db1", "collB", 0);
        assert!(!ev.contains(&s2));
        let (again, new, _) = c.get_or_create("s2", "db1", "collX", 0);
        assert!(!new);
        assert_eq!(again, s2);
        assert_eq!(c.id_of("s2", "db1", "collX"), Some(s2));
    }

    #[test]
    fn dispose_session_only_evicts_that_session() {
        let mut c = ViewCache::default();
        let (s1, ..) = c.get_or_create("s1", "db1", "coll1", 0);
        let (s2, ..) = c.get_or_create("s2", "db1", "coll1", 0);
        assert_eq!(c.dispose_session("s1"), [s1]);
        assert!(c.dispose_session("s1").is_empty());
        let (s1_again, new, _) = c.get_or_create("s1", "db1", "coll1", 0);
        assert!(new && s1_again != s1);
        assert_eq!(c.get_or_create("s2", "db1", "coll1", 0), (s2, false, vec![]));
    }

    // --- pendingFilter.test.ts ---

    #[test]
    fn pending_filter_is_taken_once_per_session_and_namespace() {
        let mut p = PendingFilters::default();
        p.set("s", "shop", "customers", r#"{"_id": 1}"#);
        assert_eq!(p.take("s", "shop", "orders"), None);
        assert_eq!(p.take("t", "shop", "customers"), None);
        assert_eq!(p.take("s", "shop", "customers").as_deref(), Some(r#"{"_id": 1}"#));
        assert_eq!(p.take("s", "shop", "customers"), None);
    }

    #[test]
    fn seeded_filter_is_taken_once() {
        let mut p = SeededFilters::default();
        p.set("s", "d", "c", "{a: 1}");
        assert_eq!(p.take("s", "d", "c").as_deref(), Some("{a: 1}"));
        assert_eq!(p.take("s", "d", "c"), None);
    }

    #[test]
    fn staged_edits_survive_switching_collection_and_back() {
        let mut cache = ViewCache::default();
        let mut edits = PendingEdits::default();
        cache.get_or_create("s", "d", "a", 0);
        edits.stage("s", "d", "a", edit("1", "x", 1, 2));
        let (_, _, evicted) = cache.get_or_create("s", "d", "b", 0);
        assert_eq!(evicted.len(), 1);
        assert_eq!(edits.list("s", "d", "a").len(), 1);
        assert_eq!((edits.count(), edits.count_of("s"), edits.count_of("t")), (1, 1, 0));
        cache.get_or_create("s", "d", "a", 0);
        assert_eq!(edits.list("s", "d", "a")[0].after, json!(2));
        edits.drop_session("s");
        assert!(edits.list("s", "d", "a").is_empty());
        assert_eq!(edits.count(), 0);
    }

    #[test]
    fn staging_merges_discards_and_unstages_like_the_domain_rules() {
        let mut e = PendingEdits::default();
        e.stage("s", "d", "a", edit("1", "x", 1, 2));
        e.stage("s", "d", "a", edit("1", "x", 2, 3));
        assert_eq!((e.list("s", "d", "a").len(), e.list("s", "d", "a")[0].before.clone()), (1, Some(json!(1))));
        e.stage("s", "d", "b", edit("1", "x", 1, 2));
        e.stage("s", "d", "a", edit("1", "x", 3, 1));
        assert!(e.list("s", "d", "a").is_empty(), "back to the original un-stages");
        assert_eq!(e.count(), 1);
        e.discard("s", "d", "b");
        assert_eq!(e.count(), 0);
    }

    #[test]
    fn edits_staged_during_a_commit_survive_it() {
        let mut e = PendingEdits::default();
        e.stage("s", "d", "a", edit("1", "x", 1, 2));
        let sent = e.begin_commit("s", "d", "a").expect("commit starts");
        e.stage("s", "d", "a", edit("2", "x", 1, 5));
        e.finish_commit("s", "d", "a", &sent);
        assert_eq!(e.list("s", "d", "a"), [edit("2", "x", 1, 5)]);
        assert!(!e.is_committing("s", "d", "a"));
    }

    #[test]
    fn a_restaged_cell_keeps_its_new_value() {
        let mut e = PendingEdits::default();
        e.stage("s", "d", "a", edit("1", "x", 1, 2));
        let sent = e.begin_commit("s", "d", "a").unwrap();
        e.stage("s", "d", "a", edit("1", "x", 2, 9));
        e.finish_commit("s", "d", "a", &sent);
        assert_eq!(e.list("s", "d", "a")[0].after, json!(9));
    }

    #[test]
    fn a_second_commit_of_a_namespace_is_refused_while_one_runs() {
        let mut cache = ViewCache::default();
        let mut e = PendingEdits::default();
        cache.get_or_create("s", "d", "a", 0);
        e.stage("s", "d", "a", edit("1", "x", 1, 2));
        e.stage("s", "d", "b", edit("1", "x", 1, 2));
        let sent = e.begin_commit("s", "d", "a").unwrap();
        // Switching collection and back recreates the view; the guard is the namespace's.
        cache.get_or_create("s", "d", "b", 0);
        cache.get_or_create("s", "d", "a", 0);
        assert_eq!(e.begin_commit("s", "d", "a"), None);
        assert!(e.begin_commit("s", "d", "b").is_some(), "other namespaces are independent");
        e.finish_commit("s", "d", "a", &sent);
        e.stage("s", "d", "a", edit("3", "x", 1, 2));
        assert!(e.begin_commit("s", "d", "a").is_some(), "free again once it ended");
    }

    #[test]
    fn a_failed_commit_keeps_the_failed_edit_and_the_rest() {
        let mut e = PendingEdits::default();
        for id in ["1", "2", "3"] {
            e.stage("s", "d", "a", edit(id, "x", 1, 2));
        }
        let sent = e.begin_commit("s", "d", "a").unwrap();
        // "1" written (or matched nothing), "2" failed: "2" and "3" stay.
        e.finish_commit("s", "d", "a", &sent[..1]);
        assert_eq!(e.list("s", "d", "a"), [edit("2", "x", 1, 2), edit("3", "x", 1, 2)]);
        assert!(!e.is_committing("s", "d", "a"));
    }
}

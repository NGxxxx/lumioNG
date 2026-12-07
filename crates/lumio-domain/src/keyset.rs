//! Keyset (seek) paging plan for the collection grid. Port of `keyset.ts`.
use serde_json::{json, Value};

use crate::grid::{SortDir, SortKey};
use crate::paging::skip_for;

/// A `skip` beyond this makes the server walk that many entries → show the "deep page is slow" hint.
pub const DEEP_SKIP_HINT_THRESHOLD: usize = 100_000;

/// `_id` (Canonical ExtJSON, verbatim) of the first/last doc of the loaded page; `None` = unknown.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PageBoundary {
    pub first_id: Option<Value>,
    pub last_id: Option<Value>,
}

#[derive(Debug, Clone, Copy)]
pub struct PageFetchInput<'a> {
    pub sort: &'a [SortKey],
    pub from_page: usize,
    pub to_page: usize,
    pub page_size: usize,
    pub boundary: Option<&'a PageBoundary>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PageFetchPlan {
    /// Merge `filter_patch` (`{_id: {$gt|$lt: id}}`) into the filter; `reverse` = fetched in
    /// reverse order, so the caller flips the page back.
    Keyset { filter_patch: Value, reverse: bool },
    Skip { skip: usize },
}

/// Direction of a pure `_id` ordering (empty sort = server default `{_id:1}`); `None` otherwise.
pub fn keyset_sort_dir(sort: &[SortKey]) -> Option<SortDir> {
    match sort {
        [] => Some(SortDir::Asc),
        [k] if k.path == "_id" => Some(k.dir),
        _ => None,
    }
}

/// How to fetch `to_page`: keyset only for an adjacent move off a loaded page under a pure `_id`
/// sort; everything else (far jump, other sort, page 1, no boundary) uses `skip`.
/// `$gt`/`$lt` compare within one BSON type, so callers must check the keyset page is full and
/// fall back to skip when it is short (mixed-type `_id` collections).
pub fn plan_page_fetch(input: PageFetchInput<'_>) -> PageFetchPlan {
    let skip = PageFetchPlan::Skip { skip: skip_for(input.to_page, input.page_size) };
    let (Some(dir), Some(boundary)) = (keyset_sort_dir(input.sort), input.boundary) else { return skip };
    if input.to_page <= 1 {
        return skip;
    }
    let forward = input.to_page == input.from_page + 1;
    let backward = input.to_page + 1 == input.from_page;
    if !forward && !backward {
        return skip;
    }
    let id = if forward { &boundary.last_id } else { &boundary.first_id };
    let Some(id) = id else { return skip };
    // Moving "later" in sort order uses $gt for asc / $lt for desc; backward is the mirror.
    let op = if (dir == SortDir::Asc) == forward { "$gt" } else { "$lt" };
    PageFetchPlan::Keyset { filter_patch: json!({ "_id": { op: id } }), reverse: backward }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boundary() -> PageBoundary {
        PageBoundary { first_id: Some(json!({"$oid": "aaa"})), last_id: Some(json!({"$oid": "bbb"})) }
    }
    fn plan(sort: &[SortKey], b: Option<&PageBoundary>, from: usize, to: usize) -> PageFetchPlan {
        plan_page_fetch(PageFetchInput { sort, from_page: from, to_page: to, page_size: 50, boundary: b })
    }
    fn keyset(patch: Value, reverse: bool) -> PageFetchPlan {
        PageFetchPlan::Keyset { filter_patch: patch, reverse }
    }

    #[test]
    fn uses_keyset_for_next_page_on_id_sort() {
        assert_eq!(plan(&[], Some(&boundary()), 2, 3), keyset(json!({"_id": {"$gt": {"$oid": "bbb"}}}), false));
    }
    #[test]
    fn uses_keyset_backwards_and_reverses() {
        assert_eq!(plan(&[], Some(&boundary()), 3, 2), keyset(json!({"_id": {"$lt": {"$oid": "aaa"}}}), true));
    }
    #[test]
    fn uses_skip_for_far_jump() {
        assert_eq!(plan(&[], Some(&boundary()), 1, 9), PageFetchPlan::Skip { skip: 400 });
        assert_eq!(plan(&[], Some(&boundary()), 5, 5), PageFetchPlan::Skip { skip: 200 });
    }
    #[test]
    fn uses_skip_for_non_id_sort() {
        assert_eq!(plan(&[SortKey::asc("name")], Some(&boundary()), 1, 2), PageFetchPlan::Skip { skip: 50 });
        let multi = [SortKey::asc("_id"), SortKey::asc("name")];
        assert!(matches!(plan(&multi, Some(&boundary()), 1, 2), PageFetchPlan::Skip { .. }));
    }
    #[test]
    fn desc_sort_flips_operator() {
        let sort = [SortKey::desc("_id")];
        assert_eq!(plan(&sort, Some(&boundary()), 1, 2), keyset(json!({"_id": {"$lt": {"$oid": "bbb"}}}), false));
        assert_eq!(plan(&sort, Some(&boundary()), 2, 1), PageFetchPlan::Skip { skip: 0 }); // page 1 = plain head query
        assert_eq!(plan(&sort, Some(&boundary()), 3, 2), keyset(json!({"_id": {"$gt": {"$oid": "aaa"}}}), true));
    }
    #[test]
    fn uses_skip_without_boundary_or_id() {
        assert!(matches!(plan(&[], None, 1, 2), PageFetchPlan::Skip { .. }));
        assert!(matches!(plan(&[], Some(&PageBoundary::default()), 1, 2), PageFetchPlan::Skip { .. }));
    }
    #[test]
    fn keeps_original_wrapper_verbatim() {
        let b = PageBoundary { first_id: Some(json!("x")), last_id: Some(json!({"$binary": {"base64": "AAAA", "subType": "04"}})) };
        assert_eq!(plan(&[], Some(&b), 1, 2), keyset(json!({"_id": {"$gt": b.last_id.clone().unwrap()}}), false));
    }

    #[test]
    fn sort_dir_of_id_orders() {
        assert_eq!(keyset_sort_dir(&[]), Some(SortDir::Asc));
        assert_eq!(keyset_sort_dir(&[SortKey::desc("_id")]), Some(SortDir::Desc));
        assert_eq!(keyset_sort_dir(&[SortKey::asc("a")]), None);
    }
    #[test]
    fn threshold() {
        assert_eq!(DEEP_SKIP_HINT_THRESHOLD, 100_000);
    }
}

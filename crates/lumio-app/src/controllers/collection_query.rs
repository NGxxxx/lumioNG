//! Loading one page of a collection tab (port of `stores/collectionPaging.svelte.ts` `loadPage`):
//! adjacent moves under a pure `_id` sort seek by key (`lumio_domain::keyset`), everything else uses
//! `skip`; a short keyset page (mixed-type `_id`s) falls back to `skip`. Runs on the tokio runtime;
//! only `Send` data (raw ExtJSON documents) goes back to the UI thread.

use lumio_core::bson_json::RawDoc;
use lumio_core::services::query;
use lumio_core::state::AppState;
use lumio_core::Core;
use lumio_domain::grid::{build_projection, build_sort, SortDir, SortKey};
use lumio_domain::keyset::{keyset_sort_dir, plan_page_fetch, PageBoundary, PageFetchInput, PageFetchPlan};
use lumio_domain::paging::skip_for;
use serde_json::{json, Value};

pub const QUERY_TIMEOUT_MS: u64 = 30_000;

/// `_id` boundary of the last loaded page, valid only for the query shape (`sig`) it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub page: usize,
    pub sig: String,
    pub boundary: PageBoundary,
}

/// Everything a page load needs (a snapshot of the tab).
#[derive(Debug, Clone)]
pub struct PageRequest {
    pub session: String,
    pub db: String,
    pub coll: String,
    /// Applied filter (ExtJSON / mongosh text, "" = all).
    pub filter: String,
    pub sort: Vec<SortKey>,
    pub hidden: Vec<String>,
    /// 1-based.
    pub page: usize,
    pub page_size: usize,
    /// Every matching document in one page ("Show all").
    pub all: bool,
    pub total: usize,
    pub loaded: Option<Loaded>,
}

#[derive(Debug)]
pub struct PageResult {
    pub docs: Vec<RawDoc>,
    /// `skip` of the query that produced `docs` (0 for keyset pages) — drives the deep-page hint.
    pub used_skip: usize,
    pub loaded: Option<Loaded>,
}

/// Query-shape signature: a boundary is reused only for the same filter, sort and page size.
pub fn signature(filter: &str, sort: Option<&str>, page_size: usize) -> String {
    json!([filter, sort, page_size]).to_string()
}

/// ANDs the keyset clause onto the user's filter; `None` when the filter is not plain JSON.
pub fn merge_keyset_filter(user_filter: &str, patch: &Value) -> Option<String> {
    let trimmed = user_filter.trim();
    if trimmed.is_empty() || trimmed == "{}" {
        return Some(patch.to_string());
    }
    let parsed: Value = serde_json::from_str(trimmed).ok()?;
    Some(json!({ "$and": [parsed, patch] }).to_string())
}

/// `_id` of a raw document (Canonical ExtJSON).
fn raw_id(d: &RawDoc) -> Option<Value> {
    serde_json::from_str::<Value>(d.get()).ok()?.get("_id").cloned()
}

fn filter_opt(f: &str) -> Option<String> {
    let t = f.trim();
    (!t.is_empty()).then(|| t.to_string())
}

pub async fn fetch_page(core: Core, r: PageRequest) -> Result<PageResult, String> {
    let sort = build_sort(&r.sort);
    let projection = build_projection(r.hidden.iter());
    let run = |filter: Option<String>, sort: Option<String>, skip: usize, limit: usize| {
        let (core, session, db, coll, projection) = (core.clone(), r.session.clone(), r.db.clone(), r.coll.clone(), projection.clone());
        async move {
            query::query_page(session, db, coll, skip as i64, limit as i64, filter, sort, projection, Some(QUERY_TIMEOUT_MS), core.clone(), core.state::<AppState>())
                .await
                .map_err(|e| crate::msg::raw_error_text(&e))
        }
    };
    if r.all {
        // limit 0 = no limit.
        let docs = run(filter_opt(&r.filter), sort.clone(), 0, 0).await?;
        return Ok(PageResult { docs, used_skip: 0, loaded: None });
    }
    let sig = signature(&r.filter, sort.as_deref(), r.page_size);
    let skip = skip_for(r.page, r.page_size);
    let boundary = r.loaded.as_ref().filter(|l| l.sig == sig);
    let plan = plan_page_fetch(PageFetchInput {
        sort: &r.sort,
        from_page: r.loaded.as_ref().map_or(0, |l| l.page),
        to_page: r.page,
        page_size: r.page_size,
        boundary: boundary.map(|l| &l.boundary),
    });
    let mut got: Option<(Vec<RawDoc>, usize)> = None;
    if let PageFetchPlan::Keyset { filter_patch, reverse } = plan {
        if let Some(merged) = merge_keyset_filter(&r.filter, &filter_patch) {
            let dir = keyset_sort_dir(&r.sort).unwrap_or(SortDir::Asc);
            let k_sort = if reverse { Some(json!({ "_id": -dir.as_i32() }).to_string()) } else { sort.clone() };
            let mut docs = run(Some(merged), k_sort, 0, r.page_size).await?;
            // `$gt`/`$lt` only match `_id`s of the same BSON type: a short page while more documents
            // exist means some were skipped — fall back to `skip`.
            let expected = r.page_size.min(r.total.saturating_sub(skip));
            if docs.len() >= expected {
                if reverse {
                    docs.reverse();
                }
                got = Some((docs, 0));
            }
        }
    }
    let (docs, used_skip) = match got {
        Some(g) => g,
        None => (run(filter_opt(&r.filter), sort.clone(), skip, r.page_size).await?, skip),
    };
    let loaded = (!docs.is_empty()).then(|| Loaded {
        page: r.page,
        sig,
        boundary: PageBoundary { first_id: docs.first().and_then(raw_id), last_id: docs.last().and_then(raw_id) },
    });
    Ok(PageResult { docs, used_skip, loaded })
}

pub async fn count(core: Core, session: String, db: String, coll: String, filter: String) -> Result<usize, String> {
    query::count_documents(session, db, coll, filter_opt(&filter), Some(QUERY_TIMEOUT_MS), core.state::<AppState>())
        .await
        .map(|n| n as usize)
        .map_err(|e| crate::msg::raw_error_text(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyset_clause_is_anded_onto_the_user_filter() {
        let patch = json!({ "_id": { "$gt": 5 } });
        assert_eq!(merge_keyset_filter("", &patch).unwrap(), r#"{"_id":{"$gt":5}}"#);
        assert_eq!(merge_keyset_filter(" {} ", &patch).unwrap(), r#"{"_id":{"$gt":5}}"#);
        assert_eq!(merge_keyset_filter(r#"{"a":1}"#, &patch).unwrap(), r#"{"$and":[{"a":1},{"_id":{"$gt":5}}]}"#);
        // mongosh syntax cannot be re-parsed as JSON: caller falls back to skip.
        assert_eq!(merge_keyset_filter("{a: 1}", &patch), None);
    }

    #[test]
    fn the_signature_changes_with_filter_sort_and_page_size() {
        let a = signature("", None, 50);
        assert_ne!(a, signature("{}", None, 50));
        assert_ne!(a, signature("", Some(r#"{"_id":-1}"#), 50));
        assert_ne!(a, signature("", None, 100));
        assert_eq!(a, signature("", None, 50));
    }
}

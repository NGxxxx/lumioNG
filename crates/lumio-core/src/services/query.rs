use crate::bson_json::{bson_to_raw, doc_to_canonical_string, doc_to_raw, RawDoc};
use crate::error::AppError;
use crate::json_bson::{canonical_string_to_doc, canonical_string_to_doc_array};
use crate::script::host::with_interrupt;
use crate::state::AppState;
use futures::stream::TryStreamExt;
use mongodb::bson::{doc, Document};
use mongodb::Client;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};
use crate::core::{AppHandle, Channel, State};

use super::csfle::{notify_read, read_with_fallback};

/// Default op deadline when the frontend doesn't pass one (matches `run_script`'s and `settings.queryTimeoutMs`'s defaults in the frontend).
const DEFAULT_TIMEOUT_MS: u64 = 30_000;

fn deadline_from(timeout_ms: Option<u64>) -> Instant {
    Instant::now() + Duration::from_millis(timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS))
}

/// Shared prologue for every cancellable query command: fetch the client, get a freshly-reset cancel flag, and compute the op deadline.
async fn begin_query_op(
    state: &State<'_, AppState>,
    session_id: &str,
    timeout_ms: Option<u64>,
) -> Result<(Client, Arc<AtomicBool>, Instant), AppError> {
    let client = state.client(session_id).await?;
    let cancel = state.begin_interactive(session_id).await;
    Ok((client, cancel, deadline_from(timeout_ms)))
}

/// Time remaining until `deadline` (`None` once passed); fed into `maxTimeMS` so a "cancelled" query also stops consuming server CPU/IO, not just the client's wait.
fn remaining_until(deadline: Instant) -> Option<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() { None } else { Some(remaining) }
}

/// Parse a Canonical Extended JSON **array** of aggregation stages into Documents.
fn parse_pipeline(pipeline: &str) -> Result<Vec<Document>, AppError> {
    canonical_string_to_doc_array(
        pipeline,
        "pipeline must be an array of stages",
        "each pipeline stage must be an object",
    )
}

/// Parse an optional user-supplied ExtJSON filter (empty / None → empty Document).
pub(crate) fn parse_user_filter(filter: Option<&str>) -> Result<Document, AppError> {
    match filter {
        Some(s) if !s.trim().is_empty() => canonical_string_to_doc(s),
        _ => Ok(Document::new()),
    }
}

/// Build the shared "filter + sort + projection" query from optional string args; default sort is `{_id: 1}` when empty/None.
pub(crate) fn build_find_options(
    filter: Option<&str>,
    sort: Option<&str>,
    projection: Option<&str>,
) -> Result<(Document, Document, Option<Document>), AppError> {
    let filter_doc = parse_user_filter(filter)?;
    let sort_doc = match sort {
        Some(s) if !s.trim().is_empty() => canonical_string_to_doc(s)?,
        _ => doc! { "_id": 1 },
    };
    let projection_doc = match projection {
        Some(s) if !s.trim().is_empty() => Some(canonical_string_to_doc(s)?),
        _ => None,
    };
    Ok((filter_doc, sort_doc, projection_doc))
}

/// Build a sampling pipeline for schema inspection: empty filter → `$sample` only, non-empty → `$match` then `$sample`.
fn build_sample_pipeline(user: Document, size: i64) -> Vec<Document> {
    if user.is_empty() {
        vec![doc! { "$sample": { "size": size } }]
    } else {
        vec![doc! { "$match": user }, doc! { "$sample": { "size": size } }]
    }
}

/// Appends optional `$skip`/`$limit` stages (in that order) to a pipeline; `skip <= 0` is a no-op since page 1 needs no `$skip` stage at all.
fn build_aggregate_stages(mut stages: Vec<Document>, skip: Option<i64>, limit: Option<i64>) -> Vec<Document> {
    if let Some(n) = skip {
        if n > 0 {
            stages.push(doc! { "$skip": n });
        }
    }
    if let Some(n) = limit {
        stages.push(doc! { "$limit": n });
    }
    stages
}

/// Build `{explain: {find: coll, filter, sort, [projection], [skip], [limit]}, verbosity: "executionStats"}`.
fn build_explain_find_command(
    coll: &str,
    filter_doc: Document,
    sort_doc: Document,
    proj_doc: Option<Document>,
    skip: i64,
    limit: Option<i64>,
) -> Document {
    let mut find_cmd = doc! { "find": coll, "filter": filter_doc, "sort": sort_doc };
    if let Some(p) = proj_doc {
        find_cmd.insert("projection", p);
    }
    if skip > 0 {
        find_cmd.insert("skip", skip);
    }
    if let Some(l) = limit {
        find_cmd.insert("limit", l);
    }
    doc! { "explain": find_cmd, "verbosity": "executionStats" }
}

/// Build `{explain: {aggregate: coll, pipeline, cursor: {}}, verbosity: "executionStats"}`.
fn build_explain_aggregate_command(coll: &str, stages: Vec<Document>) -> Document {
    let agg_cmd = doc! { "aggregate": coll, "pipeline": stages, "cursor": {} };
    doc! { "explain": agg_cmd, "verbosity": "executionStats" }
}

/// Reads the `n` field out of a `$count` stage's single output document (`None` when the pipeline matched nothing, since `$count` then omits it entirely).
fn parse_count_doc(d: Option<Document>) -> u64 {
    d.and_then(|d| {
        d.get_i64("n").ok().map(|n| n as u64).or_else(|| d.get_i32("n").ok().map(|n| n as u64))
    })
    .unwrap_or(0)
}

/// A pipeline ending in $out/$merge writes: refuse it on a read-only connection (before anything runs).
async fn guard_pipeline_write(state: &AppState, session_id: &str, writes: bool) -> Result<(), AppError> {
    if writes {
        state.ensure_writable(session_id).await?;
    }
    Ok(())
}
pub async fn aggregate(
    session_id: String,
    db: String,
    coll: String,
    pipeline: String,
    skip: Option<i64>,
    limit: Option<i64>,
    timeout_ms: Option<u64>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Vec<RawDoc>, AppError> {
    let (client, cancel, deadline) = begin_query_op(&state, &session_id, timeout_ms).await?;
    let raw = state.client_pair(&session_id).await?.1;
    let encrypting = raw.is_some();

    let stages = build_aggregate_stages(parse_pipeline(&pipeline)?, skip, limit);
    // A pipeline ending in $out/$merge writes to its destination: audit it there.
    let write_target = crate::audit::pipeline_write_target(&stages, &db, &coll);
    guard_pipeline_write(&state, &session_id, write_target.is_some()).await?;

    let sid = session_id.clone();
    let run = async {
        let (res, fell_back) = read_with_fallback(client, raw, |client| {
            let (db, coll, stages) = (db.clone(), coll.clone(), stages.clone());
            with_interrupt(cancel.clone(), deadline, async move {
                let collection = client.database(&db).collection::<Document>(&coll);
                let mut agg = collection.aggregate(stages);
                if let Some(mt) = remaining_until(deadline) {
                    agg = agg.max_time(mt);
                }
                let mut cursor = agg.await?;
                let mut docs = Vec::new();
                while let Some(d) = cursor.try_next().await? {
                    docs.push(doc_to_raw(d)?);
                }
                Ok(docs)
            })
        })
        .await;
        notify_read(&app, &sid, fell_back.as_deref(), encrypting);
        res
    };
    match write_target {
        Some((op, ns)) => state.audited(&session_id, crate::audit::SOURCE_UI, op, &ns, None, |_| None, run).await,
        None => run.await,
    }
}
pub async fn aggregate_count(
    session_id: String,
    db: String,
    coll: String,
    pipeline: String,
    timeout_ms: Option<u64>,
    state: State<'_, AppState>,
) -> Result<u64, AppError> {
    let (client, cancel, deadline) = begin_query_op(&state, &session_id, timeout_ms).await?;

    let mut stages = parse_pipeline(&pipeline)?;
    stages.push(doc! { "$count": "n" });

    with_interrupt(cancel, deadline, async move {
        let collection = client.database(&db).collection::<Document>(&coll);
        let mut agg = collection.aggregate(stages);
        if let Some(mt) = remaining_until(deadline) {
            agg = agg.max_time(mt);
        }
        let mut cursor = agg.await?;
        let doc = cursor.try_next().await?;
        Ok(parse_count_doc(doc))
    })
    .await
}
pub async fn query_page(
    session_id: String,
    db: String,
    coll: String,
    skip: i64,                  // 0-based row offset (frontend converts 1-based page to skip)
    limit: i64,
    filter: Option<String>,
    sort: Option<String>,       // order-preserving ExtJSON doc, e.g. {"age":-1,"_id":1}; empty → {_id:1}
    projection: Option<String>, // ExtJSON exclusion doc, e.g. {"big":0}
    timeout_ms: Option<u64>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Vec<RawDoc>, AppError> {
    let find = Find { session_id, db, coll, filter, sort, projection, timeout_ms };
    find_raw(find, skip, limit, None, app, state).await
}

/// Every match of a find: a collection tab's "Show all" (0.6.0 `export_query_progress`), under the
/// same ceilings (`MAX_SHOW_ALL_DOCS` documents, `MAX_SHOW_ALL_BYTES` of ExtJSON). Over either it
/// fails; it never returns a truncated set. `on_progress` gets the documents read so far, at most
/// every [`PROGRESS_INTERVAL`].
#[allow(clippy::too_many_arguments)]
pub async fn query_all(
    session_id: String,
    db: String,
    coll: String,
    filter: Option<String>,
    sort: Option<String>,
    projection: Option<String>,
    timeout_ms: Option<u64>,
    on_progress: Channel<u64>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Vec<RawDoc>, AppError> {
    let find = Find { session_id, db, coll, filter, sort, projection, timeout_ms };
    find_raw(find, 0, 0, Some(on_progress), app, state).await
}

/// Shortest gap between two Show all progress reports (≤ 10 per second).
pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Whether a progress report is due at `now` (the first one after [`PROGRESS_INTERVAL`]).
fn progress_due(last: &mut Instant, now: Instant) -> bool {
    if now.duration_since(*last) < PROGRESS_INTERVAL {
        return false;
    }
    *last = now;
    true
}

struct Find {
    session_id: String,
    db: String,
    coll: String,
    filter: Option<String>,
    sort: Option<String>,
    projection: Option<String>,
    timeout_ms: Option<u64>,
}

/// Show all ceilings while a cursor is read: documents and ExtJSON bytes taken so far.
struct Ceiling {
    docs: u64,
    bytes: usize,
    max_docs: u64,
    max_bytes: usize,
}

impl Ceiling {
    fn new(max_docs: u64, max_bytes: usize) -> Self {
        Ceiling { docs: 0, bytes: 0, max_docs, max_bytes }
    }

    /// Takes one more document of `len` bytes, or the 0.6.0 error once a ceiling is passed.
    fn admit(&mut self, len: usize) -> Result<(), AppError> {
        use super::import_export::{show_all_byte_cap_error, show_all_cap_error};
        if self.docs >= self.max_docs {
            return Err(show_all_cap_error(None));
        }
        self.bytes += len;
        if self.bytes > self.max_bytes {
            return Err(show_all_byte_cap_error());
        }
        self.docs += 1;
        Ok(())
    }
}

/// Raw documents of one find; `progress` (Show all) applies the Show all ceilings while reading and
/// reports the count read so far.
async fn find_raw(f: Find, skip: i64, limit: i64, progress: Option<Channel<u64>>, app: AppHandle, state: State<'_, AppState>) -> Result<Vec<RawDoc>, AppError> {
    use super::import_export::{MAX_SHOW_ALL_BYTES, MAX_SHOW_ALL_DOCS};
    let Find { session_id, db, coll, filter, sort, projection, timeout_ms } = f;
    let (client, cancel, deadline) = begin_query_op(&state, &session_id, timeout_ms).await?;
    let raw = state.client_pair(&session_id).await?.1;
    let encrypting = raw.is_some();

    let (filter_doc, sort_doc, proj_doc) =
        build_find_options(filter.as_deref(), sort.as_deref(), projection.as_deref())?;

    let (res, fell_back) = read_with_fallback(client, raw, |client| {
        let (db, coll, filter_doc, sort_doc, proj_doc) = (db.clone(), coll.clone(), filter_doc.clone(), sort_doc.clone(), proj_doc.clone());
        let progress = progress.clone();
        with_interrupt(cancel.clone(), deadline, async move {
            let collection = client.database(&db).collection::<Document>(&coll);
            let mut q = collection.find(filter_doc).sort(sort_doc).skip(skip.max(0) as u64).limit(limit);
            if let Some(p) = proj_doc {
                q = q.projection(p);
            }
            if let Some(mt) = remaining_until(deadline) {
                q = q.max_time(mt);
            }
            let mut cursor = q.await?;

            let mut docs = Vec::new();
            let mut ceiling = progress.is_some().then(|| Ceiling::new(MAX_SHOW_ALL_DOCS, MAX_SHOW_ALL_BYTES));
            let mut last = Instant::now();
            while let Some(d) = cursor.try_next().await? {
                let r = doc_to_raw(d)?;
                if let Some(c) = ceiling.as_mut() {
                    c.admit(r.get().len())?;
                }
                docs.push(r);
                if let Some(p) = progress.as_ref().filter(|_| progress_due(&mut last, Instant::now())) {
                    let _ = p.send(docs.len() as u64);
                }
            }
            Ok(docs)
        })
    })
    .await;
    notify_read(&app, &session_id, fell_back.as_deref(), encrypting);
    res
}
pub async fn sample_documents(
    session_id: String,
    db: String,
    coll: String,
    filter: Option<String>,
    size: i64,
    timeout_ms: Option<u64>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Vec<RawDoc>, AppError> {
    let (client, cancel, deadline) = begin_query_op(&state, &session_id, timeout_ms).await?;
    let raw = state.client_pair(&session_id).await?.1;
    let encrypting = raw.is_some();

    let user_filter = parse_user_filter(filter.as_deref())?;
    let pipeline = build_sample_pipeline(user_filter, size);

    let (res, fell_back) = read_with_fallback(client, raw, |client| {
        let (db, coll, pipeline) = (db.clone(), coll.clone(), pipeline.clone());
        with_interrupt(cancel.clone(), deadline, async move {
            let collection = client.database(&db).collection::<Document>(&coll);
            let mut agg = collection.aggregate(pipeline);
            if let Some(mt) = remaining_until(deadline) {
                agg = agg.max_time(mt);
            }
            let mut cursor = agg.await?;
            let mut docs = Vec::new();
            while let Some(d) = cursor.try_next().await? {
                docs.push(doc_to_raw(d)?);
            }
            Ok(docs)
        })
    })
    .await;
    notify_read(&app, &session_id, fell_back.as_deref(), encrypting);
    res
}
pub async fn count_documents(
    session_id: String,
    db: String,
    coll: String,
    filter: Option<String>,
    timeout_ms: Option<u64>,
    state: State<'_, AppState>,
) -> Result<u64, AppError> {
    let (client, cancel, deadline) = begin_query_op(&state, &session_id, timeout_ms).await?;

    let f = parse_user_filter(filter.as_deref())?;

    with_interrupt(cancel, deadline, async move {
        let collection = client.database(&db).collection::<Document>(&coll);
        let max_time = remaining_until(deadline);
        // No filter → read the count from collection metadata instead of scanning every document.
        if f.is_empty() {
            let mut c = collection.estimated_document_count();
            if let Some(mt) = max_time {
                c = c.max_time(mt);
            }
            return Ok(c.await?);
        }
        let mut c = collection.count_documents(f);
        if let Some(mt) = max_time {
            c = c.max_time(mt);
        }
        Ok(c.await?)
    })
    .await
}
pub async fn distinct(
    session_id: String,
    db: String,
    coll: String,
    field: String,
    filter: Option<String>,
    timeout_ms: Option<u64>,
    state: State<'_, AppState>,
) -> Result<Vec<RawDoc>, AppError> {
    let (client, cancel, deadline) = begin_query_op(&state, &session_id, timeout_ms).await?;

    let f = parse_user_filter(filter.as_deref())?;

    with_interrupt(cancel, deadline, async move {
        let collection = client.database(&db).collection::<Document>(&coll);
        let mut d = collection.distinct(&field, f);
        if let Some(mt) = remaining_until(deadline) {
            d = d.max_time(mt);
        }
        let values = d.await?;
        values.iter().map(bson_to_raw).collect()
    })
    .await
}
pub async fn explain_find(
    session_id: String,
    db: String,
    coll: String,
    filter: Option<String>,
    sort: Option<String>,
    projection: Option<String>,
    skip: i64,
    limit: Option<i64>,
    timeout_ms: Option<u64>,
    state: State<'_, AppState>,
) -> Result<String, AppError> {
    let (client, cancel, deadline) = begin_query_op(&state, &session_id, timeout_ms).await?;

    let (filter_doc, sort_doc, proj_doc) =
        build_find_options(filter.as_deref(), sort.as_deref(), projection.as_deref())?;
    let cmd = build_explain_find_command(&coll, filter_doc, sort_doc, proj_doc, skip, limit);

    with_interrupt(cancel, deadline, async move {
        let mut cmd = cmd;
        if let Some(mt) = remaining_until(deadline) {
            cmd.insert("maxTimeMS", mt.as_millis() as i64);
        }
        let reply = client.database(&db).run_command(cmd).await?;
        doc_to_canonical_string(reply)
    })
    .await
}
pub async fn explain_aggregate(
    session_id: String,
    db: String,
    coll: String,
    pipeline: String,
    skip: Option<i64>,
    limit: Option<i64>,
    timeout_ms: Option<u64>,
    state: State<'_, AppState>,
) -> Result<String, AppError> {
    let (client, cancel, deadline) = begin_query_op(&state, &session_id, timeout_ms).await?;

    let stages = build_aggregate_stages(parse_pipeline(&pipeline)?, skip, limit);
    let cmd = build_explain_aggregate_command(&coll, stages);

    with_interrupt(cancel, deadline, async move {
        let mut cmd = cmd;
        if let Some(mt) = remaining_until(deadline) {
            cmd.insert("maxTimeMS", mt.as_millis() as i64);
        }
        let reply = client.database(&db).run_command(cmd).await?;
        doc_to_canonical_string(reply)
    })
    .await
}

/// `{ _id: <value> }` from the canonical ExtJSON text of an `_id` value (ObjectId, string, number…).
fn id_filter(id: &str) -> Result<Document, AppError> {
    canonical_string_to_doc(&format!("{{\"_id\": {id}}}"))
}

/// One document by `_id` — the ObjectId reference jump. Uses the `_id` index; never scans.
pub async fn find_by_id(
    session_id: String,
    db: String,
    coll: String,
    id: String,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<String>, AppError> {
    let (client, raw) = state.client_pair(&session_id).await?;
    let encrypting = raw.is_some();
    let filter = id_filter(&id)?;
    let (found, fell_back) = read_with_fallback(client, raw, |client| {
        let (db, coll, filter) = (db.clone(), coll.clone(), filter.clone());
        async move { Ok(client.database(&db).collection::<Document>(&coll).find_one(filter).await?) }
    })
    .await;
    notify_read(&app, &session_id, fell_back.as_deref(), encrypting);
    found?.map(doc_to_canonical_string).transpose()
}

/// `{ _id: { $in: [...] } }` from the canonical ExtJSON texts of several `_id` values.
fn ids_filter(ids: &[String]) -> Result<Document, AppError> {
    let values = ids
        .iter()
        .map(|id| crate::json_bson::canonical_string_to_bson(id))
        .collect::<Result<Vec<_>, AppError>>()?;
    Ok(doc! { "_id": { "$in": values } })
}

/// Documents by `_id` read through the NON-decrypting client: ciphertext (BinData subtype 6) comes back
/// as stored. Undo snapshots and Duplicate use it on encrypting sessions, so a re-insert copies the
/// ciphertext verbatim instead of writing the decrypted values back as plain text. On a session without
/// encryption the raw client is the session client, so the result is the same as a normal read.
pub async fn find_raw_by_ids(session_id: String, db: String, coll: String, ids: Vec<String>, state: State<'_, AppState>) -> Result<Vec<String>, AppError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let raw = state.raw_client(&session_id).await?;
    let filter = ids_filter(&ids)?;
    let docs: Vec<Document> = raw.database(&db).collection::<Document>(&coll).find(filter).await?.try_collect().await?;
    docs.into_iter().map(doc_to_canonical_string).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn show_all_progress_is_reported_at_most_every_interval() {
        let start = Instant::now();
        let mut last = start;
        assert!(!progress_due(&mut last, start + Duration::from_millis(99)));
        assert!(progress_due(&mut last, start + PROGRESS_INTERVAL));
        assert!(!progress_due(&mut last, start + Duration::from_millis(150)), "measured from the last report");
        assert!(progress_due(&mut last, start + Duration::from_millis(200)));
    }

    #[test]
    fn show_all_ceiling_fails_past_the_document_or_byte_limit() {
        let mut c = Ceiling::new(2, 100);
        assert!(c.admit(10).is_ok() && c.admit(10).is_ok());
        let e = c.admit(10).unwrap_err().to_string();
        assert!(e.contains("document limit"), "{e}");
        let mut c = Ceiling::new(10, 25);
        assert!(c.admit(20).is_ok());
        let e = c.admit(10).unwrap_err().to_string();
        assert!(e.contains("size limit"), "{e}");
    }
    use mongodb::bson::{doc, oid::ObjectId, Bson};

    #[tokio::test]
    async fn out_and_merge_pipelines_are_refused_on_a_read_only_session() {
        let state = AppState::default();
        let client = || async { Client::with_uri_str("mongodb://localhost").await.unwrap() };
        state.insert_session("ro".into(), crate::state::Session::new(client().await, true, "".into(), "".into())).await;
        state.insert_session("rw".into(), crate::state::Session::new(client().await, false, "".into(), "".into())).await;
        let stages = build_aggregate_stages(parse_pipeline(r#"[{"$match":{}},{"$out":"copy"}]"#).unwrap(), None, None);
        let writes = crate::audit::pipeline_write_target(&stages, "d", "c").is_some();
        assert!(writes, "$out is a write target");
        assert!(guard_pipeline_write(&state, "ro", writes).await.is_err());
        assert!(guard_pipeline_write(&state, "rw", writes).await.is_ok());
        // A plain read pipeline is fine on a read-only session.
        let read = build_aggregate_stages(parse_pipeline(r#"[{"$match":{}}]"#).unwrap(), None, None);
        let reads = crate::audit::pipeline_write_target(&read, "d", "c").is_some();
        assert!(guard_pipeline_write(&state, "ro", reads).await.is_ok());
    }

    #[test]
    fn ids_filter_matches_any_of_the_ids_keeping_their_types() {
        let f = ids_filter(&[r#"{"$oid":"652f0a1b2c3d4e5f60718293"}"#.to_string(), r#""abc""#.to_string()]).unwrap();
        let oid = ObjectId::parse_str("652f0a1b2c3d4e5f60718293").unwrap();
        assert_eq!(f, doc! { "_id": { "$in": [oid, "abc"] } });
        assert!(ids_filter(&["not json".to_string()]).is_err());
    }

    #[test]
    fn id_filter_keeps_the_id_type() {
        let oid = ObjectId::parse_str("652f0a1b2c3d4e5f60718293").unwrap();
        assert_eq!(id_filter(r#"{"$oid":"652f0a1b2c3d4e5f60718293"}"#).unwrap(), doc! { "_id": oid });
        assert_eq!(id_filter(r#""abc""#).unwrap(), doc! { "_id": "abc" });
        assert_eq!(id_filter(r#"{"$numberInt":"7"}"#).unwrap().get("_id"), Some(&Bson::Int32(7)));
        assert!(id_filter("not json").is_err());
    }

    #[test]
    fn deadline_from_none_uses_the_default_timeout() {
        let before = Instant::now();
        let d = deadline_from(None);
        assert!(d >= before + Duration::from_millis(DEFAULT_TIMEOUT_MS) - Duration::from_millis(5));
        assert!(d <= before + Duration::from_millis(DEFAULT_TIMEOUT_MS) + Duration::from_millis(1000));
    }

    #[test]
    fn deadline_from_some_uses_the_given_timeout() {
        let before = Instant::now();
        let d = deadline_from(Some(500));
        assert!(d >= before + Duration::from_millis(495));
        assert!(d <= before + Duration::from_millis(1500));
    }

    #[test]
    fn remaining_until_future_deadline_is_some_and_roughly_matches() {
        let deadline = Instant::now() + Duration::from_millis(1000);
        let r = remaining_until(deadline).expect("deadline is in the future");
        assert!(r <= Duration::from_millis(1000));
        assert!(r >= Duration::from_millis(900));
    }

    #[test]
    fn remaining_until_past_deadline_is_none() {
        let deadline = Instant::now() - Duration::from_millis(10);
        assert_eq!(remaining_until(deadline), None);
    }

    #[test]
    fn sample_pipeline_without_filter_is_sample_only() {
        let out = build_sample_pipeline(Document::new(), 100);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0], doc! { "$sample": { "size": 100_i64 } });
    }

    #[test]
    fn sample_pipeline_with_filter_matches_then_samples() {
        let user = doc! { "status": "active" };
        let out = build_sample_pipeline(user.clone(), 50);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], doc! { "$match": user });
        assert_eq!(out[1], doc! { "$sample": { "size": 50_i64 } });
    }

    #[test]
    fn parse_pipeline_reads_array_of_stages() {
        let out = parse_pipeline(r#"[{"$match":{"a":1}},{"$limit":5}]"#).unwrap();
        assert_eq!(out.len(), 2);
        assert!(out[0].contains_key("$match"));
        assert!(out[1].contains_key("$limit"));
    }

    #[test]
    fn parse_pipeline_rejects_non_array() {
        assert!(matches!(parse_pipeline(r#"{"$match":{}}"#), Err(AppError::Query(_))));
    }

    #[test]
    fn parse_pipeline_rejects_non_object_stage() {
        assert!(matches!(parse_pipeline(r#"[1,2]"#), Err(AppError::Query(_))));
    }

    #[test]
    fn build_find_options_defaults_sort_to_id_asc() {
        let (filter, sort, proj) = build_find_options(None, None, None).unwrap();
        assert!(filter.is_empty());
        assert_eq!(sort, doc! { "_id": 1 });
        assert!(proj.is_none());
    }

    #[test]
    fn build_find_options_empty_sort_defaults_to_id_asc() {
        let (_, sort, _) = build_find_options(None, Some(""), None).unwrap();
        assert_eq!(sort, doc! { "_id": 1 });
    }

    #[test]
    fn build_find_options_parses_projection() {
        let (_, _, proj) =
            build_find_options(None, None, Some(r#"{"big":{"$numberInt":"0"}}"#)).unwrap();
        assert!(proj.is_some());
    }

    #[test]
    fn build_aggregate_stages_appends_skip_before_limit() {
        let stages = build_aggregate_stages(vec![doc! {"$match": {}}], Some(10), Some(5));
        assert_eq!(
            stages,
            vec![doc! {"$match": {}}, doc! {"$skip": 10_i64}, doc! {"$limit": 5_i64}]
        );
    }

    #[test]
    fn build_aggregate_stages_skips_a_zero_or_none_skip() {
        assert_eq!(build_aggregate_stages(vec![], Some(0), None), Vec::<Document>::new());
        assert_eq!(build_aggregate_stages(vec![], None, None), Vec::<Document>::new());
    }

    #[test]
    fn build_aggregate_stages_with_no_options_is_a_passthrough() {
        let stages = build_aggregate_stages(vec![doc! {"$match": {}}], None, None);
        assert_eq!(stages, vec![doc! {"$match": {}}]);
    }

    #[test]
    fn parse_count_doc_reads_i32_or_i64_n() {
        assert_eq!(parse_count_doc(Some(doc! {"n": 7_i32})), 7);
        assert_eq!(parse_count_doc(Some(doc! {"n": 7_i64})), 7);
    }

    #[test]
    fn parse_count_doc_missing_or_none_is_zero() {
        assert_eq!(parse_count_doc(None), 0);
        assert_eq!(parse_count_doc(Some(Document::new())), 0);
    }

    #[test]
    fn build_explain_find_command_wraps_find_with_verbosity() {
        let (filter, sort, proj) = build_find_options(Some(r#"{"a":{"$numberInt":"1"}}"#), None, None).unwrap();
        let cmd = build_explain_find_command("orders", filter.clone(), sort.clone(), proj, 0, None);
        assert_eq!(
            cmd,
            doc! {
                "explain": {
                    "find": "orders",
                    "filter": filter,
                    "sort": sort,
                },
                "verbosity": "executionStats",
            }
        );
    }

    #[test]
    fn build_explain_find_command_includes_skip_and_limit_when_set() {
        let (filter, sort, proj) = build_find_options(None, None, None).unwrap();
        let cmd = build_explain_find_command("orders", filter, sort, proj, 10, Some(5));
        let find_cmd = cmd.get_document("explain").unwrap();
        assert_eq!(find_cmd.get_i64("skip").unwrap(), 10);
        assert_eq!(find_cmd.get_i64("limit").unwrap(), 5);
    }

    #[test]
    fn build_explain_find_command_omits_zero_skip_and_missing_limit() {
        let (filter, sort, proj) = build_find_options(None, None, None).unwrap();
        let cmd = build_explain_find_command("orders", filter, sort, proj, 0, None);
        let find_cmd = cmd.get_document("explain").unwrap();
        assert!(!find_cmd.contains_key("skip"));
        assert!(!find_cmd.contains_key("limit"));
    }

    #[test]
    fn build_explain_find_command_includes_projection_when_set() {
        let (filter, sort, proj) =
            build_find_options(None, None, Some(r#"{"big":{"$numberInt":"0"}}"#)).unwrap();
        let cmd = build_explain_find_command("orders", filter, sort, proj, 0, None);
        let find_cmd = cmd.get_document("explain").unwrap();
        assert!(find_cmd.contains_key("projection"));
    }

    #[test]
    fn build_explain_aggregate_command_wraps_aggregate_with_cursor_and_verbosity() {
        let stages = build_aggregate_stages(vec![doc! {"$match": {"a": 1}}], None, None);
        let cmd = build_explain_aggregate_command("orders", stages.clone());
        assert_eq!(
            cmd,
            doc! {
                "explain": {
                    "aggregate": "orders",
                    "pipeline": stages,
                    "cursor": {},
                },
                "verbosity": "executionStats",
            }
        );
    }
}

use super::super::query::build_find_options;
use super::{check_cancelled, cleanup_on_err, create_output_writer, ExportProgress, PROGRESS_BATCH};
use crate::bson_json::{doc_to_canonical_string, doc_to_raw, RawDoc};
use crate::core::{Channel, State};
use crate::error::AppError;
use crate::state::{AppState, CancelScope};
use futures::stream::TryStreamExt;
use mongodb::bson::{doc, Bson, Document};
use mongodb::Cursor;
use std::io::Write;

/// Hard ceilings on `export_query_progress` ("Show all"); the UI's confirm dialog is only advisory.
/// The collection tab's Show all (`query::query_all`) uses them too; the Query tab's paging does not.
pub(crate) const MAX_SHOW_ALL_DOCS: u64 = 200_000;
pub(crate) const MAX_SHOW_ALL_BYTES: usize = 256 * 1024 * 1024;

/// Actionable message for the "Show all" document cap.
pub(crate) fn show_all_cap_error(matched: Option<u64>) -> AppError {
    let scope = match matched {
        Some(n) => format!("matches {n} documents"),
        None => format!("matches more than {MAX_SHOW_ALL_DOCS} documents"),
    };
    AppError::Query(format!(
        "This query {scope}, over the {MAX_SHOW_ALL_DOCS} document limit for \"Show all\". \
         Narrow the filter, or export the result to a file instead."
    ))
}

pub(crate) fn show_all_byte_cap_error() -> AppError {
    AppError::Query(format!(
        "This query's results exceed the {}MB size limit for \"Show all\". \
         Narrow the filter, or export the result to a file instead.",
        MAX_SHOW_ALL_BYTES / (1024 * 1024)
    ))
}

/// How `open_export_cursor` sizes the match set for progress reporting.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum CountStrategy {
    /// Empty filter: collection metadata, O(1).
    Estimated,
    /// Real filter: `count_documents`, bounded by `COUNT_MAX_TIME`.
    Exact,
}

/// Longest an export waits for the exact count before giving up and reporting an unknown total.
const COUNT_MAX_TIME: std::time::Duration = std::time::Duration::from_secs(3);

/// Pure choice of count strategy: an empty filter needs no scan.
pub(crate) fn count_strategy(filter: &Document) -> CountStrategy {
    if filter.is_empty() { CountStrategy::Estimated } else { CountStrategy::Exact }
}

/// What an export reads: a find (filter, sort, projection, skip) or an aggregation pipeline, then
/// drops `omit` paths from each document. The collection wizard uses a plain find; a query tab's
/// "All results to file…" passes its run's find or pipeline so the file holds what the grid shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExportSource {
    pub filter: Option<String>,
    pub sort: Option<String>,
    pub projection: Option<String>,
    /// Rows skipped first (a query's own `.skip(n)`).
    pub skip: u64,
    /// An aggregation pipeline (ExtJSON array) read instead of the find (filter / sort / projection
    /// unused). Pipelines that write (`$out` / `$merge`) are refused.
    pub pipeline: Option<String>,
    /// Dotted paths removed from every document before it is written (unchecked columns that a
    /// server-side projection cannot express, e.g. next to the query's own projection).
    pub omit: Vec<String>,
}

impl ExportSource {
    pub fn find(filter: Option<String>, sort: Option<String>, projection: Option<String>) -> Self {
        ExportSource { filter, sort, projection, ..Default::default() }
    }
}

/// Removes the dotted `path` from `doc` (through arrays of documents, like a MongoDB exclusion).
pub(crate) fn remove_path(doc: &mut Document, path: &str) {
    fn walk(doc: &mut Document, segs: &[&str]) {
        let Some((first, rest)) = segs.split_first() else { return };
        if rest.is_empty() {
            doc.remove(*first);
            return;
        }
        match doc.get_mut(*first) {
            Some(Bson::Document(d)) => walk(d, rest),
            Some(Bson::Array(a)) => a.iter_mut().for_each(|v| {
                if let Bson::Document(d) = v {
                    walk(d, rest);
                }
            }),
            _ => {}
        }
    }
    walk(doc, &path.split('.').collect::<Vec<_>>());
}

/// Shared setup for the `export_*` commands: open the cursor over the source and return it with
/// the match count when it is cheap to get. The cursor opens immediately; the count runs alongside
/// it and yields `None` if it fails or exceeds `COUNT_MAX_TIME`.
async fn open_export_cursor(state: State<'_, AppState>, session_id: &str, db: &str, coll: &str, src: &ExportSource) -> Result<(Cursor<Document>, Option<u64>), AppError> {
    open_cursor(state, session_id, db, coll, src, true).await
}

/// Same as `open_export_cursor` but skips the count, for a second pass where the caller already has `total`.
async fn open_write_cursor(state: State<'_, AppState>, session_id: &str, db: &str, coll: &str, src: &ExportSource) -> Result<Cursor<Document>, AppError> {
    Ok(open_cursor(state, session_id, db, coll, src, false).await?.0)
}

/// The stages an export runs for `pipeline` (the source's skip appended); a writing pipeline is refused.
pub(crate) fn export_stages(pipeline: &str, skip: u64, db: &str, coll: &str) -> Result<Vec<Document>, AppError> {
    let mut stages = crate::json_bson::canonical_string_to_doc_array(pipeline, "pipeline must be an array of stages", "each pipeline stage must be an object")?;
    if crate::audit::pipeline_write_target(&stages, db, coll).is_some() {
        return Err(AppError::Query("A pipeline with $out or $merge cannot be exported".into()));
    }
    if skip > 0 {
        stages.push(doc! { "$skip": skip as i64 });
    }
    Ok(stages)
}

async fn open_cursor(state: State<'_, AppState>, session_id: &str, db: &str, coll: &str, src: &ExportSource, with_count: bool) -> Result<(Cursor<Document>, Option<u64>), AppError> {
    let client = state.client(session_id).await?;
    let collection = client.database(db).collection::<Document>(coll);
    if let Some(pipeline) = &src.pipeline {
        let stages = export_stages(pipeline, src.skip, db, coll)?;
        let mut counted = stages.clone();
        let count = async {
            if !with_count {
                return None;
            }
            counted.push(doc! { "$count": "n" });
            let mut c = collection.aggregate(counted).max_time(COUNT_MAX_TIME).await.ok()?;
            let d = c.try_next().await.ok()?;
            Some(d.and_then(|d| d.get_i64("n").ok().or_else(|| d.get_i32("n").ok().map(i64::from))).unwrap_or(0) as u64)
        };
        let (cursor, total) = tokio::join!(collection.aggregate(stages), count);
        return Ok((cursor?, total));
    }
    let (filter_doc, sort_doc, proj_doc) = build_find_options(src.filter.as_deref(), src.sort.as_deref(), src.projection.as_deref())?;
    let mut q = collection.find(filter_doc.clone()).sort(sort_doc);
    if src.skip > 0 {
        q = q.skip(src.skip);
    }
    if let Some(p) = proj_doc {
        q = q.projection(p);
    }
    let count = async {
        if !with_count {
            return None;
        }
        match (count_strategy(&filter_doc), src.skip) {
            (CountStrategy::Estimated, skip) => collection.estimated_document_count().await.ok().map(|n| n.saturating_sub(skip)),
            (CountStrategy::Exact, 0) => collection.count_documents(filter_doc.clone()).max_time(COUNT_MAX_TIME).await.ok(),
            (CountStrategy::Exact, skip) => collection.count_documents(filter_doc.clone()).skip(skip).max_time(COUNT_MAX_TIME).await.ok(),
        }
    };
    let (cursor, total) = tokio::join!(q, count);
    Ok((cursor?, total))
}

/// The next document of an export cursor, with the source's `omit` paths removed. Cancel is
/// checked while waiting too: a pipeline's first batch (a `$group` / `$sort`) can take minutes.
async fn next_doc(cursor: &mut Cursor<Document>, cancel: &std::sync::atomic::AtomicBool, src: &ExportSource) -> Result<Option<Document>, AppError> {
    check_cancelled(cancel)?;
    let next = cursor.try_next();
    tokio::pin!(next);
    let d = loop {
        tokio::select! {
            r = &mut next => break r?,
            _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => check_cancelled(cancel)?,
        }
    };
    Ok(d.map(|mut d| {
        for p in &src.omit {
            remove_path(&mut d, p);
        }
        d
    }))
}

/// Write one element into a streaming JSON-array body: opening `[` for the first element, `,` before each subsequent one, then the document JSON.
pub(super) fn write_json_array_element<W: Write>(w: &mut W, doc_json: &str, first: bool) -> std::io::Result<()> {
    w.write_all(if first { b"[\n" } else { b",\n" })?;
    w.write_all(doc_json.as_bytes())
}
/// Close a streaming JSON-array body; `any` = at least one element was written (empty array is written as `[]`).
pub(super) fn finish_json_array<W: Write>(w: &mut W, any: bool) -> std::io::Result<()> {
    w.write_all(if any { b"\n]" } else { b"[]" })
}


/// First pass of a two-pass export (CSV columns, SQL schema): feeds every document to `observe`,
/// reporting progress against `report_total` (twice the match count). Returns the documents scanned.
async fn scan_pass(
    cursor: &mut Cursor<Document>,
    src: &ExportSource,
    cancel: &std::sync::atomic::AtomicBool,
    on_progress: &Channel<ExportProgress>,
    report_total: Option<u64>,
    mut observe: impl FnMut(&Document),
) -> Result<u64, AppError> {
    let mut scanned: u64 = 0;
    while let Some(d) = next_doc(cursor, cancel, src).await? {
        observe(&d);
        scanned += 1;
        if scanned.is_multiple_of(PROGRESS_BATCH) {
            let _ = on_progress.send(ExportProgress { done: scanned, total: report_total });
        }
    }
    Ok(scanned)
}

pub async fn export_json_progress(
    session_id: String,
    db: String,
    coll: String,
    source: ExportSource,
    path: String,
    on_progress: Channel<ExportProgress>,
    state: State<'_, AppState>,
) -> Result<u64, AppError> {
    let cancel = state.begin_cancel(&session_id, CancelScope::Job).await;
    let (mut cursor, total) = open_export_cursor(state, &session_id, &db, &coll, &source).await?;

    let p = std::path::Path::new(&path);
    let mut w = create_output_writer(p)?;

    let count = cleanup_on_err(p, async {
        let mut count: u64 = 0;
        while let Some(d) = next_doc(&mut cursor, &cancel, &source).await? {
            let s = doc_to_canonical_string(d)?;
            write_json_array_element(&mut w, &s, count == 0).map_err(AppError::io)?;
            count += 1;
            if count.is_multiple_of(PROGRESS_BATCH) {
                let _ = on_progress.send(ExportProgress { done: count, total });
            }
        }
        finish_json_array(&mut w, count > 0).map_err(AppError::io)?;
        w.flush().map_err(AppError::io)?;
        Ok(count)
    })
    .await?;

    let _ = on_progress.send(ExportProgress { done: count, total });
    Ok(count)
}
pub async fn export_bson_progress(
    session_id: String,
    db: String,
    coll: String,
    source: ExportSource,
    path: String,
    on_progress: Channel<ExportProgress>,
    state: State<'_, AppState>,
) -> Result<u64, AppError> {
    let cancel = state.begin_cancel(&session_id, CancelScope::Job).await;
    let (mut cursor, total) = open_export_cursor(state, &session_id, &db, &coll, &source).await?;

    let p = std::path::Path::new(&path);
    let mut w = create_output_writer(p)?;

    let count = cleanup_on_err(p, async {
        let mut count: u64 = 0;
        while let Some(d) = next_doc(&mut cursor, &cancel, &source).await? {
            let bytes = mongodb::bson::to_vec(&d).map_err(|e| AppError::Parse(e.to_string()))?;
            w.write_all(&bytes).map_err(AppError::io)?;
            count += 1;
            if count.is_multiple_of(PROGRESS_BATCH) {
                let _ = on_progress.send(ExportProgress { done: count, total });
            }
        }
        w.flush().map_err(AppError::io)?;
        Ok(count)
    })
    .await?;

    let _ = on_progress.send(ExportProgress { done: count, total });
    Ok(count)
}
pub async fn export_csv_progress(
    session_id: String,
    db: String,
    coll: String,
    source: ExportSource,
    path: String,
    on_progress: Channel<ExportProgress>,
    state: State<'_, AppState>,
) -> Result<u64, AppError> {
    let cancel = state.begin_cancel(&session_id, CancelScope::Job).await;
    let (mut scan_cursor, total) = open_export_cursor(state.clone(), &session_id, &db, &coll, &source).await?;
    let report_total = total.map(|t| t * 2);

    let mut columns_acc = crate::csv_export::ColumnAccumulator::new();
    let scanned = scan_pass(&mut scan_cursor, &source, &cancel, &on_progress, report_total, |d| columns_acc.observe(d)).await?;
    let columns = columns_acc.into_columns();

    let mut write_cursor = open_write_cursor(state, &session_id, &db, &coll, &source).await?;

    let p = std::path::Path::new(&path);
    let mut w = create_output_writer(p)?;

    let count = cleanup_on_err(p, async {
        let mut count: u64 = 0;
        if scanned > 0 {
            crate::csv_export::write_header(&mut w, &columns).map_err(AppError::io)?;
            while let Some(d) = next_doc(&mut write_cursor, &cancel, &source).await? {
                crate::csv_export::write_row(&mut w, &columns, &d).map_err(AppError::io)?;
                count += 1;
                if count.is_multiple_of(PROGRESS_BATCH) {
                    let _ = on_progress.send(ExportProgress { done: scanned + count, total: report_total });
                }
            }
        }
        w.flush().map_err(AppError::io)?;
        Ok(count)
    })
    .await?;

    let _ = on_progress.send(ExportProgress { done: scanned + count, total: report_total.map(|_| scanned * 2) });
    Ok(count)
}
pub async fn export_sql_progress(
    session_id: String,
    db: String,
    coll: String,
    source: ExportSource,
    path: String,
    on_progress: Channel<ExportProgress>,
    state: State<'_, AppState>,
) -> Result<u64, AppError> {
    let cancel = state.begin_cancel(&session_id, CancelScope::Job).await;
    let (mut scan_cursor, total) = open_export_cursor(state.clone(), &session_id, &db, &coll, &source).await?;
    let report_total = total.map(|t| t * 2);

    let mut schema = crate::sql_export::SqlSchemaAccumulator::new();
    let scanned = scan_pass(&mut scan_cursor, &source, &cancel, &on_progress, report_total, |d| schema.observe(d)).await?;
    let (columns, types) = schema.finish();

    let mut write_cursor = open_write_cursor(state, &session_id, &db, &coll, &source).await?;

    let p = std::path::Path::new(&path);
    let mut w = create_output_writer(p)?;

    let count = cleanup_on_err(p, async {
        let mut count: u64 = 0;
        if scanned > 0 {
            crate::sql_export::write_create_table(&mut w, &coll, &columns, &types)
                .map_err(AppError::io)?;
            while let Some(d) = next_doc(&mut write_cursor, &cancel, &source).await? {
                crate::sql_export::write_insert(&mut w, &coll, &columns, &d, count == 0)
                    .map_err(AppError::io)?;
                count += 1;
                if count.is_multiple_of(PROGRESS_BATCH) {
                    let _ = on_progress.send(ExportProgress { done: scanned + count, total: report_total });
                }
            }
        }
        w.flush().map_err(AppError::io)?;
        Ok(count)
    })
    .await?;

    let _ = on_progress.send(ExportProgress { done: scanned + count, total: report_total.map(|_| scanned * 2) });
    Ok(count)
}
pub async fn export_query_progress(
    session_id: String,
    db: String,
    coll: String,
    filter: Option<String>,
    sort: Option<String>,
    projection: Option<String>,
    on_progress: Channel<ExportProgress>,
    state: State<'_, AppState>,
) -> Result<Vec<RawDoc>, AppError> {
    let cancel = state.begin_cancel(&session_id, CancelScope::Job).await;
    let source = ExportSource::find(filter, sort, projection);
    let (mut cursor, total) = open_export_cursor(state, &session_id, &db, &coll, &source).await?;
    // Fail fast on the counted total; the in-loop guard below still covers a cursor that outgrows it.
    if let Some(total) = total.filter(|t| *t > MAX_SHOW_ALL_DOCS) {
        return Err(show_all_cap_error(Some(total)));
    }

    let mut docs = Vec::new();
    let mut bytes: usize = 0;
    while let Some(d) = cursor.try_next().await? {
        check_cancelled(&cancel)?;
        if docs.len() as u64 >= MAX_SHOW_ALL_DOCS {
            return Err(show_all_cap_error(None)); // never truncate silently -- a partial set read as complete is worse
        }
        let s = doc_to_raw(d)?;
        bytes += s.get().len();
        if bytes > MAX_SHOW_ALL_BYTES {
            return Err(show_all_byte_cap_error()); // ditto: a handful of oversized docs can blow memory well under the doc-count cap
        }
        docs.push(s);
        if (docs.len() as u64).is_multiple_of(PROGRESS_BATCH) {
            let _ = on_progress.send(ExportProgress { done: docs.len() as u64, total });
        }
    }
    let _ = on_progress.send(ExportProgress { done: docs.len() as u64, total });
    Ok(docs)
}

use super::super::query::build_find_options;
use super::{check_cancelled, cleanup_on_err, create_output_writer, ExportProgress, PROGRESS_BATCH};
use crate::bson_json::{doc_to_canonical_string, doc_to_raw, RawDoc};
use crate::core::{Channel, State};
use crate::error::AppError;
use crate::state::{AppState, CancelScope};
use futures::stream::TryStreamExt;
use mongodb::bson::Document;
use mongodb::Cursor;
use std::io::Write;

/// Hard ceilings on `export_query_progress` ("Show all"); the UI's confirm dialog is only advisory.
/// The Query tab's script-driven show-all (`query_page`/`aggregate`) is not covered.
const MAX_SHOW_ALL_DOCS: u64 = 200_000;
const MAX_SHOW_ALL_BYTES: usize = 256 * 1024 * 1024;

/// Actionable message for the "Show all" document cap.
fn show_all_cap_error(matched: Option<u64>) -> AppError {
    let scope = match matched {
        Some(n) => format!("matches {n} documents"),
        None => format!("matches more than {MAX_SHOW_ALL_DOCS} documents"),
    };
    AppError::Query(format!(
        "This query {scope}, over the {MAX_SHOW_ALL_DOCS} document limit for \"Show all\". \
         Narrow the filter, or export the result to a file instead."
    ))
}

fn show_all_byte_cap_error() -> AppError {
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

/// Shared setup for the `export_*` commands: open the sorted (optionally projected) cursor over
/// matching documents and return it with the match count when it is cheap to get. The cursor opens
/// immediately; the count runs alongside it and yields `None` if it fails or exceeds `COUNT_MAX_TIME`.
async fn open_export_cursor(
    state: State<'_, AppState>,
    session_id: &str,
    db: &str,
    coll: &str,
    filter: Option<&str>,
    sort: Option<&str>,
    projection: Option<&str>,
) -> Result<(Cursor<Document>, Option<u64>), AppError> {
    open_cursor(state, session_id, db, coll, filter, sort, projection, true).await
}

/// Same as `open_export_cursor` but skips the count, for a second pass where the caller already has `total`.
async fn open_write_cursor(
    state: State<'_, AppState>,
    session_id: &str,
    db: &str,
    coll: &str,
    filter: Option<&str>,
    sort: Option<&str>,
    projection: Option<&str>,
) -> Result<Cursor<Document>, AppError> {
    Ok(open_cursor(state, session_id, db, coll, filter, sort, projection, false).await?.0)
}

async fn open_cursor(
    state: State<'_, AppState>,
    session_id: &str,
    db: &str,
    coll: &str,
    filter: Option<&str>,
    sort: Option<&str>,
    projection: Option<&str>,
    with_count: bool,
) -> Result<(Cursor<Document>, Option<u64>), AppError> {
    let client = state.client(session_id).await?;
    let collection = client.database(db).collection::<Document>(coll);
    let (filter_doc, sort_doc, proj_doc) = build_find_options(filter, sort, projection)?;
    let mut q = collection.find(filter_doc.clone()).sort(sort_doc);
    if let Some(p) = proj_doc {
        q = q.projection(p);
    }
    let count = async {
        if !with_count {
            return None;
        }
        match count_strategy(&filter_doc) {
            CountStrategy::Estimated => collection.estimated_document_count().await.ok(),
            CountStrategy::Exact => collection
                .count_documents(filter_doc.clone())
                .max_time(COUNT_MAX_TIME)
                .await
                .ok(),
        }
    };
    let (cursor, total) = tokio::join!(q, count);
    Ok((cursor?, total))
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
    cancel: &std::sync::atomic::AtomicBool,
    on_progress: &Channel<ExportProgress>,
    report_total: Option<u64>,
    mut observe: impl FnMut(&Document),
) -> Result<u64, AppError> {
    let mut scanned: u64 = 0;
    while let Some(d) = cursor.try_next().await? {
        check_cancelled(cancel)?;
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
    filter: Option<String>,
    sort: Option<String>,
    projection: Option<String>,
    path: String,
    on_progress: Channel<ExportProgress>,
    state: State<'_, AppState>,
) -> Result<u64, AppError> {
    let cancel = state.begin_cancel(&session_id, CancelScope::Job).await;
    let (mut cursor, total) = open_export_cursor(
        state, &session_id, &db, &coll,
        filter.as_deref(), sort.as_deref(), projection.as_deref(),
    )
    .await?;

    let p = std::path::Path::new(&path);
    let mut w = create_output_writer(p)?;

    let count = cleanup_on_err(p, async {
        let mut count: u64 = 0;
        while let Some(d) = cursor.try_next().await? {
            check_cancelled(&cancel)?;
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
    filter: Option<String>,
    sort: Option<String>,
    projection: Option<String>,
    path: String,
    on_progress: Channel<ExportProgress>,
    state: State<'_, AppState>,
) -> Result<u64, AppError> {
    let cancel = state.begin_cancel(&session_id, CancelScope::Job).await;
    let (mut cursor, total) = open_export_cursor(
        state, &session_id, &db, &coll,
        filter.as_deref(), sort.as_deref(), projection.as_deref(),
    )
    .await?;

    let p = std::path::Path::new(&path);
    let mut w = create_output_writer(p)?;

    let count = cleanup_on_err(p, async {
        let mut count: u64 = 0;
        while let Some(d) = cursor.try_next().await? {
            check_cancelled(&cancel)?;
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
    filter: Option<String>,
    sort: Option<String>,
    projection: Option<String>,
    path: String,
    on_progress: Channel<ExportProgress>,
    state: State<'_, AppState>,
) -> Result<u64, AppError> {
    let cancel = state.begin_cancel(&session_id, CancelScope::Job).await;
    let (mut scan_cursor, total) = open_export_cursor(
        state.clone(), &session_id, &db, &coll,
        filter.as_deref(), sort.as_deref(), projection.as_deref(),
    )
    .await?;
    let report_total = total.map(|t| t * 2);

    let mut columns_acc = crate::csv_export::ColumnAccumulator::new();
    let scanned = scan_pass(&mut scan_cursor, &cancel, &on_progress, report_total, |d| columns_acc.observe(d)).await?;
    let columns = columns_acc.into_columns();

    let mut write_cursor = open_write_cursor(
        state, &session_id, &db, &coll,
        filter.as_deref(), sort.as_deref(), projection.as_deref(),
    )
    .await?;

    let p = std::path::Path::new(&path);
    let mut w = create_output_writer(p)?;

    let count = cleanup_on_err(p, async {
        let mut count: u64 = 0;
        if scanned > 0 {
            crate::csv_export::write_header(&mut w, &columns).map_err(AppError::io)?;
            while let Some(d) = write_cursor.try_next().await? {
                check_cancelled(&cancel)?;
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
    filter: Option<String>,
    sort: Option<String>,
    projection: Option<String>,
    path: String,
    on_progress: Channel<ExportProgress>,
    state: State<'_, AppState>,
) -> Result<u64, AppError> {
    let cancel = state.begin_cancel(&session_id, CancelScope::Job).await;
    let (mut scan_cursor, total) = open_export_cursor(
        state.clone(), &session_id, &db, &coll,
        filter.as_deref(), sort.as_deref(), projection.as_deref(),
    )
    .await?;
    let report_total = total.map(|t| t * 2);

    let mut schema = crate::sql_export::SqlSchemaAccumulator::new();
    let scanned = scan_pass(&mut scan_cursor, &cancel, &on_progress, report_total, |d| schema.observe(d)).await?;
    let (columns, types) = schema.finish();

    let mut write_cursor = open_write_cursor(
        state, &session_id, &db, &coll,
        filter.as_deref(), sort.as_deref(), projection.as_deref(),
    )
    .await?;

    let p = std::path::Path::new(&path);
    let mut w = create_output_writer(p)?;

    let count = cleanup_on_err(p, async {
        let mut count: u64 = 0;
        if scanned > 0 {
            crate::sql_export::write_create_table(&mut w, &coll, &columns, &types)
                .map_err(AppError::io)?;
            while let Some(d) = write_cursor.try_next().await? {
                check_cancelled(&cancel)?;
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
    let (mut cursor, total) = open_export_cursor(
        state, &session_id, &db, &coll,
        filter.as_deref(), sort.as_deref(), projection.as_deref(),
    )
    .await?;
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

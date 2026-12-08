use super::{summarize_import, ExportProgress, ImportResult, InsertMode, PROGRESS_BATCH};
use crate::bson_import::count_bson_docs_streaming;
use crate::core::{Channel, State};
use crate::error::AppError;
use crate::json_import::{count_jsonl_lines, detect_json_array, parse_array_element, parse_jsonl_line};
use crate::state::AppState;
use futures::stream::{self, StreamExt};
use mongodb::bson::Document;
use mongodb::error::ErrorKind;
use tokio::sync::mpsc;

/// Folds an unordered `insert_many`'s write errors into `inserted`/`errors`, remapping each batch-local index to `raw_idx[index]`.
pub(crate) fn apply_unordered_write_errors(
    write_errors: &[mongodb::error::IndexedWriteError],
    raw_idx: &[usize],
    batch_len: u64,
    inserted: &mut u64,
    errors: &mut Vec<String>,
) {
    for w in write_errors {
        let raw = raw_idx.get(w.index).copied().unwrap_or(w.index);
        errors.push(format!("doc#{raw}: {}", w.message));
    }
    *inserted += batch_len.saturating_sub(write_errors.len() as u64);
}

/// Folds an ordered `insert_many`'s single write error: only documents strictly before `write_error.index` actually landed.
pub(crate) fn apply_ordered_write_error(
    write_error: &mongodb::error::IndexedWriteError,
    raw_idx: &[usize],
    inserted: &mut u64,
    errors: &mut Vec<String>,
) {
    *inserted += write_error.index as u64;
    let raw = raw_idx.get(write_error.index).copied().unwrap_or(write_error.index);
    errors.push(format!("doc#{raw}: {}", write_error.message));
}

/// Inserts one already-parsed batch under `mode`; returns `true` if the caller should stop pulling further batches (`StopOnFirstError` only).
pub(crate) async fn insert_batch(
    collection: &mongodb::Collection<Document>,
    batch: Vec<Document>,
    raw_idx: &[usize],
    mode: InsertMode,
    inserted: &mut u64,
    errors: &mut Vec<String>,
) -> bool {
    match mode {
        InsertMode::SkipDuplicates => {
            insert_many_unordered(collection, batch, raw_idx, inserted, errors).await;
            false
        }
        InsertMode::StopOnFirstError => {
            insert_many_ordered(collection, batch, raw_idx, inserted, errors).await
        }
        InsertMode::UpsertById => {
            upsert_by_id(collection, batch, raw_idx, inserted, errors).await;
            false
        }
    }
}

async fn insert_many_unordered(
    collection: &mongodb::Collection<Document>,
    batch: Vec<Document>,
    raw_idx: &[usize],
    inserted: &mut u64,
    errors: &mut Vec<String>,
) {
    let batch_len = batch.len() as u64;
    match collection.insert_many(batch).ordered(false).await {
        Ok(res) => *inserted += res.inserted_ids.len() as u64,
        Err(e) => match &*e.kind {
            ErrorKind::InsertMany(ime) => match &ime.write_errors {
                Some(we) => apply_unordered_write_errors(we, raw_idx, batch_len, inserted, errors),
                None => errors.push(e.to_string()),
            },
            // Non-write errors are recorded, not propagated: the helper stays infallible like BSON import.
            _ => errors.push(e.to_string()),
        },
    }
}

/// Returns `true` if a write error occurred (the caller should stop pulling further batches).
async fn insert_many_ordered(
    collection: &mongodb::Collection<Document>,
    batch: Vec<Document>,
    raw_idx: &[usize],
    inserted: &mut u64,
    errors: &mut Vec<String>,
) -> bool {
    match collection.insert_many(batch).ordered(true).await {
        Ok(res) => {
            *inserted += res.inserted_ids.len() as u64;
            false
        }
        Err(e) => match &*e.kind {
            ErrorKind::InsertMany(ime) => match ime.write_errors.as_deref() {
                Some([first, ..]) => {
                    apply_ordered_write_error(first, raw_idx, inserted, errors);
                    true
                }
                _ => {
                    errors.push(e.to_string());
                    true
                }
            },
            _ => {
                errors.push(e.to_string());
                true
            }
        },
    }
}

/// Bounded fan-out for per-document `replace_one` — avoids `Client::bulk_write` (server 8.0+ only) so upsert-by-id stays compatible with older servers.
const UPSERT_CONCURRENCY: usize = 16;

async fn upsert_by_id(
    collection: &mongodb::Collection<Document>,
    batch: Vec<Document>,
    raw_idx: &[usize],
    inserted: &mut u64,
    errors: &mut Vec<String>,
) {
    let mut results: Vec<(usize, Result<(), String>)> = stream::iter(batch.into_iter().zip(raw_idx.iter().copied()))
        .map(|(doc, raw)| {
            let collection = collection.clone();
            async move {
                let Some(id) = doc.get("_id").cloned() else {
                    return (raw, Err("upsert requires an _id field".to_string()));
                };
                let filter = mongodb::bson::doc! { "_id": id };
                match collection.replace_one(filter, doc).upsert(true).await {
                    Ok(_) => (raw, Ok(())),
                    Err(e) => (raw, Err(e.to_string())),
                }
            }
        })
        .buffer_unordered(UPSERT_CONCURRENCY)
        .collect()
        .await;
    results.sort_by_key(|(raw, _)| *raw);
    for (raw, r) in results {
        match r {
            Ok(()) => *inserted += 1,
            Err(e) => errors.push(format!("doc#{raw}: {e}")),
        }
    }
}

/// One item from any JSON/JSONL/BSON import producer: parsed, or an unprefixed parse-error message.
type ImportItem = Result<Document, String>;

/// Drains `rx`, inserting each batch and reporting progress, until the channel closes or `insert_batch` signals stop.
async fn consume_import_batches(
    mut rx: mpsc::Receiver<Result<Vec<ImportItem>, AppError>>,
    collection: &mongodb::Collection<Document>,
    insert_mode: InsertMode,
    total: u64,
    on_progress: &Channel<ExportProgress>,
) -> Result<ImportResult, AppError> {
    let mut inserted: u64 = 0;
    let mut errors: Vec<String> = Vec::new();
    let mut done: u64 = 0;

    while let Some(chunk) = rx.recv().await {
        let items = chunk?;
        let batch_len = items.len();
        let raw_start = done as usize;
        let mut docs = Vec::with_capacity(batch_len);
        let mut raw_idx = Vec::with_capacity(batch_len);
        for (i, item) in items.into_iter().enumerate() {
            match item {
                Ok(d) => {
                    docs.push(d);
                    raw_idx.push(raw_start + i);
                }
                Err(e) => errors.push(format!("doc#{}: {e}", raw_start + i)),
            }
        }
        let mut stop = false;
        if !docs.is_empty() {
            stop = insert_batch(collection, docs, &raw_idx, insert_mode, &mut inserted, &mut errors).await;
        }
        done += batch_len as u64;
        let _ = on_progress.send(ExportProgress { done, total: Some(total) });
        if stop {
            break;
        }
    }
    Ok(summarize_import(inserted, errors))
}

/// Drives a per-document producer on a blocking thread, batching `PROGRESS_BATCH` items at a time
/// over a bounded channel -- shared scaffolding for the JSONL/JSON-array/BSON import producers.
/// `next` is called repeatedly and should return `Ok(Some(item))` per parsed item, `Ok(None)` at
/// end of input, or `Err` for a fatal read/parse error that aborts the whole import.
fn spawn_batched_producer(
    mut next: impl FnMut() -> Result<Option<ImportItem>, AppError> + Send + 'static,
) -> mpsc::Receiver<Result<Vec<ImportItem>, AppError>> {
    let (tx, rx) = mpsc::channel(2);
    tokio::task::spawn_blocking(move || {
        let mut batch: Vec<ImportItem> = Vec::with_capacity(PROGRESS_BATCH as usize);
        loop {
            match next() {
                Ok(Some(item)) => {
                    batch.push(item);
                    if batch.len() >= PROGRESS_BATCH as usize
                        && tx.blocking_send(Ok(std::mem::take(&mut batch))).is_err()
                    {
                        return; // consumer dropped rx (StopOnFirstError early exit)
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    let _ = tx.blocking_send(Err(e));
                    return;
                }
            }
        }
        if !batch.is_empty() {
            let _ = tx.blocking_send(Ok(batch));
        }
    });
    rx
}

/// Streams a JSONL file, sending `PROGRESS_BATCH`-sized batches over a bounded channel.
fn spawn_jsonl_producer(path: String) -> mpsc::Receiver<Result<Vec<ImportItem>, AppError>> {
    use std::io::BufRead as _;
    let mut lines: Option<std::io::Lines<std::io::BufReader<std::fs::File>>> = None;
    spawn_batched_producer(move || {
        let it = match &mut lines {
            Some(it) => it,
            None => {
                let file = std::fs::File::open(&path).map_err(AppError::io)?;
                lines.insert(std::io::BufReader::new(file).lines())
            }
        };
        loop {
            match it.next() {
                Some(Ok(line)) => {
                    if let Some(item) = parse_jsonl_line(&line) {
                        return Ok(Some(item));
                    } // else: blank line, pull the next one
                }
                Some(Err(e)) => return Err(AppError::io(e)),
                None => return Ok(None),
            }
        }
    })
}

/// Streams a JSON-array file via `json_stream::ArrayElementReader`, sending `PROGRESS_BATCH`-sized
/// batches over a bounded channel.
fn spawn_json_array_producer(path: String) -> mpsc::Receiver<Result<Vec<ImportItem>, AppError>> {
    let mut elements: Option<crate::json_stream::ArrayElementReader<std::io::BufReader<std::fs::File>>> = None;
    spawn_batched_producer(move || {
        let it = match &mut elements {
            Some(it) => it,
            None => {
                let file = std::fs::File::open(&path).map_err(AppError::io)?;
                let reader = std::io::BufReader::new(file);
                let reader = crate::json_stream::ArrayElementReader::new(reader).map_err(AppError::Parse)?;
                elements.insert(reader)
            }
        };
        match it.next_element() {
            Ok(Some(text)) => Ok(Some(parse_array_element(&text))),
            Ok(None) => Ok(None),
            Err(e) => Err(AppError::Parse(e)),
        }
    })
}

/// Streams concatenated BSON documents, reading exactly `total` documents (already validated by
/// the count pass), sending `PROGRESS_BATCH`-sized batches over a bounded channel.
fn spawn_bson_producer(path: String, total: u64) -> mpsc::Receiver<Result<Vec<ImportItem>, AppError>> {
    let mut reader: Option<std::io::BufReader<std::fs::File>> = None;
    let mut remaining = total;
    spawn_batched_producer(move || {
        let r = match &mut reader {
            Some(r) => r,
            None => {
                let file = std::fs::File::open(&path).map_err(AppError::io)?;
                reader.insert(std::io::BufReader::new(file))
            }
        };
        if remaining == 0 {
            return Ok(None);
        }
        remaining -= 1;
        match Document::from_reader(r) {
            Ok(d) => Ok(Some(Ok(d))),
            Err(e) => Err(AppError::Parse(e.to_string())),
        }
    })
}
pub async fn import_documents(
    session_id: String,
    db: String,
    coll: String,
    path: String,
    insert_mode: InsertMode,
    on_progress: Channel<ExportProgress>,
    state: State<'_, AppState>,
) -> Result<ImportResult, AppError> {
    state.ensure_writable(&session_id).await?;

    state
        .audited(&session_id, crate::audit::SOURCE_IMPORT, "import_documents", &format!("{db}.{coll}"), None, |r: &ImportResult| Some(r.inserted), async {
        let count_path = path.clone();
        let (is_array, total) = tokio::task::spawn_blocking(move || -> Result<(bool, u64), AppError> {
            let is_array = detect_json_array(&count_path)?;
            let file = std::fs::File::open(&count_path).map_err(AppError::io)?;
            let reader = std::io::BufReader::new(file);
            let total = if is_array {
                crate::json_stream::count_array_elements(reader).map_err(AppError::Parse)?
            } else {
                count_jsonl_lines(reader)?
            };
            Ok((is_array, total))
        })
        .await
        .map_err(AppError::io)??;

        let client = state.client(&session_id).await?;
        let collection = client.database(&db).collection::<Document>(&coll);

        let rx = if is_array {
            spawn_json_array_producer(path)
        } else {
            spawn_jsonl_producer(path)
        };
        consume_import_batches(rx, &collection, insert_mode, total, &on_progress).await
        })
        .await
}

pub async fn import_bson(
    session_id: String,
    db: String,
    coll: String,
    path: String,
    insert_mode: InsertMode,
    on_progress: Channel<ExportProgress>,
    state: State<'_, AppState>,
) -> Result<ImportResult, AppError> {
    state.ensure_writable(&session_id).await?;

    state
        .audited(&session_id, crate::audit::SOURCE_IMPORT, "import_bson", &format!("{db}.{coll}"), None, |r: &ImportResult| Some(r.inserted), async {
        let count_path = path.clone();
        let total = tokio::task::spawn_blocking(move || -> Result<u64, AppError> {
            let file = std::fs::File::open(&count_path).map_err(AppError::io)?;
            count_bson_docs_streaming(std::io::BufReader::new(file))
        })
        .await
        .map_err(AppError::io)??;

        let client = state.client(&session_id).await?;
        let collection = client.database(&db).collection::<Document>(&coll);

        let rx = spawn_bson_producer(path, total);
        consume_import_batches(rx, &collection, insert_mode, total, &on_progress).await
        })
        .await
}

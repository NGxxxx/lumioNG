//! File import/export services: JSON/JSONL/BSON import (`import.rs`), JSON/BSON/CSV/SQL export and
//! "Show all" (`export.rs`), plus the small file helpers the frontend calls directly.

use crate::core::State;
use crate::error::AppError;
use crate::state::{AppState, CancelScope};
use std::sync::atomic::Ordering;

mod export;
mod import;
pub use export::*;
pub use import::*;

#[cfg(test)]
mod tests;

const MAX_IMPORT_ERRORS: usize = 5;
const PROGRESS_BATCH: u64 = 1000;

#[derive(serde::Serialize, Clone)]
pub struct ExportProgress {
    pub done: u64,
    /// `None` while the match count is unknown (filtered count timed out) -> indeterminate progress.
    pub total: Option<u64>,
}

/// Shared setup for the `export_*` commands: create the parent directory if needed and open a buffered writer at `path`, truncating any existing file.
pub(crate) fn create_output_writer(path: &std::path::Path) -> Result<std::io::BufWriter<std::fs::File>, AppError> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(AppError::io)?;
    }
    let file = std::fs::File::create(path).map_err(AppError::io)?;
    Ok(std::io::BufWriter::new(file))
}

#[derive(serde::Serialize)]
pub struct ImportResult {
    pub inserted: u64,
    pub failed: u64,
    pub errors: Vec<String>,
}

/// Build an ImportResult from an inserted count and error messages, capping errors at MAX_IMPORT_ERRORS.
pub(crate) fn summarize_import(inserted: u64, mut errors: Vec<String>) -> ImportResult {
    let failed = errors.len() as u64;
    errors.truncate(MAX_IMPORT_ERRORS);
    ImportResult { inserted, failed, errors }
}

/// Shared insert behavior across every import path; default is `SkipDuplicates`.
#[derive(Debug, Clone, Copy, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InsertMode {
    /// `insert_many(..).ordered(false)` — every document in the batch is
    /// attempted regardless of an earlier one failing (e.g. a duplicate `_id`).
    SkipDuplicates,
    /// `replace_one` with `upsert: true`, keyed on `_id`, looped one document at a time within the
    /// batch (still bounded to one batch's documents in flight).
    UpsertById,
    /// `insert_many(..).ordered(true)` — stops at the first write error; documents after the
    /// failing one (in this batch and in any later batch) are never attempted.
    StopOnFirstError,
}

/// Writes `bytes` to `path`, creating its parent directories first.
fn write_creating_dirs(path: &str, bytes: &[u8]) -> Result<(), AppError> {
    let p = std::path::Path::new(path);
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir).map_err(AppError::io)?;
    }
    std::fs::write(p, bytes).map_err(AppError::io)
}

pub fn write_text_file(path: String, contents: String) -> Result<(), AppError> {
    write_creating_dirs(&path, contents.as_bytes())
}

/// Writes base64-encoded bytes to a user-chosen path (e.g. the relationship diagram's PNG export).
pub fn write_base64_file(path: String, data: String) -> Result<(), AppError> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let bytes = STANDARD
        .decode(data.as_bytes())
        .map_err(|e| AppError::Io(format!("invalid base64: {e}")))?;
    write_creating_dirs(&path, &bytes)
}

/// Reads a file's byte length without loading its content — backs the frontend's large-file
/// confirm gate, checked before any import path starts parsing.
pub fn import_file_size(path: String) -> Result<u64, AppError> {
    std::fs::metadata(&path)
        .map(|m| m.len())
        .map_err(AppError::io)
}

/// Full paths of the regular files directly inside `dir` (not recursive), sorted — the frontend
/// picks the importable ones when a whole folder (e.g. a `mongodump` database directory) is chosen.
pub fn list_dir_files(dir: String) -> Result<Vec<String>, AppError> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&dir).map_err(AppError::io)? {
        let entry = entry.map_err(AppError::io)?;
        if entry.file_type().map_err(AppError::io)?.is_file() {
            out.push(entry.path().to_string_lossy().into_owned());
        }
    }
    out.sort();
    Ok(out)
}

/// Reads a text file if it exists, `None` if it doesn't — used to detect a companion
/// `.metadata.json` sidecar next to a chosen import file without treating "missing" as an error.
pub fn read_text_file_if_exists(path: String) -> Result<Option<String>, AppError> {
    match std::fs::read_to_string(&path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(AppError::io(e)),
    }
}

/// Checks the per-session cancel flag; returns an error to unwind the export/import loop once the user requests cancellation.
pub(crate) fn check_cancelled(cancel: &std::sync::atomic::AtomicBool) -> Result<(), AppError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::Query("Export cancelled".into()));
    }
    Ok(())
}

/// Runs `fut`; on error, best-effort deletes the (already-created) partial output file at `path`
/// before propagating, so a mid-export I/O failure or cancellation doesn't leave a truncated file.
pub(crate) async fn cleanup_on_err<T>(
    path: &std::path::Path,
    fut: impl std::future::Future<Output = Result<T, AppError>>,
) -> Result<T, AppError> {
    match fut.await {
        Ok(v) => Ok(v),
        Err(e) => {
            let _ = std::fs::remove_file(path);
            Err(e)
        }
    }
}

/// Cancels the session's in-flight background job (export, Show ALL fetch, GridFS download).
pub async fn cancel_export(session_id: String, state: State<'_, AppState>) -> Result<(), AppError> {
    state.request_cancel(&session_id, CancelScope::Job).await;
    Ok(())
}

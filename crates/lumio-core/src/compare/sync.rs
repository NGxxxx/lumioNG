//! The write side of data sync, driven by the same merge-join as the diff.

use super::*;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncFlags {
    pub insert_missing: bool,
    pub replace_different: bool,
    pub delete_extra: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncCounts {
    pub insert: u64,
    pub replace: u64,
    pub delete: u64,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncReport {
    pub dry_run: bool,
    /// What the plan calls for (in a dry run: what would be written).
    pub planned: SyncCounts,
    /// What the server reports as written (always zero in a dry run).
    pub applied: SyncCounts,
    pub failed: u64,
    /// First few write errors, for the user.
    pub errors: Vec<String>,
    pub summary: DiffSummary,
    /// Stopped by the user; batches already sent stay written.
    pub cancelled: bool,
    /// Planned writes that neither applied nor failed: the target changed meanwhile (e.g. a document
    /// to replace was already gone). `planned - applied - failed`; 0 for a dry or cancelled run.
    pub skipped: u64,
    /// Pairs matched by `_id` whose `_id` values have different BSON types (e.g. int vs long): a
    /// replace cannot change `_id` in place, so they are left alone and not planned.
    pub type_conflicts: u64,
}

/// What one write batch did. `Err` from a sink method is fatal and stops the sync.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BatchOutcome {
    pub applied: u64,
    pub failed: u64,
    pub errors: Vec<String>,
}

/// Where sync writes go: the real one talks to MongoDB and audits each batch; tests record calls.
pub trait SyncSink {
    fn insert(&mut self, docs: Vec<Document>) -> impl std::future::Future<Output = Result<BatchOutcome, AppError>> + Send;
    /// `(target _id, replacement)` pairs.
    fn replace(&mut self, docs: Vec<(Bson, Document)>) -> impl std::future::Future<Output = Result<BatchOutcome, AppError>> + Send;
    fn delete(&mut self, ids: Vec<Bson>) -> impl std::future::Future<Output = Result<BatchOutcome, AppError>> + Send;
}

/// Documents per write batch.
pub const SYNC_BATCH: usize = 1000;

/// A batch is also sent once its documents reach this many bytes, keeping each write command well
/// under the 16 MB command limit.
const SYNC_BATCH_BYTES: usize = 8 * 1024 * 1024;
const MAX_REPORTED_ERRORS: usize = 5;

#[derive(Default)]
struct Pending {
    insert: Vec<Document>,
    replace: Vec<(Bson, Document)>,
    delete: Vec<Bson>,
    insert_bytes: usize,
    replace_bytes: usize,
}

fn doc_len(d: &Document) -> usize {
    mongodb::bson::to_vec(d).map(|v| v.len()).unwrap_or(0)
}

impl SyncReport {
    fn absorb(&mut self, which: fn(&mut SyncCounts) -> &mut u64, out: BatchOutcome) {
        *which(&mut self.applied) += out.applied;
        self.failed += out.failed;
        for e in out.errors {
            if self.errors.len() < MAX_REPORTED_ERRORS {
                self.errors.push(e);
            }
        }
    }

    fn written(&self) -> u64 {
        self.applied.insert + self.applied.replace + self.applied.delete
    }

    fn note(&mut self, msg: String) {
        if self.errors.len() < MAX_REPORTED_ERRORS {
            self.errors.push(msg);
        }
    }
}

impl SyncCounts {
    fn total(&self) -> u64 {
        self.insert + self.replace + self.delete
    }
}

async fn flush_inserts<K: SyncSink>(p: &mut Pending, sink: &mut K, r: &mut SyncReport) -> Result<(), AppError> {
    if !p.insert.is_empty() {
        let out = sink.insert(std::mem::take(&mut p.insert)).await?;
        r.absorb(|c| &mut c.insert, out);
        p.insert_bytes = 0;
    }
    Ok(())
}

async fn flush_replaces<K: SyncSink>(p: &mut Pending, sink: &mut K, r: &mut SyncReport) -> Result<(), AppError> {
    if !p.replace.is_empty() {
        let out = sink.replace(std::mem::take(&mut p.replace)).await?;
        r.absorb(|c| &mut c.replace, out);
        p.replace_bytes = 0;
    }
    Ok(())
}

async fn flush_deletes<K: SyncSink>(p: &mut Pending, sink: &mut K, r: &mut SyncReport) -> Result<(), AppError> {
    if !p.delete.is_empty() {
        let out = sink.delete(std::mem::take(&mut p.delete)).await?;
        r.absorb(|c| &mut c.delete, out);
    }
    Ok(())
}

/// The target document's `_id`, which every replace and delete is addressed by.
fn target_id(doc: Option<&Document>) -> Option<Bson> {
    doc.and_then(|d| d.get("_id")).cloned()
}

/// Planned operations beyond `limits`, per kind.
fn over(planned: &SyncCounts, limits: &SyncCounts) -> SyncCounts {
    SyncCounts {
        insert: planned.insert.saturating_sub(limits.insert),
        replace: planned.replace.saturating_sub(limits.replace),
        delete: planned.delete.saturating_sub(limits.delete),
    }
}

/// Makes the target collection match the source for the enabled operations: documents only in the
/// source are inserted, differing ones replaced with the source version, ones only in the target
/// deleted. The join's "src" is the side read from, "dst" the side written to (the caller resolves
/// the direction). A dry run walks the same join and counts, but never calls `sink`.
///
/// `limits` (the dry run's planned counts) are per-operation ceilings for a real run: the moment one
/// would be passed, nothing more is written (unsent batches are dropped), the rest of the join is
/// only counted, and the run fails with the extra operations by kind and what was already written.
///
/// `tick(read, written)` runs after every step; returning `false` stops (report `cancelled`), leaving
/// batches already sent in place and dropping the unsent remainder.
pub async fn run_sync<S, D, K>(
    mut join: MergeJoin<S, D>,
    flags: SyncFlags,
    key_is_id: bool,
    dry_run: bool,
    limits: Option<SyncCounts>,
    sink: &mut K,
    mut tick: impl FnMut(u64, u64) -> bool,
) -> Result<SyncReport, AppError>
where
    S: Stream<Item = Result<Document, AppError>> + Unpin,
    D: Stream<Item = Result<Document, AppError>> + Unpin,
    K: SyncSink,
{
    let mut r = SyncReport { dry_run, ..Default::default() };
    let mut p = Pending::default();
    // Set once a ceiling is passed: from then on the join is only counted.
    let mut halted = dry_run;
    let res: Result<(), AppError> = async {
        loop {
            let (a, b) = join.read();
            if !tick(a + b, r.written()) {
                r.cancelled = true;
                return Ok(());
            }
            let Some(item) = join.next().await? else { break };
            count(&mut r.summary, item.kind);
            let wanted = match item.kind {
                DiffKind::OnlySrc => flags.insert_missing,
                DiffKind::Different => flags.replace_different,
                DiffKind::OnlyDst => flags.delete_extra,
                DiffKind::Same => false,
            };
            if !wanted {
                continue;
            }
            if item.kind == DiffKind::Different && key_is_id {
                let ty = |d: &Option<Document>| d.as_ref().and_then(|d| d.get("_id")).map(|v| v.element_type());
                if ty(&item.src) != ty(&item.dst) {
                    r.type_conflicts += 1;
                    let key = crate::bson_json::bson_to_canonical_string(&item.key).unwrap_or_default();
                    r.note(format!("_id {key}: type change — cannot replace in place (skipped)"));
                    continue;
                }
            }
            match item.kind {
                DiffKind::OnlySrc => r.planned.insert += 1,
                DiffKind::Different => r.planned.replace += 1,
                _ => r.planned.delete += 1,
            }
            if !halted {
                if let Some(l) = &limits {
                    if over(&r.planned, l).total() > 0 {
                        halted = true;
                        p = Pending::default();
                    }
                }
            }
            if halted {
                continue;
            }
            match item.kind {
                DiffKind::OnlySrc => {
                    let Some(doc) = item.src else { continue };
                    p.insert_bytes += doc_len(&doc);
                    p.insert.push(doc);
                    if p.insert.len() >= SYNC_BATCH || p.insert_bytes >= SYNC_BATCH_BYTES {
                        flush_inserts(&mut p, sink, &mut r).await?;
                    }
                }
                DiffKind::Different => {
                    let (Some(id), Some(mut doc)) = (target_id(item.dst.as_ref()), item.src) else {
                        r.absorb(|c| &mut c.replace, BatchOutcome { applied: 0, failed: 1, errors: vec!["destination document has no _id".into()] });
                        continue;
                    };
                    // Matched by another key: the target keeps its own _id.
                    if !key_is_id {
                        doc.remove("_id");
                    }
                    p.replace_bytes += doc_len(&doc);
                    p.replace.push((id, doc));
                    if p.replace.len() >= SYNC_BATCH || p.replace_bytes >= SYNC_BATCH_BYTES {
                        flush_replaces(&mut p, sink, &mut r).await?;
                    }
                }
                _ => {
                    let Some(id) = target_id(item.dst.as_ref()) else {
                        r.absorb(|c| &mut c.delete, BatchOutcome { applied: 0, failed: 1, errors: vec!["destination document has no _id".into()] });
                        continue;
                    };
                    p.delete.push(id);
                    if p.delete.len() >= SYNC_BATCH {
                        flush_deletes(&mut p, sink, &mut r).await?;
                    }
                }
            }
        }
        if !halted {
            flush_inserts(&mut p, sink, &mut r).await?;
            flush_replaces(&mut p, sink, &mut r).await?;
            flush_deletes(&mut p, sink, &mut r).await?;
        }
        Ok(())
    }
    .await;
    let written = || {
        format!("Already written: {} inserted, {} replaced, {} deleted.", r.applied.insert, r.applied.replace, r.applied.delete)
    };
    if let Err(e) = res {
        return Err(if r.written() == 0 { e } else { AppError::Query(format!("{e} — stopped. {}", written())) });
    }
    if let (false, false, Some(l)) = (dry_run, r.cancelled, &limits) {
        let x = over(&r.planned, l);
        if x.total() > 0 {
            return Err(AppError::Query(format!(
                "The data changed since the dry run: {} more inserts, {} more replaces, {} more deletes than it announced. \
                 Nothing further was written; run the dry run again. {}",
                x.insert,
                x.replace,
                x.delete,
                written()
            )));
        }
    }
    if !dry_run && !r.cancelled {
        r.skipped = r.planned.total().saturating_sub(r.written() + r.failed);
    }
    Ok(r)
}

//! Streaming comparison of two collections: a merge-join over two cursors sorted by the same key,
//! holding one document per side at a time (O(1) memory). Documents are compared as normalized
//! BSON bytes (keys sorted recursively, optional ignored fields removed), so field order never
//! counts as a change. Also the write side of data sync ([`run_sync`]), driven by the same join.
//!
//! Pairing safety: keys are compared with MongoDB's BSON sort order ([`cmp_key`]). Every key read
//! from a side must be strictly greater than the previous one from that side; anything else (a
//! duplicate key, or an order this comparator disagrees with) aborts the merge instead of guessing,
//! so two documents are never mis-paired. Key types whose server order is not modeled exactly
//! (arrays at the top level, Decimal128, JavaScript, DBPointer, undefined) are refused up front.

use crate::error::AppError;
use futures::{Stream, StreamExt};
use mongodb::bson::{Bson, Document};
use std::cmp::Ordering;

/// At most this many differing keys are kept for browsing; past it, differences are only counted.
pub const MAX_DIFF_KEYS: usize = 100_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiffKind {
    OnlySrc,
    OnlyDst,
    Different,
    /// Only seen inside the join; never stored or reported as an item.
    Same,
}

/// One step of the join. The documents are moved out of the cursors, so carrying them costs nothing.
#[derive(Debug, Clone)]
pub struct DiffItem {
    pub kind: DiffKind,
    pub key: Bson,
    pub src: Option<Document>,
    pub dst: Option<Document>,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffSummary {
    pub only_src: u64,
    pub only_dst: u64,
    pub different: u64,
    pub same: u64,
    /// More differences than `cap`: the counts are complete, the stored key list is not.
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub struct DiffOptions {
    /// Field (dotted path allowed) both cursors are sorted by; `_id` by default.
    pub key: String,
    /// Fields (dotted paths) left out of the comparison, e.g. `updatedAt`.
    pub ignore_fields: Vec<String>,
    /// How many differing keys `merge_diff` hands to `on_item` (normally [`MAX_DIFF_KEYS`]).
    pub cap: usize,
}

// ── key order ──

/// Canonical BSON sort order of the types this comparator handles; `None` = not supported as a key.
fn type_rank(b: &Bson) -> Option<u8> {
    Some(match b {
        Bson::MinKey => 1,
        Bson::Null => 2,
        Bson::Int32(_) | Bson::Int64(_) | Bson::Double(_) => 3,
        Bson::String(_) | Bson::Symbol(_) => 4,
        Bson::Document(_) => 5,
        Bson::Array(_) => 6,
        Bson::Binary(_) => 7,
        Bson::ObjectId(_) => 8,
        Bson::Boolean(_) => 9,
        Bson::DateTime(_) => 10,
        Bson::Timestamp(_) => 11,
        Bson::RegularExpression(_) => 12,
        Bson::MaxKey => 13,
        _ => return None,
    })
}

/// `i` against `f` exactly (no rounding of `i` to f64). NaN sorts below every number, as on the server.
fn cmp_int_double(i: i64, f: f64) -> Ordering {
    if f.is_nan() {
        return Ordering::Greater;
    }
    if f >= 9_223_372_036_854_775_808.0 {
        return Ordering::Less;
    }
    if f < -9_223_372_036_854_775_808.0 {
        return Ordering::Greater;
    }
    let t = f.trunc();
    match i.cmp(&(t as i64)) {
        Ordering::Equal if f > t => Ordering::Less,
        Ordering::Equal if f < t => Ordering::Greater,
        o => o,
    }
}

fn cmp_double(a: f64, b: f64) -> Ordering {
    match (a.is_nan(), b.is_nan()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        _ => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
    }
}

fn cmp_number(a: &Bson, b: &Bson) -> Ordering {
    let int = |v: &Bson| match v {
        Bson::Int32(n) => Some(*n as i64),
        Bson::Int64(n) => Some(*n),
        _ => None,
    };
    let dbl = |v: &Bson| match v {
        Bson::Double(d) => *d,
        _ => f64::NAN,
    };
    match (int(a), int(b)) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(x), None) => cmp_int_double(x, dbl(b)),
        (None, Some(y)) => cmp_int_double(y, dbl(a)).reverse(),
        (None, None) => cmp_double(dbl(a), dbl(b)),
    }
}

/// Element-wise comparison used inside objects and nested arrays: type, then name, then value; shorter first.
fn cmp_elements<'a>(
    a: impl Iterator<Item = (&'a str, &'a Bson)>,
    mut b: impl Iterator<Item = (&'a str, &'a Bson)>,
) -> Option<Ordering> {
    for (ka, va) in a {
        let Some((kb, vb)) = b.next() else { return Some(Ordering::Greater) };
        let o = type_rank(va)?.cmp(&type_rank(vb)?).then_with(|| ka.as_bytes().cmp(kb.as_bytes()));
        if o != Ordering::Equal {
            return Some(o);
        }
        let o = cmp_value(va, vb)?;
        if o != Ordering::Equal {
            return Some(o);
        }
    }
    Some(if b.next().is_some() { Ordering::Less } else { Ordering::Equal })
}

fn cmp_value(a: &Bson, b: &Bson) -> Option<Ordering> {
    let (ra, rb) = (type_rank(a)?, type_rank(b)?);
    if ra != rb {
        return Some(ra.cmp(&rb));
    }
    Some(match (a, b) {
        (Bson::MinKey, Bson::MinKey) | (Bson::Null, Bson::Null) | (Bson::MaxKey, Bson::MaxKey) => Ordering::Equal,
        (Bson::String(x) | Bson::Symbol(x), Bson::String(y) | Bson::Symbol(y)) => x.as_bytes().cmp(y.as_bytes()),
        (Bson::Document(x), Bson::Document(y)) => {
            return cmp_elements(x.iter().map(|(k, v)| (k.as_str(), v)), y.iter().map(|(k, v)| (k.as_str(), v)));
        }
        (Bson::Array(x), Bson::Array(y)) => {
            // Nested arrays (inside an object key) compare like documents with keys "0", "1", …
            return cmp_elements(x.iter().map(|v| ("", v)), y.iter().map(|v| ("", v)));
        }
        (Bson::Binary(x), Bson::Binary(y)) => x
            .bytes
            .len()
            .cmp(&y.bytes.len())
            .then_with(|| u8::from(x.subtype).cmp(&u8::from(y.subtype)))
            .then_with(|| x.bytes.cmp(&y.bytes)),
        (Bson::ObjectId(x), Bson::ObjectId(y)) => x.bytes().cmp(&y.bytes()),
        (Bson::Boolean(x), Bson::Boolean(y)) => x.cmp(y),
        (Bson::DateTime(x), Bson::DateTime(y)) => x.timestamp_millis().cmp(&y.timestamp_millis()),
        (Bson::Timestamp(x), Bson::Timestamp(y)) => (x.time, x.increment).cmp(&(y.time, y.increment)),
        (Bson::RegularExpression(x), Bson::RegularExpression(y)) => {
            x.pattern.as_bytes().cmp(y.pattern.as_bytes()).then_with(|| x.options.as_bytes().cmp(y.options.as_bytes()))
        }
        _ if ra == 3 => cmp_number(a, b),
        _ => return None,
    })
}

/// MongoDB ascending sort order of two key values, or `None` when either is (or contains) a type
/// this comparator does not model; callers abort in that case rather than risk a wrong pairing.
pub fn cmp_key(a: &Bson, b: &Bson) -> Option<Ordering> {
    if matches!(a, Bson::Array(_)) || matches!(b, Bson::Array(_)) {
        return None;
    }
    cmp_value(a, b)
}

/// The value at a dotted `path`; arrays along the path (or as the value) are refused.
pub(crate) fn key_of(doc: &Document, path: &str) -> Result<Bson, AppError> {
    let mut cur = doc;
    let mut parts = path.split('.').peekable();
    while let Some(p) = parts.next() {
        let v = cur.get(p).ok_or_else(|| AppError::Query(format!("A document has no `{path}` field; every document must have the comparison key.")))?;
        if parts.peek().is_none() {
            return match v {
                Bson::Array(_) => Err(AppError::Query(format!("The key `{path}` holds an array; array keys cannot be compared."))),
                v if cmp_key(v, v).is_none() => Err(AppError::Query(format!(
                    "The key `{path}` holds a value type that is not supported for comparison (Decimal128, JavaScript, DBPointer or undefined)."
                ))),
                v => Ok(v.clone()),
            };
        }
        cur = match v {
            Bson::Document(d) => d,
            Bson::Array(_) => return Err(AppError::Query(format!("The key `{path}` goes through an array; array keys cannot be compared."))),
            _ => return Err(AppError::Query(format!("A document has no `{path}` field; every document must have the comparison key."))),
        };
    }
    Err(AppError::Query("The comparison key is empty.".into()))
}

// ── normalization ──

/// `doc` with keys sorted at every depth (inside arrays too; array order is kept) and `ignore` paths removed.
fn sorted(doc: &Document, ignore: &[Vec<&str>]) -> Document {
    let mut entries: Vec<(&String, &Bson)> = doc
        .iter()
        .filter(|(k, _)| !ignore.iter().any(|p| p.len() == 1 && p[0] == k.as_str()))
        .collect();
    entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    entries
        .into_iter()
        .map(|(k, v)| {
            let sub: Vec<Vec<&str>> = ignore.iter().filter(|p| p.len() > 1 && p[0] == k.as_str()).map(|p| p[1..].to_vec()).collect();
            (k.clone(), sorted_value(v, &sub))
        })
        .collect()
}

fn sorted_value(v: &Bson, ignore: &[Vec<&str>]) -> Bson {
    match v {
        Bson::Document(d) => Bson::Document(sorted(d, ignore)),
        Bson::Array(items) => Bson::Array(items.iter().map(|i| sorted_value(i, &[])).collect()),
        other => other.clone(),
    }
}

/// The bytes two documents are compared by.
pub fn normalized_bytes(doc: &Document, ignore: &[Vec<&str>]) -> Result<Vec<u8>, AppError> {
    mongodb::bson::to_vec(&sorted(doc, ignore)).map_err(|e| AppError::Serialize(e.to_string()))
}

// ── the join ──

struct Side<S> {
    stream: S,
    head: Option<(Bson, Document)>,
    last: Option<Bson>,
    done: bool,
    name: &'static str,
    read: u64,
}

impl<S: Stream<Item = Result<Document, AppError>> + Unpin> Side<S> {
    fn new(stream: S, name: &'static str) -> Self {
        Side { stream, head: None, last: None, done: false, name, read: 0 }
    }

    async fn fill(&mut self, key: &str) -> Result<(), AppError> {
        if self.head.is_some() || self.done {
            return Ok(());
        }
        match self.stream.next().await {
            None => self.done = true,
            Some(doc) => {
                let doc = doc?;
                let k = key_of(&doc, key)?;
                if let Some(prev) = &self.last {
                    match cmp_key(prev, &k) {
                        Some(Ordering::Less) => {}
                        Some(Ordering::Equal) => {
                            return Err(AppError::Query(format!(
                                "Duplicate key value in the {} collection: `{key}` must be unique on both sides.",
                                self.name
                            )))
                        }
                        _ => {
                            return Err(AppError::Query(format!(
                                "The {} cursor is not sorted the way the comparison expects on `{key}` (a collation on the collection can cause this); stopped so no documents are paired wrongly.",
                                self.name
                            )))
                        }
                    }
                }
                self.last = Some(k.clone());
                self.read += 1;
                self.head = Some((k, doc));
            }
        }
        Ok(())
    }
}

/// The merge-join as a pull iterator: [`MergeJoin::next`] yields every key once, `Same` included.
pub struct MergeJoin<S, D> {
    src: Side<S>,
    dst: Side<D>,
    key: String,
    ignore: Vec<String>,
}

impl<S, D> MergeJoin<S, D>
where
    S: Stream<Item = Result<Document, AppError>> + Unpin,
    D: Stream<Item = Result<Document, AppError>> + Unpin,
{
    /// When the key is not `_id`, `_id` is left out of the comparison too: documents are matched by
    /// the key, and their `_id`s are expected to differ between deployments.
    pub fn new(src: S, dst: D, key: &str, ignore_fields: &[String]) -> Self {
        let mut ignore: Vec<String> = ignore_fields.iter().map(|f| f.trim().to_string()).filter(|f| !f.is_empty()).collect();
        if key != "_id" && !ignore.iter().any(|f| f == "_id") {
            ignore.push("_id".into());
        }
        MergeJoin { src: Side::new(src, "source"), dst: Side::new(dst, "destination"), key: key.to_string(), ignore }
    }

    /// Documents read so far from (source, destination).
    pub fn read(&self) -> (u64, u64) {
        (self.src.read, self.dst.read)
    }

    pub async fn next(&mut self) -> Result<Option<DiffItem>, AppError> {
        self.src.fill(&self.key).await?;
        self.dst.fill(&self.key).await?;
        let order = match (&self.src.head, &self.dst.head) {
            (None, None) => return Ok(None),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some((a, _)), Some((b, _))) => cmp_key(a, b).ok_or_else(|| AppError::Query("Key values cannot be compared.".into()))?,
        };
        Ok(Some(match order {
            Ordering::Less => {
                let (key, doc) = self.src.head.take().ok_or(AppError::Query("merge state".into()))?;
                DiffItem { kind: DiffKind::OnlySrc, key, src: Some(doc), dst: None }
            }
            Ordering::Greater => {
                let (key, doc) = self.dst.head.take().ok_or(AppError::Query("merge state".into()))?;
                DiffItem { kind: DiffKind::OnlyDst, key, src: None, dst: Some(doc) }
            }
            Ordering::Equal => {
                let (key, a) = self.src.head.take().ok_or(AppError::Query("merge state".into()))?;
                let (_, b) = self.dst.head.take().ok_or(AppError::Query("merge state".into()))?;
                // Identical documents (same field order) are the common case: skip the normalising copies.
                let same = (self.ignore.is_empty() && a == b) || {
                    let paths: Vec<Vec<&str>> = self.ignore.iter().map(|f| f.split('.').collect()).collect();
                    normalized_bytes(&a, &paths)? == normalized_bytes(&b, &paths)?
                };
                DiffItem { kind: if same { DiffKind::Same } else { DiffKind::Different }, key, src: Some(a), dst: Some(b) }
            }
        }))
    }
}

/// Tallies one join step into `summary`.
fn count(summary: &mut DiffSummary, kind: DiffKind) {
    match kind {
        DiffKind::OnlySrc => summary.only_src += 1,
        DiffKind::OnlyDst => summary.only_dst += 1,
        DiffKind::Different => summary.different += 1,
        DiffKind::Same => summary.same += 1,
    }
}

/// Compares two key-sorted streams. `on_item` receives the first `opts.cap` differences (never
/// `Same`); `tick` gets the number of documents read so far after every step and may return an
/// error (e.g. cancelled) to stop.
pub async fn merge_diff<S, D>(
    src: S,
    dst: D,
    opts: &DiffOptions,
    mut on_item: impl FnMut(DiffItem),
    mut tick: impl FnMut(u64) -> Result<(), AppError>,
) -> Result<DiffSummary, AppError>
where
    S: Stream<Item = Result<Document, AppError>> + Unpin,
    D: Stream<Item = Result<Document, AppError>> + Unpin,
{
    let mut join = MergeJoin::new(src, dst, &opts.key, &opts.ignore_fields);
    let mut summary = DiffSummary::default();
    let mut kept = 0usize;
    while let Some(item) = join.next().await? {
        count(&mut summary, item.kind);
        if item.kind != DiffKind::Same {
            if kept < opts.cap {
                kept += 1;
                on_item(item);
            } else {
                summary.truncated = true;
            }
        }
        let (a, b) = join.read();
        tick(a + b)?;
    }
    Ok(summary)
}

mod sync;
pub use sync::*;

#[cfg(test)]
mod tests;

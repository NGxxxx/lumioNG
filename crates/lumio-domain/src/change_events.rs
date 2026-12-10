//! Change-stream events: turn raw events into display rows, rebuild before/after states, filter.
//! Port of `changeEvents.ts`.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::doc::Doc;
use crate::doc_diff::{diff_docs, ChangeKind, DocChange};
use crate::extjson::{date_iso_from_ext, num_from_ext};
use crate::js::{js_string, parse_iso_ms, stringify};
use crate::local_time::{local_fields, OffsetFn};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChangeOp {
    Insert,
    Update,
    Replace,
    Delete,
    Other,
}

pub const CHANGE_OPS: [ChangeOp; 5] = [ChangeOp::Insert, ChangeOp::Update, ChangeOp::Replace, ChangeOp::Delete, ChangeOp::Other];

/// Where an event's `before` came from: the server's pre-image, the document's previous state seen
/// earlier in this recording, or unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeforeSource {
    PreImage,
    Session,
    None,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChangeEvent {
    pub seq: u64,
    /// Server time of the change (wallTime, else clusterTime), ms since epoch; receive time as fallback.
    pub time: f64,
    pub op: ChangeOp,
    /// The raw operationType ("insert", "drop", "rename", "invalidate"…).
    pub op_type: String,
    pub ns: String,
    /// Canonical ExtJSON text of documentKey._id; `None` for collection/database events.
    pub id_text: Option<String>,
    pub id: Option<Value>,
    /// Field paths an update set or removed.
    pub changed: Vec<String>,
    /// Shared with [`KnownDocs`] (one copy per document state, not one per holder).
    pub before: Option<Arc<Doc>>,
    pub after: Option<Arc<Doc>>,
    pub before_source: BeforeSource,
    pub raw: Doc,
    pub size: usize,
    /// Memory weight for the recording's budget: `size` plus the [`doc_weight`] of `before` and `after`.
    pub mem: usize,
}

/// Identifies one document across a database- or deployment-wide recording.
pub fn doc_key(ns: &str, id_text: &str) -> String {
    format!("{ns}|{id_text}")
}

fn as_doc(v: Option<&Value>) -> Option<&Doc> {
    v.and_then(Value::as_object)
}

fn op_of(t: &str) -> ChangeOp {
    match t {
        "insert" => ChangeOp::Insert,
        "update" => ChangeOp::Update,
        "replace" => ChangeOp::Replace,
        "delete" => ChangeOp::Delete,
        _ => ChangeOp::Other,
    }
}

fn event_time(raw: &Doc, fallback: f64) -> f64 {
    if let Some(ms) = raw.get("wallTime").and_then(date_iso_from_ext).and_then(|iso| parse_iso_ms(&iso)) {
        return ms;
    }
    let t = raw.get("clusterTime").and_then(|c| c.get("$timestamp")).and_then(|t| t.get("t"));
    t.and_then(num_from_ext).map_or(fallback, |sec| sec * 1000.0)
}

/// JS template interpolation of a possibly-missing value (`${x}`).
fn interp(v: Option<&Value>) -> String {
    v.map_or_else(|| "undefined".into(), js_string)
}

fn ns_of(raw: &Doc) -> String {
    let Some(ns) = as_doc(raw.get("ns")) else { return String::new() };
    if ns.get("coll").is_some_and(Value::is_string) {
        format!("{}.{}", interp(ns.get("db")), interp(ns.get("coll")))
    } else {
        match ns.get("db") {
            None | Some(Value::Null) => String::new(),
            Some(d) => js_string(d),
        }
    }
}

fn is_index(seg: &str) -> bool {
    !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit())
}

/// A copy of `node` with `segs` set to `value` (removed when `None`). Missing intermediates are
/// created as documents; array holes become `null`.
fn set_in(node: Option<&Value>, segs: &[&str], value: Option<&Value>) -> Value {
    let (head, rest) = segs.split_first().expect("non-empty path");
    if let (Some(Value::Array(arr)), true) = (node, is_index(head)) {
        let i: usize = head.parse().unwrap_or(usize::MAX);
        let mut copy = arr.clone();
        if !rest.is_empty() {
            let child = set_in(copy.get(i), rest, value);
            if i >= copy.len() {
                copy.resize(i, Value::Null);
                copy.push(child);
            } else {
                copy[i] = child;
            }
        } else if let Some(v) = value {
            if i >= copy.len() {
                copy.resize(i, Value::Null);
                copy.push(v.clone());
            } else {
                copy[i] = v.clone();
            }
        } else if i < copy.len() {
            copy.remove(i);
        }
        return Value::Array(copy);
    }
    let mut copy: Map<String, Value> = as_doc(node).cloned().unwrap_or_default();
    if !rest.is_empty() {
        let child = set_in(copy.get(*head), rest, value);
        copy.insert((*head).to_string(), child);
    } else if let Some(v) = value {
        copy.insert((*head).to_string(), v.clone());
    } else {
        copy.shift_remove(*head);
    }
    Value::Object(copy)
}

fn get_in<'a>(node: &'a Value, segs: &[&str]) -> Option<&'a Value> {
    let mut cur = node;
    for s in segs {
        cur = match cur {
            Value::Array(a) if is_index(s) => a.get(s.parse::<usize>().ok()?)?,
            Value::Object(o) => o.get(*s)?,
            _ => return None,
        };
    }
    Some(cur)
}

fn arr<'a>(d: &'a Doc, k: &str) -> &'a [Value] {
    d.get(k).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// Applies an update event's `updateDescription` to the document's previous state — the exact
/// post-update state, unlike the looked-up `fullDocument`, which may include later writes.
pub fn apply_update_description(before: &Doc, ud: Option<&Value>) -> Doc {
    let empty = Map::new();
    let d = as_doc(ud).unwrap_or(&empty);
    let mut out = Value::Object(before.clone());
    for t in arr(d, "truncatedArrays") {
        let field = interp(t.get("field"));
        let segs: Vec<&str> = field.split('.').collect();
        let size = t.get("newSize").and_then(num_from_ext);
        if let (Some(Value::Array(a)), Some(size)) = (get_in(&out, &segs), size) {
            let keep = if size < 0.0 { a.len().saturating_sub(size.abs() as usize) } else { size as usize };
            let truncated = Value::Array(a.iter().take(keep).cloned().collect());
            out = set_in(Some(&out), &segs, Some(&truncated));
        }
    }
    for f in arr(d, "removedFields") {
        let path = js_string(f);
        out = set_in(Some(&out), &path.split('.').collect::<Vec<_>>(), None);
    }
    for (path, value) in as_doc(d.get("updatedFields")).into_iter().flatten() {
        out = set_in(Some(&out), &path.split('.').collect::<Vec<_>>(), Some(value));
    }
    match out {
        Value::Object(o) => o,
        _ => Doc::new(),
    }
}

fn changed_paths(ud: Option<&Value>) -> Vec<String> {
    let Some(d) = as_doc(ud) else { return vec![] };
    let set = as_doc(d.get("updatedFields")).into_iter().flatten().map(|(k, _)| k.clone());
    let removed = arr(d, "removedFields").iter().map(js_string);
    let truncated = arr(d, "truncatedArrays").iter().map(|t| interp(as_doc(Some(t)).and_then(|o| o.get("field"))));
    let mut seen = HashSet::new();
    set.chain(removed).chain(truncated).filter(|p| seen.insert(p.clone())).collect()
}

/// Approximate serialized size of a value (bytes of compact JSON), for memory budgets.
pub fn value_weight(v: &Value) -> usize {
    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) => 8,
        Value::String(s) => s.len() + 2,
        Value::Array(a) => 2 + a.iter().map(|x| value_weight(x) + 1).sum::<usize>(),
        Value::Object(o) => doc_weight(o),
    }
}

/// [`value_weight`] of a document.
pub fn doc_weight(d: &Doc) -> usize {
    2 + d.iter().map(|(k, v)| k.len() + 4 + value_weight(v)).sum::<usize>()
}

/// Default bounds of [`KnownDocs`]: documents, and their total [`doc_weight`].
pub const KNOWN_DOCS_CAP: usize = 20_000;
pub const KNOWN_DOCS_MAX_BYTES: usize = 8_000_000;

/// Latest known state per document (see [`doc_key`]); bounded by count and by weight, evicting the
/// least recently written (the newest is always kept).
#[derive(Debug, Clone)]
pub struct KnownDocs {
    cap: usize,
    max_bytes: usize,
    bytes: usize,
    next: u64,
    map: HashMap<String, (u64, Arc<Doc>, usize)>,
    order: BTreeMap<u64, String>,
}

impl Default for KnownDocs {
    fn default() -> Self {
        Self::with_budget(KNOWN_DOCS_CAP, KNOWN_DOCS_MAX_BYTES)
    }
}

impl KnownDocs {
    #[cfg(test)]
    pub fn new(cap: usize) -> Self {
        Self::with_budget(cap, KNOWN_DOCS_MAX_BYTES)
    }
    pub fn with_budget(cap: usize, max_bytes: usize) -> Self {
        KnownDocs { cap, max_bytes, bytes: 0, next: 0, map: HashMap::new(), order: BTreeMap::new() }
    }
    pub fn get(&self, k: &str) -> Option<&Doc> {
        self.map.get(k).map(|(_, d, _)| &**d)
    }
    fn get_shared(&self, k: &str) -> Option<Arc<Doc>> {
        self.map.get(k).map(|(_, d, _)| d.clone())
    }
    pub fn set(&mut self, k: &str, d: impl Into<Arc<Doc>>) {
        let d = d.into();
        let w = doc_weight(&d);
        self.set_weighed(k, d, w);
    }
    fn set_weighed(&mut self, k: &str, d: Arc<Doc>, w: usize) {
        self.delete(k);
        self.next += 1;
        self.map.insert(k.to_string(), (self.next, d, w));
        self.order.insert(self.next, k.to_string());
        self.bytes += w;
        while self.map.len() > 1 && (self.map.len() > self.cap || self.bytes > self.max_bytes) {
            let Some((_, oldest)) = self.order.pop_first() else { break };
            if let Some((_, _, w)) = self.map.remove(&oldest) {
                self.bytes -= w;
            }
        }
    }
    pub fn delete(&mut self, k: &str) {
        if let Some((seq, _, w)) = self.map.remove(k) {
            self.order.remove(&seq);
            self.bytes -= w;
        }
    }
    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.bytes = 0;
    }
    /// Total [`doc_weight`] of the documents kept.
    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        self.bytes
    }
    pub fn len(&self) -> usize {
        self.map.len()
    }
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Builds a display event from a raw change event and records the document's new state in `known`.
pub fn to_change_event(raw: Doc, seq: u64, received_at: f64, size: usize, known: &mut KnownDocs) -> ChangeEvent {
    let op_type = raw.get("operationType").and_then(Value::as_str).unwrap_or("unknown").to_string();
    let op = op_of(&op_type);
    let ns = ns_of(&raw);
    let id = as_doc(raw.get("documentKey")).and_then(|k| k.get("_id")).cloned();
    let id_text = id.as_ref().map(stringify);
    let key = id_text.as_deref().map(|t| doc_key(&ns, t));

    let pre = as_doc(raw.get("fullDocumentBeforeChange")).cloned().map(Arc::new);
    let prev = key.as_deref().and_then(|k| known.get_shared(k));
    let (before, before_source) = match (op, pre, prev) {
        (ChangeOp::Insert, ..) => (None, BeforeSource::None),
        (_, Some(p), _) => (Some(p), BeforeSource::PreImage),
        (_, None, Some(p)) => (Some(p), BeforeSource::Session),
        _ => (None, BeforeSource::None),
    };

    let full = || as_doc(raw.get("fullDocument")).cloned().map(Arc::new);
    let mut changed = vec![];
    let after = match op {
        ChangeOp::Insert | ChangeOp::Replace => full(),
        ChangeOp::Update => {
            changed = changed_paths(raw.get("updateDescription"));
            match &before {
                Some(b) => Some(Arc::new(apply_update_description(b, raw.get("updateDescription")))),
                None => full(),
            }
        }
        _ => None,
    };
    if op == ChangeOp::Replace {
        if let (Some(b), Some(a)) = (&before, &after) {
            changed = diff_docs(b, a).into_iter().map(|c| c.path).collect();
        }
    }
    let after_w = after.as_deref().map_or(0, doc_weight);
    let mem = size + before.as_deref().map_or(0, doc_weight) + after_w;
    if let Some(k) = &key {
        if op == ChangeOp::Delete {
            known.delete(k);
        } else if let Some(a) = &after {
            known.set_weighed(k, a.clone(), after_w);
        }
    }
    ChangeEvent {
        seq,
        time: event_time(&raw, received_at),
        op,
        op_type,
        ns,
        id_text,
        id,
        changed,
        before,
        after,
        before_source,
        raw,
        size,
        mem,
    }
}

/// Field-level changes of one event; for an update whose previous state is unknown, the
/// set/removed fields with their new values only.
pub fn event_changes(e: &ChangeEvent) -> Vec<DocChange> {
    if matches!(e.op, ChangeOp::Insert | ChangeOp::Delete) {
        return vec![];
    }
    if let (Some(b), Some(a)) = (&e.before, &e.after) {
        return diff_docs(b, a);
    }
    if e.op != ChangeOp::Update {
        return vec![];
    }
    let empty = Map::new();
    let ud = as_doc(e.raw.get("updateDescription")).unwrap_or(&empty);
    let set = as_doc(ud.get("updatedFields"))
        .into_iter()
        .flatten()
        .map(|(path, v)| DocChange { path: path.clone(), kind: ChangeKind::Changed, before: None, after: Some(v.clone()) });
    let removed =
        arr(ud, "removedFields").iter().map(|p| DocChange { path: js_string(p), kind: ChangeKind::Removed, before: None, after: None });
    set.chain(removed).collect()
}

/// Short text for the event list's "changes" column.
pub fn event_summary(e: &ChangeEvent) -> String {
    match e.op {
        ChangeOp::Update | ChangeOp::Replace => e.changed.join(", "),
        ChangeOp::Insert => {
            e.after.iter().flat_map(|a| a.keys()).filter(|k| *k != "_id").cloned().collect::<Vec<_>>().join(", ")
        }
        ChangeOp::Other => {
            as_doc(e.raw.get("to")).map_or_else(String::new, |to| format!("→ {}.{}", interp(to.get("db")), interp(to.get("coll"))))
        }
        ChangeOp::Delete => String::new(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventFilter {
    pub ops: HashSet<ChangeOp>,
    /// Case-insensitive text matched against the _id, namespace, op type and changed field paths.
    pub text: String,
}

pub fn matches_filter(e: &ChangeEvent, f: &EventFilter) -> bool {
    if !f.ops.contains(&e.op) {
        return false;
    }
    let q = crate::js::trim(&f.text).to_lowercase();
    if q.is_empty() {
        return true;
    }
    e.id_text.as_deref().unwrap_or("").to_lowercase().contains(&q)
        || e.ns.to_lowercase().contains(&q)
        || e.op_type.to_lowercase().contains(&q)
        || e.changed.iter().any(|p| p.to_lowercase().contains(&q))
}

/// Drops the oldest events until both the count and the total serialized size fit; always keeps
/// the newest event. Returns the kept tail.
pub fn trim_events<T>(events: &[T], max_count: usize, max_chars: usize, size: impl Fn(&T) -> usize) -> &[T] {
    let mut total = 0;
    let mut start = events.len();
    while start > 0 && events.len() - start < max_count && total + size(&events[start - 1]) <= max_chars {
        start -= 1;
        total += size(&events[start]);
    }
    if start == events.len() && !events.is_empty() {
        start -= 1;
    }
    &events[start..]
}

/// `$match` stage restricting a stream to one document (for "watch this document").
pub fn document_pipeline(id_text: &str) -> String {
    format!("[{{\"$match\":{{\"documentKey._id\":{id_text}}}}}]")
}

/// The recording as an Extended JSON array of the raw events, oldest first.
pub fn export_events(events: &[ChangeEvent]) -> String {
    let body: Vec<String> = events.iter().map(|e| stringify(&Value::Object(e.raw.clone()))).collect();
    format!("[\n{}\n]\n", body.join(",\n"))
}

/// Local wall-clock time with milliseconds: "14:03:07.120".
pub fn format_clock(ms: i64, off: OffsetFn) -> String {
    let (_, _, _, h, m, s, milli) = local_fields(ms, off);
    format!("{h:02}:{m:02}:{s:02}.{milli:03}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn int(n: i64) -> Value {
        json!({ "$numberInt": n.to_string() })
    }
    fn doc(v: Value) -> Doc {
        v.as_object().unwrap().clone()
    }
    fn ns() -> Value {
        json!({ "db": "app", "coll": "orders" })
    }
    fn insert(id: i64, fields: Value) -> Doc {
        let mut full = doc(json!({ "_id": int(id) }));
        full.extend(doc(fields));
        doc(json!({ "operationType": "insert", "ns": ns(), "documentKey": { "_id": int(id) }, "fullDocument": full }))
    }
    fn update(id: i64, updated: Value, extra: Value) -> Doc {
        let mut d = doc(json!({
            "operationType": "update", "ns": ns(), "documentKey": { "_id": int(id) },
            "updateDescription": { "updatedFields": updated, "removedFields": [], "truncatedArrays": [] }
        }));
        d.extend(doc(extra));
        d
    }
    fn delete(id: i64) -> Doc {
        doc(json!({ "operationType": "delete", "ns": ns(), "documentKey": { "_id": int(id) } }))
    }
    fn ch(path: &str, kind: ChangeKind, before: Option<Value>, after: Option<Value>) -> DocChange {
        DocChange { path: path.into(), kind, before, after }
    }

    #[test]
    fn sets_dotted_paths_without_mutating() {
        let before = doc(json!({ "a": { "b": int(1), "c": int(2) }, "list": [int(1), { "q": int(1) }] }));
        let out = apply_update_description(
            &before,
            Some(&json!({ "updatedFields": { "a.b": int(9), "list.1.q": int(5), "new.deep": true }, "removedFields": ["a.c"] })),
        );
        assert_eq!(Value::Object(out), json!({ "a": { "b": int(9) }, "list": [int(1), { "q": int(5) }], "new": { "deep": true } }));
        assert_eq!(before["a"]["c"], int(2));
    }

    #[test]
    fn truncates_before_setting() {
        let out = apply_update_description(
            &doc(json!({ "xs": [1, 2, 3, 4] })),
            Some(&json!({ "truncatedArrays": [{ "field": "xs", "newSize": int(2) }], "updatedFields": { "xs.1": 7 } })),
        );
        assert_eq!(Value::Object(out), json!({ "xs": [1, 7] }));
    }

    #[test]
    fn tracks_state_across_insert_update_delete() {
        let mut known = KnownDocs::default();
        let ins = to_change_event(insert(1, json!({ "status": "new", "n": int(1) })), 1, 0.0, 10, &mut known);
        assert_eq!((ins.op, ins.ns.as_str(), ins.id_text.as_deref()), (ChangeOp::Insert, "app.orders", Some("{\"$numberInt\":\"1\"}")));
        assert_eq!((ins.before.as_ref(), ins.before_source), (None, BeforeSource::None));

        // The looked-up fullDocument already shows a later write; the rebuilt state must not.
        let up = to_change_event(
            update(1, json!({ "status": "paid" }), json!({ "fullDocument": { "_id": int(1), "status": "shipped", "n": int(1) } })),
            2,
            0.0,
            10,
            &mut known,
        );
        assert_eq!(up.before_source, BeforeSource::Session);
        assert_eq!(up.before.as_deref(), Some(&doc(json!({ "_id": int(1), "status": "new", "n": int(1) }))));
        assert_eq!(up.after.as_deref(), Some(&doc(json!({ "_id": int(1), "status": "paid", "n": int(1) }))));
        assert_eq!(up.changed, ["status"]);
        assert_eq!(event_changes(&up), vec![ch("status", ChangeKind::Changed, Some(json!("new")), Some(json!("paid")))]);

        let del = to_change_event(delete(1), 3, 0.0, 10, &mut known);
        assert_eq!(del.before, up.after);
        assert_eq!(del.after, None);
        assert_eq!(known.len(), 0);
    }

    #[test]
    fn prefers_pre_image() {
        let mut known = KnownDocs::default();
        let e = to_change_event(
            update(2, json!({ "n": int(3) }), json!({ "fullDocumentBeforeChange": { "_id": int(2), "n": int(2) } })),
            1,
            0.0,
            1,
            &mut known,
        );
        assert_eq!(e.before_source, BeforeSource::PreImage);
        assert_eq!(event_changes(&e), vec![ch("n", ChangeKind::Changed, Some(int(2)), Some(int(3)))]);
    }

    #[test]
    fn without_previous_state_shows_new_values() {
        let e = to_change_event(
            update(3, json!({ "n": int(3) }), json!({ "fullDocument": { "_id": int(3), "n": int(3) } })),
            1,
            0.0,
            1,
            &mut KnownDocs::default(),
        );
        assert_eq!(e.before_source, BeforeSource::None);
        assert_eq!(e.after.as_deref(), Some(&doc(json!({ "_id": int(3), "n": int(3) }))));
        assert_eq!(event_changes(&e), vec![ch("n", ChangeKind::Changed, None, Some(int(3)))]);
    }

    #[test]
    fn diffs_replace_against_previous_state() {
        let mut known = KnownDocs::default();
        to_change_event(insert(4, json!({ "a": 1, "b": 2 })), 1, 0.0, 1, &mut known);
        let e = to_change_event(
            doc(json!({ "operationType": "replace", "ns": ns(), "documentKey": { "_id": int(4) }, "fullDocument": { "_id": int(4), "a": 1, "c": 3 } })),
            2,
            0.0,
            1,
            &mut known,
        );
        assert_eq!(e.changed, ["b", "c"]);
        assert_eq!(event_summary(&e), "b, c");
    }

    #[test]
    fn server_time_then_cluster_time_then_receive_time() {
        let mut k = KnownDocs::default();
        let mut a = insert(5, json!({}));
        a.insert("wallTime".into(), json!({ "$date": { "$numberLong": "1700000000123" } }));
        assert_eq!(to_change_event(a, 1, 9.0, 1, &mut k).time, 1_700_000_000_123.0);
        let mut b = insert(6, json!({}));
        b.insert("clusterTime".into(), json!({ "$timestamp": { "t": 1_700_000_000, "i": 1 } }));
        assert_eq!(to_change_event(b, 1, 9.0, 1, &mut k).time, 1_700_000_000_000.0);
        assert_eq!(to_change_event(insert(7, json!({})), 1, 9.0, 1, &mut k).time, 9.0);
    }

    #[test]
    fn collection_events_are_other() {
        let e = to_change_event(
            doc(json!({ "operationType": "rename", "ns": ns(), "to": { "db": "app", "coll": "old_orders" } })),
            1,
            0.0,
            1,
            &mut KnownDocs::default(),
        );
        assert_eq!((e.op, e.op_type.as_str(), e.id_text.as_deref()), (ChangeOp::Other, "rename", None));
        assert_eq!(event_summary(&e), "→ app.old_orders");
    }

    #[test]
    fn known_docs_evicts_least_recently_written() {
        let mut k = KnownDocs::new(2);
        k.set("a", Doc::new());
        k.set("b", Doc::new());
        k.set("a", doc(json!({ "x": 1 })));
        k.set("c", Doc::new());
        assert_eq!(k.get("b"), None);
        assert_eq!(k.get("a"), Some(&doc(json!({ "x": 1 }))));
    }

    #[test]
    fn known_docs_evicts_past_byte_budget_and_keeps_newest() {
        let big = |n: usize| doc(json!({ "s": "x".repeat(n) }));
        let w = doc_weight(&big(100));
        let mut k = KnownDocs::with_budget(100, w * 2);
        k.set("a", big(100));
        k.set("b", big(100));
        assert_eq!((k.len(), k.bytes()), (2, w * 2));
        k.set("c", big(100));
        assert_eq!((k.get("a"), k.len(), k.bytes()), (None, 2, w * 2));
        k.set("huge", big(10_000));
        assert_eq!(k.len(), 1, "a document over the budget is still kept alone");
        k.delete("huge");
        assert_eq!(k.bytes(), 0);
    }

    #[test]
    fn event_shares_after_with_known_and_weighs_its_copies() {
        let mut known = KnownDocs::default();
        let ins = to_change_event(insert(1, json!({ "status": "new" })), 1, 0.0, 10, &mut known);
        let after = ins.after.clone().unwrap();
        assert_eq!(Arc::strong_count(&after), 3, "the event, the known map and this test hold one copy");
        assert_eq!(ins.mem, 10 + doc_weight(&after));
        assert_eq!(known.bytes(), doc_weight(&after));
        let up = to_change_event(update(1, json!({ "status": "paid" }), json!({})), 2, 0.0, 10, &mut known);
        assert!(Arc::ptr_eq(up.before.as_ref().unwrap(), &after), "before is the known copy");
        assert_eq!(up.mem, 10 + doc_weight(&after) + doc_weight(up.after.as_ref().unwrap()));
    }

    #[test]
    fn weight_is_close_to_compact_json_length() {
        let d = doc(json!({ "a": "hello", "b": [1, 2, { "c": true }], "d": null }));
        let text = serde_json::to_string(&d).unwrap().len();
        let w = doc_weight(&d);
        assert!(w >= text && w <= text * 2, "{w} vs {text}");
    }

    fn events() -> Vec<ChangeEvent> {
        let mut known = KnownDocs::default();
        vec![
            to_change_event(insert(1, json!({ "status": "a" })), 1, 0.0, 100, &mut known),
            to_change_event(update(1, json!({ "items.0.qty": int(2) }), json!({})), 2, 0.0, 100, &mut known),
            to_change_event(delete(1), 3, 0.0, 100, &mut known),
        ]
    }

    #[test]
    fn filters_by_op_and_text() {
        let evs = events();
        let all: HashSet<_> = CHANGE_OPS.into_iter().collect();
        let f = |ops: HashSet<ChangeOp>, text: &str| EventFilter { ops, text: text.into() };
        let seqs = |flt: &EventFilter| evs.iter().filter(|e| matches_filter(e, flt)).map(|e| e.seq).collect::<Vec<_>>();
        assert_eq!(seqs(&f([ChangeOp::Update].into_iter().collect(), "")), [2]);
        assert_eq!(seqs(&f(all.clone(), "QTY")), [2]);
        assert_eq!(seqs(&f(all, "\"1\"")).len(), 3);
    }

    #[test]
    fn trims_oldest_by_count_and_size() {
        let evs = events();
        let seqs = |s: &[ChangeEvent]| s.iter().map(|e| e.seq).collect::<Vec<_>>();
        let size = |e: &ChangeEvent| e.size;
        assert_eq!(seqs(trim_events(&evs, 2, 1_000_000_000, size)), [2, 3]);
        assert_eq!(seqs(trim_events(&evs, 10, 250, size)), [2, 3]);
        assert_eq!(seqs(trim_events(&evs, 10, 50, size)), [3]);
        assert_eq!(trim_events(&evs, 10, 1_000_000_000, size).len(), evs.len());
    }

    #[test]
    fn pipeline_and_export() {
        assert_eq!(
            serde_json::from_str::<Value>(&document_pipeline("{\"$oid\":\"65f0c0ffee0000000000abcd\"}")).unwrap(),
            json!([{ "$match": { "documentKey._id": { "$oid": "65f0c0ffee0000000000abcd" } } }])
        );
        let evs = events();
        let exported: Value = serde_json::from_str(&export_events(&evs)).unwrap();
        assert_eq!(exported, Value::Array(evs.iter().map(|e| Value::Object(e.raw.clone())).collect()));
    }

    #[test]
    fn clock_is_local_with_millis() {
        // 2026-01-02 03:04:05.006 at UTC+7 = 2026-01-01T20:04:05.006Z.
        let ict = |_: i64| 420;
        let ms = parse_iso_ms("2026-01-01T20:04:05.006Z").unwrap() as i64;
        assert_eq!(format_clock(ms, &ict), "03:04:05.006");
    }
}

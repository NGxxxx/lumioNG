//! Database profiler entries (`system.profile`): display rows, speed and index hints, filtering,
//! and the mongosh statement to re-run one. Port of `profileEntries.ts`.
use std::collections::HashSet;

use serde_json::{json, Map, Value};

use crate::doc::Doc;
use crate::extjson::{date_iso_from_ext, num_from_ext};
use crate::js_compat::{clip_utf16, js_num_str, js_string, longer_than_utf16, parse_iso_ms, stringify};
use crate::json_util::{js_round, str_of, to_fixed};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QueryKind {
    Read,
    Write,
    Other,
}

pub const QUERY_KINDS: [QueryKind; 3] = [QueryKind::Read, QueryKind::Write, QueryKind::Other];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speed {
    Fast,
    Medium,
    Slow,
}

/// Below FAST_MS a query reads as fast; from SLOW_MS on as slow.
pub const FAST_MS: f64 = 100.0;
pub const SLOW_MS: f64 = 1000.0;

#[derive(Debug, Clone, PartialEq)]
pub struct QueryEntry {
    pub seq: u64,
    pub time: f64,
    /// The command name: find, aggregate, update, delete, insert, count, getMore…
    pub name: String,
    pub kind: QueryKind,
    pub ns: String,
    pub coll: String,
    pub millis: f64,
    /// planSummary (`"IXSCAN { status: 1 }"`, `"COLLSCAN"`); empty when the server gives none.
    pub plan: String,
    pub collscan: bool,
    pub docs_examined: Option<f64>,
    pub keys_examined: Option<f64>,
    pub returned: Option<f64>,
    /// Documents inserted / modified / deleted, for writes.
    pub affected: Option<f64>,
    /// The command as sent, without driver plumbing.
    pub command: Doc,
    pub app_name: String,
    pub client: String,
    pub raw: Doc,
    pub size: usize,
}

const READS: [&str; 7] = ["find", "aggregate", "count", "distinct", "getMore", "explain", "mapReduce"];
const WRITES: [&str; 5] = ["insert", "update", "delete", "findAndModify", "bulkWrite"];

/// Fields drivers add to every command that say nothing about the query itself.
const PLUMBING: [&str; 10] =
    ["lsid", "$clusterTime", "$db", "$readPreference", "txnNumber", "autocommit", "startTransaction", "apiVersion", "$audit", "signature"];

fn num(o: &Map<String, Value>, k: &str) -> Option<f64> {
    o.get(k).and_then(num_from_ext)
}

fn as_doc(v: Option<&Value>) -> Option<&Doc> {
    v.and_then(Value::as_object)
}

fn name_of(op: &str, command: &Doc) -> String {
    match op {
        "update" => "update".into(),
        "remove" => "delete".into(),
        "insert" => "insert".into(),
        "getmore" => "getMore".into(),
        _ => command.keys().next().cloned().unwrap_or_else(|| op.to_string()),
    }
}

pub fn to_query_entry(raw: Doc, seq: u64, received_at: f64, size: usize) -> QueryEntry {
    let op = str_of(raw.get("op")).unwrap_or_else(|| "command".into());
    let command: Doc = as_doc(raw.get("command"))
        .map(|c| c.iter().filter(|(k, _)| !PLUMBING.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    let name = name_of(&op, &command);
    let ns = str_of(raw.get("ns")).unwrap_or_default();
    let coll = ns.split_once('.').map_or_else(|| ns.clone(), |(_, c)| c.to_string());
    let plan = str_of(raw.get("planSummary")).unwrap_or_default();
    let ts = raw.get("ts").and_then(date_iso_from_ext).and_then(|iso| parse_iso_ms(&iso));
    let kind = if READS.contains(&name.as_str()) {
        QueryKind::Read
    } else if WRITES.contains(&name.as_str()) {
        QueryKind::Write
    } else {
        QueryKind::Other
    };
    QueryEntry {
        seq,
        time: ts.unwrap_or(received_at),
        kind,
        coll,
        millis: num(&raw, "millis").unwrap_or(0.0),
        collscan: plan.starts_with("COLLSCAN"),
        plan,
        docs_examined: num(&raw, "docsExamined"),
        keys_examined: num(&raw, "keysExamined"),
        returned: num(&raw, "nreturned"),
        affected: num(&raw, "ninserted").or_else(|| num(&raw, "nModified")).or_else(|| num(&raw, "ndeleted")),
        command,
        app_name: str_of(raw.get("appName")).unwrap_or_default(),
        client: str_of(raw.get("client")).unwrap_or_default(),
        name,
        ns,
        raw,
        size,
    }
}

pub fn speed_of(millis: f64) -> Speed {
    if millis >= SLOW_MS {
        Speed::Slow
    } else if millis >= FAST_MS {
        Speed::Medium
    } else {
        Speed::Fast
    }
}

/// "1.2 s" / "340 ms" / "0 ms".
pub fn format_millis(ms: f64) -> String {
    if ms >= 1000.0 {
        format!("{} s", to_fixed(ms / 1000.0, if ms >= 10_000.0 { 0 } else { 1 }))
    } else {
        format!("{} ms", js_num_str(js_round(ms)))
    }
}

/// A query that read far more than it returned, or scanned the whole collection: a missing index.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum IndexHint {
    Collscan,
    Ratio { examined: f64, returned: f64 },
}

/// Reads below this many examined documents are too small to matter.
const HINT_MIN_EXAMINED: f64 = 1000.0;
const HINT_RATIO: f64 = 100.0;

pub fn index_hint(e: &QueryEntry) -> Option<IndexHint> {
    let examined = e.docs_examined.unwrap_or(0.0);
    if examined < HINT_MIN_EXAMINED {
        return None;
    }
    if e.collscan {
        return Some(IndexHint::Collscan);
    }
    let out = if e.kind == QueryKind::Write { e.affected } else { e.returned }.unwrap_or(0.0);
    (examined >= HINT_RATIO * out.max(1.0)).then_some(IndexHint::Ratio { examined, returned: out })
}

fn compact(v: &Value) -> String {
    const MAX: usize = 160;
    let s = stringify(v);
    if longer_than_utf16(&s, MAX) {
        format!("{}…", clip_utf16(&s, MAX - 1))
    } else {
        s
    }
}

/// `c[k] ?? default`.
fn or<'a>(c: &'a Doc, k: &str, default: &'a Value) -> &'a Value {
    match c.get(k) {
        None | Some(Value::Null) => default,
        Some(v) => v,
    }
}

static EMPTY_OBJ: std::sync::LazyLock<Value> = std::sync::LazyLock::new(|| json!({}));

/// One-line description of what the query asked for.
pub fn query_summary(e: &QueryEntry) -> String {
    let c = &e.command;
    let empty = &*EMPTY_OBJ;
    match e.name.as_str() {
        "find" => compact(or(c, "filter", empty)),
        "aggregate" => match c.get("pipeline") {
            Some(Value::Array(p)) => p
                .iter()
                .map(|s| s.as_object().and_then(|o| o.keys().next().cloned()).unwrap_or_else(|| "?".into()))
                .collect::<Vec<_>>()
                .join(" → "),
            _ => String::new(),
        },
        "count" | "findAndModify" => compact(or(c, "query", empty)),
        "distinct" => {
            let key = match c.get("key") {
                None | Some(Value::Null) => String::new(),
                Some(k) => js_string(k),
            };
            format!("{key} {}", compact(or(c, "query", empty)))
        }
        "update" | "delete" => compact(or(c, "q", empty)),
        "insert" => e.affected.map(js_num_str).unwrap_or_default(),
        "getMore" => as_doc(e.raw.get("originatingCommand")).and_then(|o| o.keys().next().cloned()).unwrap_or_default(),
        _ => compact(&Value::Object(c.clone())),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct QueryFilter {
    pub kinds: HashSet<QueryKind>,
    /// Only queries that look like they lack an index.
    pub needs_index: bool,
    pub text: String,
}

pub fn matches_query_filter(e: &QueryEntry, f: &QueryFilter) -> bool {
    if !f.kinds.contains(&e.kind) || (f.needs_index && index_hint(e).is_none()) {
        return false;
    }
    let q = crate::js::trim(&f.text).to_lowercase();
    if q.is_empty() {
        return true;
    }
    [&e.ns, &e.name, &e.plan, &e.app_name].iter().any(|s| s.to_lowercase().contains(&q))
        || query_summary(e).to_lowercase().contains(&q)
}

/// JS truthiness of a JSON value (`undefined` = `None`).
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// A mongosh statement that runs the same query again (for the Query tab), or `None` when the
/// entry isn't worth re-running (getMore, killCursors, insert).
pub fn query_statement(e: &QueryEntry) -> Option<String> {
    let c = &e.command;
    let j = stringify;
    let empty = &*EMPTY_OBJ;
    let coll = format!("db.getCollection({})", j(&Value::String(e.coll.clone())));
    Some(match e.name.as_str() {
        "find" => {
            let proj = if truthy(c.get("projection")) { format!(", {}", j(&c["projection"])) } else { String::new() };
            let mut s = format!("{coll}.find({}{proj})", j(or(c, "filter", empty)));
            if truthy(c.get("sort")) {
                s += &format!(".sort({})", j(&c["sort"]));
            }
            if let Some(skip) = num(c, "skip").filter(|n| *n != 0.0) {
                s += &format!(".skip({})", js_num_str(skip));
            }
            if let Some(limit) = num(c, "limit").filter(|n| *n != 0.0) {
                s += &format!(".limit({})", js_num_str(limit));
            }
            s
        }
        "aggregate" => format!("{coll}.aggregate({})", j(or(c, "pipeline", &json!([])))),
        "count" => format!("{coll}.countDocuments({})", j(or(c, "query", empty))),
        "distinct" => format!("{coll}.distinct({}, {})", j(or(c, "key", &json!(""))), j(or(c, "query", empty))),
        "update" => {
            let m = if c.get("multi") == Some(&Value::Bool(true)) { "updateMany" } else { "updateOne" };
            format!("{coll}.{m}({}, {})", j(or(c, "q", empty)), j(or(c, "u", empty)))
        }
        "delete" => {
            let m = if num(c, "limit") == Some(1.0) { "deleteOne" } else { "deleteMany" };
            format!("{coll}.{m}({})", j(or(c, "q", empty)))
        }
        "getMore" | "killCursors" | "insert" => return None,
        _ => format!("db.runCommand({})", j(&Value::Object(c.clone()))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int(n: i64) -> Value {
        json!({ "$numberInt": n.to_string() })
    }
    fn ts() -> Value {
        json!({ "$date": { "$numberLong": "1792143371000" } })
    }
    fn doc(v: Value) -> Doc {
        v.as_object().unwrap().clone()
    }
    fn find() -> Value {
        json!({
            "op": "query", "ns": "shop.orders", "ts": ts(), "millis": int(1450), "planSummary": "COLLSCAN", "appName": "api",
            "command": { "find": "orders", "filter": { "status": "paid" }, "sort": { "i": int(1) }, "limit": int(3), "$db": "shop", "$readPreference": { "mode": "primary" } },
            "keysExamined": int(0), "docsExamined": int(250_000), "nreturned": int(3)
        })
    }
    fn agg() -> Value {
        json!({
            "op": "command", "ns": "shop.orders", "ts": ts(), "millis": int(12), "planSummary": "IXSCAN { s: 1 }",
            "command": { "aggregate": "orders", "pipeline": [{ "$match": { "s": "x" } }, { "$group": { "_id": "$s" } }], "cursor": {} },
            "docsExamined": int(50), "nreturned": int(1)
        })
    }
    fn update() -> Value {
        json!({
            "op": "update", "ns": "shop.orders", "ts": ts(), "millis": int(240),
            "command": { "q": { "i": { "$lt": int(5) } }, "u": { "$set": { "s": "y" } }, "multi": true, "upsert": false },
            "docsExamined": int(5000), "nModified": int(5)
        })
    }
    fn remove() -> Value {
        json!({ "op": "remove", "ns": "shop.orders", "ts": ts(), "millis": int(1), "command": { "q": { "_id": int(1) }, "limit": int(1) }, "ndeleted": int(1) })
    }
    fn entry(v: Value) -> QueryEntry {
        to_query_entry(doc(v), 1, 0.0, 1)
    }

    #[test]
    fn reads_fields_and_drops_plumbing() {
        let e = to_query_entry(doc(find()), 1, 0.0, 100);
        assert_eq!((e.name.as_str(), e.kind, e.ns.as_str(), e.coll.as_str()), ("find", QueryKind::Read, "shop.orders", "orders"));
        assert_eq!((e.millis, e.plan.as_str(), e.collscan), (1450.0, "COLLSCAN", true));
        assert_eq!((e.docs_examined, e.returned, e.app_name.as_str(), e.time), (Some(250_000.0), Some(3.0), "api", 1_792_143_371_000.0));
        assert_eq!(e.command, doc(json!({ "find": "orders", "filter": { "status": "paid" }, "sort": { "i": int(1) }, "limit": int(3) })));
        let u = to_query_entry(doc(update()), 2, 0.0, 1);
        assert_eq!((u.name.as_str(), u.kind, u.affected), ("update", QueryKind::Write, Some(5.0)));
        let r = to_query_entry(doc(remove()), 3, 0.0, 1);
        assert_eq!((r.name.as_str(), r.kind, r.affected), ("delete", QueryKind::Write, Some(1.0)));
        let p = to_query_entry(doc(json!({ "op": "command", "ns": "shop.$cmd", "command": { "ping": 1 } })), 4, 7.0, 1);
        assert_eq!((p.name.as_str(), p.kind, p.time), ("ping", QueryKind::Other, 7.0));
    }

    #[test]
    fn grades_durations() {
        assert_eq!([speed_of(5.0), speed_of(100.0), speed_of(999.0), speed_of(1000.0)], [Speed::Fast, Speed::Medium, Speed::Medium, Speed::Slow]);
        assert_eq!(
            [format_millis(0.0), format_millis(340.0), format_millis(1460.0), format_millis(12_345.0)],
            ["0 ms", "340 ms", "1.5 s", "12 s"]
        );
    }

    #[test]
    fn index_hints() {
        assert_eq!(index_hint(&entry(find())), Some(IndexHint::Collscan));
        assert_eq!(index_hint(&entry(update())), Some(IndexHint::Ratio { examined: 5000.0, returned: 5.0 }));
        assert_eq!(index_hint(&entry(agg())), None);
        let mut small = find();
        small["docsExamined"] = int(20);
        assert_eq!(index_hint(&entry(small)), None);
    }

    fn entries() -> Vec<QueryEntry> {
        [find(), agg(), update(), remove()].into_iter().enumerate().map(|(i, r)| to_query_entry(doc(r), i as u64, 0.0, 1)).collect()
    }

    #[test]
    fn summaries() {
        assert_eq!(
            entries().iter().map(query_summary).collect::<Vec<_>>(),
            ["{\"status\":\"paid\"}", "$match → $group", "{\"i\":{\"$lt\":{\"$numberInt\":\"5\"}}}", "{\"_id\":{\"$numberInt\":\"1\"}}"]
        );
    }

    #[test]
    fn filters() {
        let es = entries();
        let all: HashSet<_> = QUERY_KINDS.into_iter().collect();
        let f = |kinds: HashSet<QueryKind>, needs_index, text: &str| QueryFilter { kinds, needs_index, text: text.into() };
        let writes = f([QueryKind::Write].into_iter().collect(), false, "");
        assert_eq!(es.iter().filter(|e| matches_query_filter(e, &writes)).count(), 2);
        let idx = f(all.clone(), true, "");
        assert_eq!(es.iter().filter(|e| matches_query_filter(e, &idx)).map(|e| e.name.as_str()).collect::<Vec<_>>(), ["find", "update"]);
        let txt = f(all, false, "$group");
        assert_eq!(es.iter().filter(|e| matches_query_filter(e, &txt)).map(|e| e.name.as_str()).collect::<Vec<_>>(), ["aggregate"]);
    }

    #[test]
    fn statements() {
        let es = entries();
        assert_eq!(
            query_statement(&es[0]).as_deref(),
            Some("db.getCollection(\"orders\").find({\"status\":\"paid\"}).sort({\"i\":{\"$numberInt\":\"1\"}}).limit(3)")
        );
        assert_eq!(
            query_statement(&es[1]).as_deref(),
            Some("db.getCollection(\"orders\").aggregate([{\"$match\":{\"s\":\"x\"}},{\"$group\":{\"_id\":\"$s\"}}])")
        );
        assert_eq!(
            query_statement(&es[2]).as_deref(),
            Some("db.getCollection(\"orders\").updateMany({\"i\":{\"$lt\":{\"$numberInt\":\"5\"}}}, {\"$set\":{\"s\":\"y\"}})")
        );
        assert_eq!(query_statement(&es[3]).as_deref(), Some("db.getCollection(\"orders\").deleteOne({\"_id\":{\"$numberInt\":\"1\"}})"));
        assert_eq!(query_statement(&entry(json!({ "op": "getmore", "ns": "a.b", "command": { "getMore": 1 } }))), None);
    }
}

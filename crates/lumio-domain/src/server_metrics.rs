//! Server metric sampling for the Overview dashboard: parse `server_metrics` samples, derive
//! per-second rates, keep capped sparkline series, parse slow running ops. Port of `serverMetrics.ts`.
use serde_json::{Map, Value};

use crate::extjson::num_from_ext;
use crate::json_util::{js_round, obj, parse_obj_opt, str_of};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpKind {
    Insert,
    Query,
    Update,
    Delete,
    Getmore,
    Command,
}

impl OpKind {
    pub const ALL: [OpKind; 6] = [OpKind::Insert, OpKind::Query, OpKind::Update, OpKind::Delete, OpKind::Getmore, OpKind::Command];

    pub fn as_str(self) -> &'static str {
        match self {
            OpKind::Insert => "insert",
            OpKind::Query => "query",
            OpKind::Update => "update",
            OpKind::Delete => "delete",
            OpKind::Getmore => "getmore",
            OpKind::Command => "command",
        }
    }
}

/// One value per [`OpKind`], indexed in `OpKind::ALL` order.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct OpCounts(pub [f64; 6]);

impl OpCounts {
    pub fn get(&self, k: OpKind) -> f64 {
        self.0[k as usize]
    }
    pub fn set(&mut self, k: OpKind, v: f64) {
        self.0[k as usize] = v;
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub at: f64,
    pub uptime: f64,
    pub opcounters: OpCounts,
    pub conn_current: f64,
    pub conn_available: f64,
    pub net_in: f64,
    pub net_out: f64,
    pub mem_resident_mb: Option<f64>,
    pub host: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rates {
    pub ops: f64,
    pub by_kind: OpCounts,
    pub net_in_per_sec: f64,
    pub net_out_per_sec: f64,
}

/// A sparkline point; `None` is a gap.
pub type Point = Option<(f64, f64)>;

/// `opid` is a number on mongod and a `"shard:1234"` string on mongos.
#[derive(Debug, Clone, PartialEq)]
pub enum OpId {
    Num(f64),
    Str(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct SlowOp {
    pub opid: OpId,
    pub op: String,
    pub ns: String,
    pub secs: f64,
    pub client: String,
    pub app_name: String,
}

fn num(o: &Map<String, Value>, k: &str) -> Option<f64> {
    o.get(k).and_then(num_from_ext)
}

/// Parse one `server_metrics` ExtJSON text; `None` when unparseable or without `uptime`.
/// Missing counters read as 0.
pub fn parse_sample(text: &str, at: f64) -> Option<Sample> {
    let o = parse_obj_opt(text)?;
    let uptime = num(&o, "uptime")?;
    let oc = obj(o.get("opcounters"));
    let conn = obj(o.get("connections"));
    let net = obj(o.get("network"));
    let mut opcounters = OpCounts::default();
    for k in OpKind::ALL {
        opcounters.set(k, num(oc, k.as_str()).unwrap_or(0.0));
    }
    Some(Sample {
        at,
        uptime,
        opcounters,
        conn_current: num(conn, "current").unwrap_or(0.0),
        conn_available: num(conn, "available").unwrap_or(0.0),
        net_in: num(net, "bytesIn").unwrap_or(0.0),
        net_out: num(net, "bytesOut").unwrap_or(0.0),
        mem_resident_mb: num(obj(o.get("mem")), "resident"),
        host: str_of(o.get("host")),
        version: str_of(o.get("version")),
    })
}

/// Per-second deltas between two samples; `None` (a gap) on restart/reset (uptime dropped or any
/// counter decreased) or `dt <= 0`.
pub fn rates(prev: &Sample, next: &Sample) -> Option<Rates> {
    let dt = (next.at - prev.at) / 1000.0;
    if dt <= 0.0 || next.uptime < prev.uptime || next.net_in < prev.net_in || next.net_out < prev.net_out {
        return None;
    }
    let mut by_kind = OpCounts::default();
    let mut ops = 0.0;
    for k in OpKind::ALL {
        let d = next.opcounters.get(k) - prev.opcounters.get(k);
        if d < 0.0 {
            return None;
        }
        by_kind.set(k, d / dt);
        ops += d / dt;
    }
    Some(Rates {
        ops,
        by_kind,
        net_in_per_sec: (next.net_in - prev.net_in) / dt,
        net_out_per_sec: (next.net_out - prev.net_out) / dt,
    })
}

/// Default sparkline length.
pub const SERIES_CAP: usize = 60;

/// Append keeping the last `cap` points.
pub fn push_point(series: &[Point], p: Point, cap: usize) -> Vec<Point> {
    let mut out = series.to_vec();
    out.push(p);
    if out.len() > cap {
        out.drain(..out.len() - cap);
    }
    out
}

/// Delay before the next poll: a slow server stretches the interval.
pub fn next_delay(interval_ms: f64, last_tick_ms: f64) -> f64 {
    interval_ms.max(js_round(1.5 * last_tick_ms))
}

/// Parse currentOp entry texts; drops unparseable entries, entries without an opid and the app's
/// own ops; longest-running first.
pub fn parse_slow_ops<S: AsRef<str>>(texts: &[S], own_app: &str) -> Vec<SlowOp> {
    let mut ops = Vec::new();
    for t in texts {
        let Some(o) = parse_obj_opt(t.as_ref()) else { continue };
        let opid = match o.get("opid") {
            Some(Value::String(s)) if !s.is_empty() => OpId::Str(s.clone()),
            v => match v.and_then(num_from_ext) {
                Some(n) => OpId::Num(n),
                None => continue,
            },
        };
        let app_name = str_of(o.get("appName")).unwrap_or_default();
        if app_name == own_app {
            continue;
        }
        ops.push(SlowOp {
            opid,
            op: str_of(o.get("op")).unwrap_or_default(),
            ns: str_of(o.get("ns")).unwrap_or_default(),
            secs: num(&o, "secs_running").unwrap_or(0.0),
            client: str_of(o.get("client")).or_else(|| str_of(o.get("client_s"))).unwrap_or_default(),
            app_name,
        });
    }
    ops.sort_by(|a, b| b.secs.partial_cmp(&a.secs).unwrap_or(std::cmp::Ordering::Equal));
    ops
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProfileEntry {
    pub ts: f64,
    pub op: String,
    pub ns: String,
    pub millis: f64,
    pub plan: String,
}

/// One `system.profile` document (canonical ExtJSON) → what the Overview lists; `None` when unreadable.
pub fn parse_profile_entry(text: &str) -> Option<ProfileEntry> {
    let d = parse_obj_opt(text)?;
    let raw_ts = obj(d.get("ts")).get("$date");
    let ts = match raw_ts {
        Some(Value::String(s)) => crate::js_compat::parse_iso_ms(s),
        v => v.and_then(num_from_ext),
    };
    Some(ProfileEntry {
        ts: ts.filter(|t| t.is_finite()).unwrap_or(0.0),
        op: str_of(d.get("op")).unwrap_or_default(),
        ns: str_of(d.get("ns")).unwrap_or_default(),
        millis: num(&d, "millis").unwrap_or(0.0),
        plan: str_of(d.get("planSummary")).unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ops(pairs: &[(OpKind, f64)]) -> OpCounts {
        let mut c = OpCounts::default();
        for (k, v) in pairs {
            c.set(*k, *v);
        }
        c
    }

    fn sample() -> Sample {
        Sample {
            at: 0.0,
            uptime: 500.0,
            opcounters: OpCounts::default(),
            conn_current: 10.0,
            conn_available: 90.0,
            net_in: 0.0,
            net_out: 0.0,
            mem_resident_mb: Some(100.0),
            host: Some("h:27017".into()),
            version: Some("7.0.0".into()),
        }
    }

    #[test]
    fn reads_server_status_subset() {
        let text = json!({
            "host": "db1:27017",
            "version": "7.0.2",
            "uptime": { "$numberDouble": "1234.0" },
            "opcounters": {
                "insert": { "$numberLong": "1" }, "query": { "$numberLong": "2" }, "update": { "$numberLong": "3" },
                "delete": { "$numberLong": "4" }, "getmore": { "$numberLong": "5" }, "command": { "$numberLong": "6" }
            },
            "connections": { "current": { "$numberInt": "38" }, "available": { "$numberInt": "800" } },
            "network": { "bytesIn": { "$numberLong": "1000" }, "bytesOut": { "$numberLong": "2000" } },
            "mem": { "resident": { "$numberInt": "512" } }
        })
        .to_string();
        assert_eq!(
            parse_sample(&text, 42.0),
            Some(Sample {
                at: 42.0,
                uptime: 1234.0,
                opcounters: OpCounts([1.0, 2.0, 3.0, 4.0, 5.0, 6.0]),
                conn_current: 38.0,
                conn_available: 800.0,
                net_in: 1000.0,
                net_out: 2000.0,
                mem_resident_mb: Some(512.0),
                host: Some("db1:27017".into()),
                version: Some("7.0.2".into()),
            })
        );
    }

    #[test]
    fn missing_optional_fields() {
        let s = parse_sample(&json!({ "uptime": 5, "opcounters": {} }).to_string(), 1.0).unwrap();
        assert_eq!(s.mem_resident_mb, None);
        assert_eq!(s.host, None);
        assert_eq!(s.version, None);
        assert_eq!(s.opcounters, OpCounts::default());
    }

    #[test]
    fn invalid_or_no_uptime() {
        assert_eq!(parse_sample("not json", 0.0), None);
        assert_eq!(parse_sample("[1,2]", 0.0), None);
        assert_eq!(parse_sample("{}", 0.0), None);
    }

    #[test]
    fn per_second_deltas() {
        let prev = Sample { at: 1000.0, opcounters: ops(&[(OpKind::Query, 100.0), (OpKind::Insert, 10.0)]), net_out: 100.0, ..sample() };
        let next = Sample {
            at: 3000.0,
            uptime: 502.0,
            opcounters: ops(&[(OpKind::Query, 300.0), (OpKind::Insert, 30.0)]),
            net_in: 4000.0,
            net_out: 300.0,
            ..sample()
        };
        let r = rates(&prev, &next).unwrap();
        assert_eq!(r.by_kind.get(OpKind::Query), 100.0);
        assert_eq!(r.by_kind.get(OpKind::Insert), 10.0);
        assert_eq!(r.ops, 110.0);
        assert_eq!(r.net_in_per_sec, 2000.0);
        assert_eq!(r.net_out_per_sec, 100.0);
    }

    #[test]
    fn rates_none_on_reset() {
        assert_eq!(rates(&Sample { at: 0.0, uptime: 500.0, ..sample() }, &Sample { at: 2000.0, uptime: 3.0, ..sample() }), None);
    }

    #[test]
    fn rates_none_when_counter_decreases() {
        let a = Sample { at: 0.0, opcounters: ops(&[(OpKind::Command, 5.0)]), ..sample() };
        let b = Sample { at: 2000.0, opcounters: ops(&[(OpKind::Command, 4.0)]), ..sample() };
        assert_eq!(rates(&a, &b), None);
        assert_eq!(rates(&Sample { at: 0.0, net_in: 10.0, ..sample() }, &Sample { at: 2000.0, net_in: 5.0, ..sample() }), None);
    }

    #[test]
    fn rates_none_when_dt_not_positive() {
        assert_eq!(rates(&Sample { at: 1000.0, ..sample() }, &Sample { at: 1000.0, ..sample() }), None);
        assert_eq!(rates(&Sample { at: 2000.0, ..sample() }, &Sample { at: 1000.0, ..sample() }), None);
    }

    #[test]
    fn push_point_caps() {
        let mut s: Vec<Point> = vec![];
        for i in 0..61 {
            s = push_point(&s, Some((f64::from(i), f64::from(i))), SERIES_CAP);
        }
        assert_eq!(s.len(), 60);
        assert_eq!(s[0], Some((1.0, 1.0)));
        assert_eq!(s[59], Some((60.0, 60.0)));
    }

    #[test]
    fn push_point_gap_without_mutation() {
        let input: Vec<Point> = vec![Some((1.0, 1.0))];
        let out = push_point(&input, None, SERIES_CAP);
        assert_eq!(out, vec![Some((1.0, 1.0)), None]);
        assert_eq!(input, vec![Some((1.0, 1.0))]);
    }

    #[test]
    fn push_point_custom_cap() {
        assert_eq!(push_point(&[Some((1.0, 1.0)), Some((2.0, 2.0))], Some((3.0, 3.0)), 2), vec![Some((2.0, 2.0)), Some((3.0, 3.0))]);
    }

    #[test]
    fn next_delay_stretches() {
        assert_eq!(next_delay(2000.0, 500.0), 2000.0);
        assert_eq!(next_delay(2000.0, 3000.0), 4500.0);
    }

    #[test]
    fn slow_ops_exclude_own_sorted() {
        let texts = [
            json!({ "opid": 1, "op": "query", "ns": "a.b", "secs_running": { "$numberLong": "5" }, "client": "1.2.3.4:5", "appName": "mongosh" }),
            json!({ "opid": { "$numberInt": "2" }, "op": "update", "ns": "a.c", "secs_running": 30, "client_s": "9.9.9.9:1", "appName": "x" }),
            json!({ "opid": 3, "op": "command", "ns": "a.d", "secs_running": 1, "client": "c", "appName": "Own" }),
            json!({ "opid": { "$numberLong": "4" }, "op": "getmore", "ns": "a.e", "secs_running": 1 }),
        ]
        .map(|v| v.to_string());
        let ops = parse_slow_ops(&texts, "Own");
        assert_eq!(ops.iter().map(|o| o.opid.clone()).collect::<Vec<_>>(), [OpId::Num(2.0), OpId::Num(1.0), OpId::Num(4.0)]);
        assert_eq!(
            ops[0],
            SlowOp { opid: OpId::Num(2.0), op: "update".into(), ns: "a.c".into(), secs: 30.0, client: "9.9.9.9:1".into(), app_name: "x".into() }
        );
        assert_eq!(
            ops[2],
            SlowOp { opid: OpId::Num(4.0), op: "getmore".into(), ns: "a.e".into(), secs: 1.0, client: String::new(), app_name: String::new() }
        );
    }

    #[test]
    fn slow_ops_skip_unparseable_keep_string_opids() {
        assert!(parse_slow_ops(&["nope".to_string(), json!({ "secs_running": 3 }).to_string()], "Own").is_empty());
        let ops = parse_slow_ops(&[json!({ "opid": "shard01:1234", "secs_running": 3 }).to_string()], "Own");
        assert_eq!(ops[0].opid, OpId::Str("shard01:1234".into()));
    }

    #[test]
    fn profile_entry_reads_fields() {
        let t = json!({
            "ts": { "$date": { "$numberLong": "1700000000000" } }, "op": "query", "ns": "shop.orders",
            "millis": { "$numberInt": "812" }, "planSummary": "COLLSCAN"
        })
        .to_string();
        assert_eq!(
            parse_profile_entry(&t),
            Some(ProfileEntry { ts: 1_700_000_000_000.0, op: "query".into(), ns: "shop.orders".into(), millis: 812.0, plan: "COLLSCAN".into() })
        );
        assert_eq!(
            parse_profile_entry(&json!({ "ts": { "$date": "2026-01-01T00:00:00Z" } }).to_string()),
            Some(ProfileEntry { ts: 1_767_225_600_000.0, op: String::new(), ns: String::new(), millis: 0.0, plan: String::new() })
        );
    }

    #[test]
    fn profile_entry_invalid() {
        assert_eq!(parse_profile_entry("nope"), None);
        assert_eq!(parse_profile_entry("[1]"), None);
    }
}

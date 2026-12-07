//! Parse serverStatus/buildInfo/hostInfo into a curated structure for the Host tab, current ops,
//! uptime text. Port of `host.ts`. Parsers return `Err` where the TS code threw (invalid JSON).
use serde_json::{Map, Value};

use crate::extjson::{date_iso_from_ext, num_from_ext};
use crate::json_util::{obj, parse_obj, str_of};

#[derive(Debug, Clone, PartialEq)]
pub struct NetworkInfo {
    pub bytes_in: Option<f64>,
    pub bytes_out: Option<f64>,
    pub num_requests: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HostInfo {
    pub version: Option<String>,
    pub storage_engine: Option<String>,
    pub uptime_seconds: Option<f64>,
    pub local_time_iso: Option<String>,
    pub connections_current: Option<f64>,
    pub connections_available: Option<f64>,
    pub mem_resident_mb: Option<f64>,
    pub mem_virtual_mb: Option<f64>,
    /// In server order.
    pub opcounters: Vec<(String, Option<f64>)>,
    pub network: NetworkInfo,
    pub hostname: Option<String>,
    pub os: Option<String>,
}

fn num(o: &Map<String, Value>, k: &str) -> Option<f64> {
    o.get(k).and_then(num_from_ext)
}

/// Curate serverStatus (+ buildInfo, optional hostInfo). `server_status_json` is `None` when the
/// connection lacks privilege; buildInfo-derived fields still render.
pub fn parse_host_info(
    server_status_json: Option<&str>,
    build_info_json: &str,
    host_info_json: Option<&str>,
) -> Result<HostInfo, serde_json::Error> {
    let ss = server_status_json.filter(|s| !s.is_empty()).map(parse_obj).transpose()?.unwrap_or_default();
    let bi = parse_obj(build_info_json)?;
    let hi = host_info_json.filter(|s| !s.is_empty()).map(parse_obj).transpose()?.unwrap_or_default();
    let conn = obj(ss.get("connections"));
    let mem = obj(ss.get("mem"));
    let net = obj(ss.get("network"));
    let os = obj(hi.get("os"));
    let os_name = str_of(os.get("name")).filter(|s| !s.is_empty());
    let os_ver = str_of(os.get("version")).filter(|s| !s.is_empty());
    let os = (os_name.is_some() || os_ver.is_some()).then(|| {
        crate::js::trim(&format!("{} {}", os_name.unwrap_or_default(), os_ver.unwrap_or_default())).to_string()
    });
    Ok(HostInfo {
        version: str_of(ss.get("version")).or_else(|| str_of(bi.get("version"))),
        storage_engine: str_of(obj(ss.get("storageEngine")).get("name")),
        uptime_seconds: num(&ss, "uptime"),
        local_time_iso: ss.get("localTime").and_then(date_iso_from_ext),
        connections_current: num(conn, "current"),
        connections_available: num(conn, "available"),
        mem_resident_mb: num(mem, "resident"),
        mem_virtual_mb: num(mem, "virtual"),
        opcounters: obj(ss.get("opcounters")).iter().map(|(k, v)| (k.clone(), num_from_ext(v))).collect(),
        network: NetworkInfo { bytes_in: num(net, "bytesIn"), bytes_out: num(net, "bytesOut"), num_requests: num(net, "numRequests") },
        hostname: str_of(obj(hi.get("system")).get("hostname")),
        os,
    })
}

/// The driver's default `app_name` (see `lumio-core` client options) — tells LumioNG's own ops
/// apart from other clients in the Current Operations panel.
pub const OWN_APP_NAME: &str = "LumioNG";

#[derive(Debug, Clone, PartialEq)]
pub struct OpInfo {
    pub opid: f64,
    pub secs_running: Option<f64>,
    pub op: Option<String>,
    pub ns: Option<String>,
    pub client: Option<String>,
    pub desc: Option<String>,
    pub app_name: Option<String>,
}

/// Curate a `currentOp` response into a list sorted by longest-running first. Sharded-cluster
/// opids (`"shard:12345"` strings) are skipped.
pub fn parse_current_ops(json: &str) -> Result<Vec<OpInfo>, serde_json::Error> {
    let d = parse_obj(json)?;
    let mut ops: Vec<OpInfo> = d
        .get("inprog")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|o| {
            Some(OpInfo {
                opid: o.get("opid").and_then(num_from_ext)?,
                secs_running: o.get("secs_running").and_then(num_from_ext),
                op: str_of(o.get("op")),
                ns: str_of(o.get("ns")),
                client: str_of(o.get("client")),
                desc: str_of(o.get("desc")),
                app_name: str_of(o.get("appName")),
            })
        })
        .collect();
    let secs = |o: &OpInfo| o.secs_running.unwrap_or(0.0);
    ops.sort_by(|a, b| secs(b).partial_cmp(&secs(a)).unwrap_or(std::cmp::Ordering::Equal));
    Ok(ops)
}

/// Uptime in seconds as "1d 2h 3m" (drops leading zero units, always shows minutes).
pub fn format_uptime(seconds: Option<f64>) -> String {
    let Some(s) = seconds.filter(|s| !s.is_nan()).map(f64::floor) else {
        return "—".into();
    };
    if s < 0.0 {
        return "—".into();
    }
    let s = s as u64;
    let (d, h, m) = (s / 86_400, s % 86_400 / 3600, s % 3600 / 60);
    let mut parts = Vec::new();
    if d > 0 {
        parts.push(format!("{d}d"));
    }
    if h > 0 || d > 0 {
        parts.push(format!("{h}h"));
    }
    parts.push(format!("{m}m"));
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ss() -> String {
        json!({
            "version": "7.0.5",
            "uptime": { "$numberDouble": "3725.0" },
            "localTime": { "$date": { "$numberLong": "1700000000000" } },
            "connections": { "current": { "$numberInt": "4" }, "available": { "$numberInt": "1000" } },
            "mem": { "resident": { "$numberInt": "120" }, "virtual": { "$numberInt": "1500" } },
            "opcounters": { "insert": { "$numberInt": "10" }, "query": { "$numberInt": "20" } },
            "network": { "bytesIn": { "$numberLong": "999" }, "bytesOut": { "$numberLong": "888" }, "numRequests": { "$numberLong": "7" } },
            "storageEngine": { "name": "wiredTiger" }
        })
        .to_string()
    }
    fn bi() -> String {
        json!({ "version": "7.0.5", "gitVersion": "abc" }).to_string()
    }
    fn hi() -> String {
        json!({ "system": { "hostname": "db-1" }, "os": { "name": "Ubuntu", "version": "22.04" } }).to_string()
    }

    #[test]
    fn extracts_curated_metrics() {
        let h = parse_host_info(Some(&ss()), &bi(), Some(&hi())).unwrap();
        assert_eq!(h.version.as_deref(), Some("7.0.5"));
        assert_eq!(h.storage_engine.as_deref(), Some("wiredTiger"));
        assert_eq!(h.uptime_seconds, Some(3725.0));
        assert_eq!(h.local_time_iso.as_deref(), Some("2023-11-14T22:13:20.000Z"));
        assert_eq!(h.connections_current, Some(4.0));
        assert_eq!(h.mem_resident_mb, Some(120.0));
        assert_eq!(h.opcounters[1], ("query".into(), Some(20.0)));
        assert_eq!(h.network.bytes_in, Some(999.0));
        assert_eq!(h.hostname.as_deref(), Some("db-1"));
        assert_eq!(h.os.as_deref(), Some("Ubuntu 22.04"));
    }

    #[test]
    fn soft_fails_without_host_info() {
        let h = parse_host_info(Some(&ss()), &bi(), None).unwrap();
        assert_eq!(h.hostname, None);
        assert_eq!(h.os, None);
        assert_eq!(h.version.as_deref(), Some("7.0.5"));
    }

    #[test]
    fn falls_back_to_build_info_version() {
        let ss = json!({ "connections": {}, "mem": {}, "network": {} }).to_string();
        let h = parse_host_info(Some(&ss), &json!({ "version": "6.0.1" }).to_string(), None).unwrap();
        assert_eq!(h.version.as_deref(), Some("6.0.1"));
    }

    #[test]
    fn soft_fails_without_server_status() {
        let h = parse_host_info(None, &bi(), None).unwrap();
        assert_eq!(h.version.as_deref(), Some("7.0.5"));
        assert_eq!(h.uptime_seconds, None);
        assert_eq!(h.connections_current, None);
    }

    #[test]
    fn os_from_name_alone() {
        let h = parse_host_info(Some(&ss()), &bi(), Some(&json!({ "os": { "name": "Ubuntu" } }).to_string())).unwrap();
        assert_eq!(h.os.as_deref(), Some("Ubuntu"));
    }

    #[test]
    fn uptime_text() {
        assert_eq!(format_uptime(Some(3725.0)), "1h 2m");
        assert_eq!(format_uptime(Some(90061.0)), "1d 1h 1m");
        assert_eq!(format_uptime(None), "—");
        assert_eq!(format_uptime(Some(-5.0)), "—");
    }

    #[test]
    fn current_ops_sorted() {
        let j = json!({ "inprog": [
            { "opid": { "$numberInt": "1" }, "secs_running": { "$numberInt": "2" }, "op": "query", "ns": "d.c", "client": "1.2.3.4:5", "appName": "mongosh 2.1.1" },
            { "opid": { "$numberInt": "2" }, "secs_running": { "$numberInt": "40" }, "op": "update", "ns": "d.c2", "client": "1.2.3.4:6", "desc": "conn7", "appName": "LumioNG" }
        ] })
        .to_string();
        let ops = parse_current_ops(&j).unwrap();
        assert_eq!(ops.len(), 2);
        assert_eq!(ops[0].opid, 2.0);
        assert_eq!(ops[0].secs_running, Some(40.0));
        assert_eq!(ops[0].desc.as_deref(), Some("conn7"));
        assert_eq!(ops[0].app_name.as_deref(), Some("LumioNG"));
        assert_eq!(ops[1].opid, 1.0);
        assert_eq!(ops[1].op.as_deref(), Some("query"));
        assert_eq!(ops[1].app_name.as_deref(), Some("mongosh 2.1.1"));
    }

    #[test]
    fn current_ops_skip_string_opids_and_missing_inprog() {
        assert!(parse_current_ops(&json!({ "inprog": [{ "opid": "shard01:5", "op": "query" }] }).to_string()).unwrap().is_empty());
        assert!(parse_current_ops("{}").unwrap().is_empty());
    }
}

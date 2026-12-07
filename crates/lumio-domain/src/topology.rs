//! Parse isMaster/replSetGetStatus/listShards/balancerStatus into curated shapes for the Topology
//! sub-tab. Port of `topology.ts`. Parsers return `Err` where the TS code threw (invalid JSON).
use serde_json::Value;

use crate::extjson::{date_iso_from_ext, num_from_ext};
use crate::json_util::{parse_obj, str_of};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopologyKind {
    Standalone,
    ReplicaSet,
    Mongos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReplMember {
    pub name: String,
    pub state_str: String,
    pub health: Option<f64>,
    pub uptime: Option<f64>,
    pub optime_date: Option<String>,
    pub ping_ms: Option<f64>,
    pub is_self: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardInfo {
    pub id: String,
    pub host: String,
    pub draining: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BalancerInfo {
    pub mode: Option<String>,
    pub in_balancer_round: Option<bool>,
}

/// `setName` present ⇒ replica set member; `msg == "isdbgrid"` ⇒ mongos router; else standalone.
pub fn detect_topology_kind(is_master_json: &str) -> Result<TopologyKind, serde_json::Error> {
    let d = parse_obj(is_master_json)?;
    Ok(if d.get("setName").is_some_and(Value::is_string) {
        TopologyKind::ReplicaSet
    } else if d.get("msg").and_then(Value::as_str) == Some("isdbgrid") {
        TopologyKind::Mongos
    } else {
        TopologyKind::Standalone
    })
}

fn array_of(v: Option<&Value>) -> impl Iterator<Item = &Value> {
    v.and_then(Value::as_array).into_iter().flatten()
}

/// Curate a `replSetGetStatus` response into the set name and member rows.
pub fn parse_repl_set_status(json: &str) -> Result<(String, Vec<ReplMember>), serde_json::Error> {
    let d = parse_obj(json)?;
    let members = array_of(d.get("members"))
        .map(|m| ReplMember {
            name: str_of(m.get("name")).unwrap_or_default(),
            state_str: str_of(m.get("stateStr")).unwrap_or_default(),
            health: m.get("health").and_then(num_from_ext),
            uptime: m.get("uptime").and_then(num_from_ext),
            optime_date: m.get("optimeDate").and_then(date_iso_from_ext),
            ping_ms: m.get("pingMs").and_then(num_from_ext),
            is_self: m.get("self") == Some(&Value::Bool(true)),
        })
        .collect();
    Ok((str_of(d.get("set")).unwrap_or_default(), members))
}

/// Curate a `listShards` response into shard rows.
pub fn parse_shard_list(json: &str) -> Result<Vec<ShardInfo>, serde_json::Error> {
    let d = parse_obj(json)?;
    Ok(array_of(d.get("shards"))
        .map(|s| ShardInfo {
            id: str_of(s.get("_id")).unwrap_or_default(),
            host: str_of(s.get("host")).unwrap_or_default(),
            draining: s.get("draining") == Some(&Value::Bool(true)),
        })
        .collect())
}

/// Curate a `balancerStatus` response.
pub fn parse_balancer_status(json: &str) -> Result<BalancerInfo, serde_json::Error> {
    let d = parse_obj(json)?;
    Ok(BalancerInfo { mode: str_of(d.get("mode")), in_balancer_round: d.get("inBalancerRound").and_then(Value::as_bool) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn detects_kinds() {
        assert_eq!(detect_topology_kind(&json!({ "ismaster": true, "maxWireVersion": 21 }).to_string()).unwrap(), TopologyKind::Standalone);
        assert_eq!(detect_topology_kind(&json!({ "setName": "rs0", "ismaster": true }).to_string()).unwrap(), TopologyKind::ReplicaSet);
        assert_eq!(detect_topology_kind(&json!({ "msg": "isdbgrid", "ismaster": true }).to_string()).unwrap(), TopologyKind::Mongos);
    }

    #[test]
    fn repl_set_members() {
        let j = json!({
            "set": "rs0",
            "members": [
                { "name": "host1:27017", "health": { "$numberDouble": "1" }, "stateStr": "PRIMARY", "uptime": { "$numberInt": "500" },
                  "optimeDate": { "$date": { "$numberLong": "1700000000000" } }, "self": true },
                { "name": "host2:27017", "health": { "$numberDouble": "1" }, "stateStr": "SECONDARY", "uptime": { "$numberInt": "480" },
                  "optimeDate": { "$date": { "$numberLong": "1700000000000" } }, "pingMs": { "$numberLong": "2" } }
            ]
        })
        .to_string();
        let (set, members) = parse_repl_set_status(&j).unwrap();
        assert_eq!(set, "rs0");
        assert_eq!(members.len(), 2);
        assert_eq!(
            members[0],
            ReplMember {
                name: "host1:27017".into(),
                state_str: "PRIMARY".into(),
                health: Some(1.0),
                uptime: Some(500.0),
                optime_date: Some("2023-11-14T22:13:20.000Z".into()),
                ping_ms: None,
                is_self: true,
            }
        );
        assert_eq!(members[1].ping_ms, Some(2.0));
        assert!(!members[1].is_self);
    }

    #[test]
    fn repl_set_missing_members() {
        assert!(parse_repl_set_status(&json!({ "set": "rs0" }).to_string()).unwrap().1.is_empty());
    }

    #[test]
    fn shard_list() {
        let j = json!({ "shards": [
            { "_id": "shard0000", "host": "shard0000/h1:27018,h2:27018" },
            { "_id": "shard0001", "host": "shard0001/h3:27018", "draining": true }
        ] })
        .to_string();
        assert_eq!(
            parse_shard_list(&j).unwrap(),
            vec![
                ShardInfo { id: "shard0000".into(), host: "shard0000/h1:27018,h2:27018".into(), draining: false },
                ShardInfo { id: "shard0001".into(), host: "shard0001/h3:27018".into(), draining: true },
            ]
        );
        assert!(parse_shard_list("{}").unwrap().is_empty());
    }

    #[test]
    fn balancer_status() {
        let j = json!({ "mode": "full", "inBalancerRound": false, "numBalancerRounds": { "$numberLong": "12" } }).to_string();
        assert_eq!(parse_balancer_status(&j).unwrap(), BalancerInfo { mode: Some("full".into()), in_balancer_round: Some(false) });
        assert_eq!(parse_balancer_status("{}").unwrap(), BalancerInfo { mode: None, in_balancer_round: None });
    }
}

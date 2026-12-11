//! mongosh compatibility gate: every method listed in `docs/MONGOSH_COMPAT.md` runs through the core's script
//! engine — `lumio_core::script::engine::run`, the function the `run_script` service calls — and
//! its outcome renders through the query tab's `outcome::render`.
//!
//! Without a server (default test run) the client points at a closed port with a 100 ms server
//! selection timeout: methods that need the server end in a driver error, which is still the
//! "same core path" (the shim resolved the method and called the host). The test fails when a
//! listed method is unknown to the shim or breaks before reaching the host (ReferenceError,
//! SyntaxError, "is not supported", "is not a function"). The `#[ignore]`d variant runs the same
//! examples against a real server (`LUMIO_TEST_MONGO_URI`, default `mongodb://localhost:27017`).

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use lumio_core::script::engine::{self, LoadPolicy, ScriptIo};
use lumio_core::script::outcome::ScriptOutcome;
use mongodb::Client;

use super::outcome::{render, Shown};

/// The example call of every listed method: `db.<coll>.find()` → `db.compat_gate.find()`,
/// `<cursor>.sort()` → `db.compat_gate.find().sort()`.
fn examples() -> Vec<String> {
    super::MONGOSH_COMPAT
        .lines()
        .filter_map(|l| l.strip_prefix("| `")?.split_once("` |").map(|(call, _)| call.to_string()))
        .map(|call| call.replace("db.<coll>.", "db.compat_gate.").replace("<cursor>.", "db.compat_gate.find()."))
        .collect()
}

fn run_all(uri: &str, scripts: &[String], read_only: bool) -> Vec<(String, ScriptOutcome)> {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("runtime");
    let client = rt.block_on(Client::with_uri_str(uri)).expect("client");
    scripts
        .iter()
        .map(|s| {
            let (client, handle, script) = (client.clone(), rt.handle().clone(), s.clone());
            // Never PROD, nothing confirmed; the engine blocks on the runtime, so it gets its own thread.
            let io = ScriptIo { load_policy: LoadPolicy { prod: false, confirmed: false }, ..Default::default() };
            let o = rt
                .block_on(rt.spawn_blocking(move || engine::run(client, handle, "lumio_compat_gate".into(), script, 5_000, 100, read_only, Arc::new(AtomicBool::new(false)), None, io)))
                .expect("script thread");
            (s.clone(), o)
        })
        .collect()
}

/// Errors that mean the example never reached the core's host functions.
fn broken(err: &str) -> bool {
    err.contains("is not supported") || err.contains("is not a function") || err.starts_with("ReferenceError") || err.starts_with("SyntaxError")
}

#[test]
fn every_mongosh_compat_example_runs_through_the_core_and_renders() {
    let ex = examples();
    assert!(ex.len() >= 100, "parsed only {} examples from docs/MONGOSH_COMPAT.md", ex.len());
    let results = run_all("mongodb://127.0.0.1:1/?serverSelectionTimeoutMS=100&connectTimeoutMS=100", &ex, false);
    let failures: Vec<String> =
        results.iter().filter_map(|(s, o)| o.error.as_deref().filter(|e| broken(e)).map(|e| format!("{s}: {e}"))).collect();
    assert!(failures.is_empty(), "{} examples broke before the core:\n{}", failures.len(), failures.join("\n"));
    for (s, o) in &results {
        let r = render(o);
        assert_eq!(r.error, o.error, "{s}: the error is shown as is");
    }
    // Pure cursors never touch the server: they render as a paged grid.
    let find = results.iter().find(|(s, _)| s == "db.compat_gate.find()").expect("find example");
    assert_eq!(find.1.error, None);
    assert!(matches!(render(&find.1).shown, Shown::Paged(_)), "{:?}", find.1.result);
    let sorted = results.iter().find(|(s, _)| s == "db.compat_gate.find().sort()").expect("cursor example");
    assert!(matches!(render(&sorted.1).shown, Shown::Paged(_)), "{:?}", sorted.1);
    // Methods answered by the shim itself render as values.
    let name = results.iter().find(|(s, _)| s == "db.compat_gate.getName()").expect("getName example");
    assert_eq!(render(&name.1).shown, Shown::Text("\"compat_gate\"".into()));
}

#[test]
#[ignore = "needs a MongoDB server (LUMIO_TEST_MONGO_URI, default mongodb://localhost:27017)"]
fn every_mongosh_compat_example_runs_against_a_server() {
    let uri = std::env::var("LUMIO_TEST_MONGO_URI").unwrap_or_else(|_| "mongodb://localhost:27017".into());
    // Read-only session (the core refuses writes) and no write / admin example at all: the
    // server may be someone's real deployment.
    const WRITES: &[&str] = &[
        "drop", "create", "insert", "update", "delete", "remove", "rename", "reIndex", "hide", "unhide", "findAndModify",
        "findOneAnd", "replace", "bulkWrite", "kill", "set", "change", "grant", "revoke", "add", "freeze", "initiate",
        "reconfig", "stepDown", "syncFrom", "enable", "disable", "move", "shard", "split", "start", "stop",
    ];
    let reads: Vec<String> = examples()
        .into_iter()
        .filter(|e| {
            let method = e.trim_end_matches("()").rsplit('.').next().unwrap_or_default();
            !WRITES.iter().any(|w| method.starts_with(w))
        })
        .collect();
    let results = run_all(&uri, &reads, true);
    let failures: Vec<String> =
        results.iter().filter_map(|(s, o)| o.error.as_deref().filter(|e| broken(e)).map(|e| format!("{s}: {e}"))).collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    for (_, o) in &results {
        let _ = render(o);
    }
}

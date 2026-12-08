use mongodb::Client;
#[tokio::test]
async fn mcp_tools_read_through_the_non_decrypting_client() {
    let lazy = |db: &str| Client::with_uri_str(format!("mongodb://127.0.0.1:1/{db}"));
    let state = AppState::default();
    state.insert_session("s".into(), crate::state::Session::new(lazy("decrypting").await.unwrap(), false, String::new(), String::new())).await;
    state.sessions.lock().await.get_mut("s").unwrap().raw_client = Some(lazy("raw").await.unwrap());
    let c = tool_client(&state, "s").await.unwrap();
    assert_eq!(c.default_database().unwrap().name(), "raw", "MCP must not see plaintext of encrypted fields");
    // A session without encryption keeps using its own client.
    state.insert_session("p".into(), crate::state::Session::new(lazy("main").await.unwrap(), false, String::new(), String::new())).await;
    assert_eq!(tool_client(&state, "p").await.unwrap().default_database().unwrap().name(), "main");
}

use super::*;

fn s(id: &str, label: &str) -> ExposedSession {
    ExposedSession { id: id.into(), label: label.into(), environment: String::new(), read_only: false, access: "write".into() }
}

#[test]
fn write_tools_listed_only_when_allowed() {
    let names = |w| tool_list(w).iter().map(|t| t["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert!(!names(false).iter().any(|n| is_write_tool(n)));
    assert!(WRITE_TOOLS.iter().all(|w| names(true).iter().any(|n| n == w)));
    assert!(tool_list(false).iter().all(|t| t["annotations"]["readOnlyHint"] == true));
}

#[test]
fn resolves_by_id_label_or_single() {
    let one = [s("a", "Local")];
    assert_eq!(resolve_session(&one, &json!({})).unwrap().id, "a");
    let two = [s("a", "Local"), s("b", "Staging")];
    assert_eq!(resolve_session(&two, &json!({ "connection": "staging" })).unwrap().id, "b");
    assert_eq!(resolve_session(&two, &json!({ "connection": "a" })).unwrap().id, "a");
    assert!(resolve_session(&two, &json!({})).unwrap_err().contains("Local, Staging"));
    assert!(resolve_session(&two, &json!({ "connection": "x" })).is_err());
    assert!(resolve_session(&[], &json!({})).is_err());
}

#[test]
fn write_tool_refused_when_access_is_read() {
    let state = AppState::default();
    let ctx = ToolCtx { state: &state, sessions: &[], allow_writes: true, redact: &[], audit_reads: false };
    let mut sess = s("a", "A");
    let m = meta("dev", false);
    assert!(writes_refused(&ctx, &sess, Some(&m)).is_none());
    sess.access = "read".into();
    let why = writes_refused(&ctx, &sess, Some(&m)).unwrap();
    assert!(why.contains("MCP access"), "{why}");
    // a session JSON without the field (older frontend) deserializes as read-only access
    let parsed: ExposedSession = serde_json::from_value(json!({ "id": "x", "label": "X" })).unwrap();
    assert_eq!(parsed.access, "read");
    assert!(writes_refused(&ctx, &parsed, Some(&m)).is_some());
}

#[tokio::test]
async fn write_tool_call_on_read_access_is_refused_and_audited() {
    let dir = std::env::temp_dir().join(format!("lumiong_mcp_access_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let state = AppState::default();
    state.audit.set_dir(dir.clone());
    state.audit.set_scope(crate::audit::AuditScope::All);
    state.insert_session("r1".into(), crate::state::Session::new(mongodb::Client::with_uri_str("mongodb://localhost:1").await.unwrap(), false, "Dev".into(), "dev".into())).await;
    let mut sess = s("r1", "Dev");
    sess.access = "read".into();
    let sessions = [sess];
    let ctx = ToolCtx { state: &state, sessions: &sessions, allow_writes: true, redact: &[], audit_reads: false };
    let err = call_tool(&ctx, "delete_documents", &json!({ "database": "d", "collection": "c", "filter": { "a": 1 } })).await.unwrap_err();
    assert!(err.contains("MCP access"));
    assert_eq!(state.audit.query(0, i64::MAX, None).unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn explain_tool_is_read_only() {
    for allow in [false, true] {
        let list = tool_list(allow);
        let t = list.iter().find(|t| t["name"] == "explain").expect("explain is listed");
        assert_eq!(t["annotations"]["readOnlyHint"], true);
        assert_eq!(t["annotations"]["destructiveHint"], false);
    }
    assert!(!is_write_tool("explain"));
}

#[test]
fn plan_summary_keeps_stages_and_indexes_only() {
    let reply = doc! {
        "queryPlanner": {
            "namespace": "shop.orders",
            "indexFilterSet": false,
            "winningPlan": {
                "stage": "FETCH",
                "filter": { "status": { "$eq": "paid" } },
                "inputStage": { "stage": "IXSCAN", "keyPattern": { "status": 1 }, "indexName": "status_1", "direction": "forward", "indexBounds": { "status": ["[\"paid\", \"paid\"]"] } },
            },
            "rejectedPlans": [ {}, {} ],
        },
        "serverInfo": { "host": "secret-host" },
    };
    let v = plan_summary(&reply);
    assert_eq!(v["namespace"], "shop.orders");
    assert_eq!(v["rejectedPlans"], 2);
    assert_eq!(v["winningPlan"]["stage"], "FETCH");
    assert_eq!(v["winningPlan"]["inputStage"]["indexName"], "status_1");
    assert!(v["winningPlan"].get("filter").is_none());
    assert!(v["winningPlan"]["inputStage"].get("indexBounds").is_none());
    assert!(!v.to_string().contains("secret-host"));
    // aggregation replies nest the planner under the first $cursor stage
    let agg = doc! { "stages": [ { "$cursor": { "queryPlanner": { "namespace": "a.b", "winningPlan": { "stage": "COLLSCAN", "direction": "forward" } } } } ] };
    assert_eq!(plan_summary(&agg)["winningPlan"]["stage"], "COLLSCAN");
    assert!(plan_summary(&doc! {}).get("note").is_some());
}

#[tokio::test]
async fn queries_on_redacted_fields_are_refused() {
    let state = AppState::default();
    state.insert_session("a".into(), crate::state::Session::new(mongodb::Client::with_uri_str("mongodb://localhost:1").await.unwrap(), false, "".into(), "".into())).await;
    let sessions = [s("a", "A")];
    let redact = vec!["password".to_string()];
    let ctx = ToolCtx { state: &state, sessions: &sessions, allow_writes: false, redact: &redact, audit_reads: false };
    for tool in ["find", "count_documents", "explain"] {
        let err = call_tool(&ctx, tool, &json!({ "database": "d", "collection": "c", "filter": { "password": { "$regex": "^a" } } })).await.unwrap_err();
        assert!(err.contains("redacted field"), "{tool}: {err}");
    }
    let err = call_tool(&ctx, "find", &json!({ "database": "d", "collection": "c", "sort": { "password": 1 } })).await.unwrap_err();
    assert!(err.contains("redacted field"));
}

#[tokio::test]
async fn read_calls_are_audited_only_when_enabled() {
    let dir = std::env::temp_dir().join(format!("lumiong_mcp_reads_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let state = AppState::default();
    state.audit.set_dir(dir.clone());
    state.audit.set_scope(crate::audit::AuditScope::All);
    state.insert_session("a".into(), crate::state::Session::new(mongodb::Client::with_uri_str("mongodb://localhost:1").await.unwrap(), false, "A".into(), "dev".into())).await;
    let sessions = [s("a", "A")];
    let redact = vec!["password".to_string()];
    let args = json!({ "database": "d", "collection": "c", "filter": { "password": 1 } });
    let off = ToolCtx { state: &state, sessions: &sessions, allow_writes: false, redact: &redact, audit_reads: false };
    let _ = call_tool(&off, "find", &args).await;
    assert!(state.audit.query(0, i64::MAX, None).unwrap().is_empty());
    let on = ToolCtx { state: &state, sessions: &sessions, allow_writes: false, redact: &redact, audit_reads: true };
    let _ = call_tool(&on, "find", &args).await;
    let lines = state.audit.query(0, i64::MAX, None).unwrap();
    assert_eq!(lines.len(), 1);
    assert_eq!((lines[0].source.as_str(), lines[0].op.as_str()), ("mcp", "find"));
    let _ = std::fs::remove_dir_all(&dir);
}

fn meta(environment: &str, read_only: bool) -> SessionMeta {
    SessionMeta { label: "A".into(), environment: environment.into(), read_only }
}

#[test]
fn writes_refused_for_disabled_read_only_and_prod() {
    let state = AppState::default();
    let sess = s("a", "A");
    let off = ToolCtx { state: &state, sessions: &[], allow_writes: false, redact: &[], audit_reads: false };
    assert!(writes_refused(&off, &sess, Some(&meta("dev", false))).is_some());
    let on = ToolCtx { state: &state, sessions: &[], allow_writes: true, redact: &[], audit_reads: false };
    assert!(writes_refused(&on, &sess, Some(&meta("dev", false))).is_none());
    assert!(writes_refused(&on, &sess, Some(&meta("dev", true))).unwrap().contains("read-only"));
    assert!(writes_refused(&on, &sess, Some(&meta("prod", false))).unwrap().contains("production"));
}

#[test]
fn writes_are_refused_without_rust_side_session_state() {
    let state = AppState::default();
    let on = ToolCtx { state: &state, sessions: &[], allow_writes: true, redact: &[], audit_reads: false };
    // the frontend list claims dev / writable, but Rust holds no record of the session
    assert!(writes_refused(&on, &s("a", "A"), None).unwrap().contains("no live session state"));
}

#[tokio::test]
async fn environment_comes_from_rust_not_the_frontend_list() {
    let dir = std::env::temp_dir().join(format!("lumiong_mcp_trust_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let state = AppState::default();
    state.audit.set_dir(dir.clone());
    // Rust knows this connection is production and read-only...
    state.insert_session("t1".into(), crate::state::Session::new(mongodb::Client::with_uri_str("mongodb://localhost:1").await.unwrap(), true, "Real".into(), "prod".into())).await;
    // ...but the frontend list says dev, writable, write access.
    let sessions = [s("t1", "Spoofed")];
    let ctx = ToolCtx { state: &state, sessions: &sessions, allow_writes: true, redact: &[], audit_reads: false };
    let err = call_tool(&ctx, "delete_documents", &json!({ "database": "d", "collection": "c", "filter": { "a": 1 } })).await.unwrap_err();
    assert!(err.contains("read-only") || err.contains("production"), "{err}");
    let lines = state.audit.query(0, i64::MAX, None).unwrap();
    assert_eq!(lines.len(), 1);
    assert_eq!((lines[0].session_label.as_str(), lines[0].environment.as_str()), ("Real", "prod"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn aggregate_pipelines_cannot_reach_redacted_fields_and_out_is_audited_at_its_destination() {
    let dir = std::env::temp_dir().join(format!("lumiong_mcp_agg_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let state = AppState::default();
    state.audit.set_dir(dir.clone());
    state.audit.set_scope(crate::audit::AuditScope::All);
    state.insert_session("g1".into(), crate::state::Session::new(mongodb::Client::with_uri_str("mongodb://localhost:1").await.unwrap(), false, "G".into(), "dev".into())).await;
    let sessions = [s("g1", "G")];
    let redact = vec!["*password*".to_string()];
    let ctx = ToolCtx { state: &state, sessions: &sessions, allow_writes: false, redact: &redact, audit_reads: false };
    for pipeline in [json!([{ "$match": { "userPassword": { "$regex": "^a" } } }]), json!([{ "$group": { "_id": "$password" } }])] {
        let err = call_tool(&ctx, "aggregate", &json!({ "database": "d", "collection": "c", "pipeline": pipeline })).await.unwrap_err();
        assert!(err.contains("redacted field"), "{err}");
    }
    // writes disabled: an $out pipeline is refused, and the attempt is audited against the destination
    let err = call_tool(&ctx, "aggregate", &json!({ "database": "d", "collection": "c", "pipeline": [{ "$out": { "db": "backup", "coll": "copy" } }] })).await.unwrap_err();
    assert!(err.contains("refused"));
    let lines = state.audit.query(0, i64::MAX, None).unwrap();
    assert_eq!(lines.len(), 1);
    assert_eq!((lines[0].op.as_str(), lines[0].ns.as_str()), ("aggregate:$out", "backup.copy"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn args_accept_objects_or_json_strings_with_extjson() {
    let args = json!({ "filter": "{\"_id\": {\"$oid\": \"65a1b2c3d4e5f60718293a4b\"}}", "sort": { "n": -1 } });
    let f = doc_arg(&args, "filter").unwrap().unwrap();
    assert!(matches!(f.get("_id"), Some(Bson::ObjectId(_))));
    assert_eq!(doc_arg(&args, "sort").unwrap().unwrap(), doc! { "n": -1 });
    assert!(doc_arg(&json!({ "filter": [1] }), "filter").is_err());
    assert_eq!(doc_arg(&json!({}), "filter").unwrap(), None);
}

#[test]
fn limits_are_clamped() {
    assert_eq!(int_arg(&json!({ "limit": 5000 }), "limit", 20, 1, 100).unwrap(), 100);
    assert_eq!(int_arg(&json!({ "limit": 0 }), "limit", 20, 1, 100).unwrap(), 1);
    assert_eq!(int_arg(&json!({}), "limit", 20, 1, 100).unwrap(), 20);
    assert!(int_arg(&json!({ "limit": "x" }), "limit", 20, 1, 100).is_err());
}

#[test]
fn detects_writing_pipelines() {
    assert!(pipeline_writes(&[doc! { "$match": {} }, doc! { "$out": "x" }]));
    assert!(pipeline_writes(&[doc! { "$merge": { "into": "x" } }]));
    assert!(!pipeline_writes(&[doc! { "$match": {} }]));
}

#[test]
fn write_filters_must_be_non_empty() {
    assert!(non_empty_filter(&json!({ "filter": {} })).is_err());
    assert!(non_empty_filter(&json!({})).is_err());
    assert!(non_empty_filter(&json!({ "filter": { "a": 1 } })).is_ok());
}

#[test]
fn schema_summary_counts_types_and_presence() {
    let docs = vec![
        doc! { "a": 1, "b": { "c": "x" }, "tags": [{ "k": 1 }, { "k": 2 }] },
        doc! { "a": "s" },
    ];
    let v = schema_summary(&docs);
    assert_eq!(v["sampled"], 2);
    let field = |p: &str| v["fields"].as_array().unwrap().iter().find(|f| f["path"] == p).cloned().unwrap();
    assert_eq!(field("a")["types"], json!({ "int": 1, "string": 1 }));
    assert_eq!(field("a")["presence"], 1.0);
    assert_eq!(field("b.c")["presence"], 0.5);
    // two array elements carry `k`, but it is one document's worth of presence
    assert_eq!(field("tags.k")["types"], json!({ "int": 2 }));
    assert_eq!(field("tags.k")["presence"], 0.5);
}

#[test]
fn render_truncates_large_output() {
    let big = Value::String("x".repeat(MAX_OUTPUT * 2));
    let out = render(&big);
    assert!(out.len() < MAX_OUTPUT + 200);
    assert!(out.contains("output truncated"));
}

#[test]
fn relaxed_output_keeps_numbers_plain() {
    let v = relaxed(vec![doc! { "n": 5_i32, "d": 1.5 }]);
    assert_eq!(v, json!([{ "n": 5, "d": 1.5 }]));
}

#[tokio::test]
async fn list_connections_needs_no_client_and_unknown_write_tools_are_refused() {
    let state = AppState::default();
    let sessions = [s("a", "Local")];
    let ctx = ToolCtx { state: &state, sessions: &sessions, allow_writes: false, redact: &[], audit_reads: false };
    let out = call_tool(&ctx, "list_connections", &json!({})).await.unwrap();
    assert!(out.contains("\"Local\""));
    assert!(call_tool(&ctx, "delete_documents", &json!({})).await.unwrap_err().contains("writes are disabled"));
    // a known session id that has no live client is reported, not panicked on
    assert!(call_tool(&ctx, "list_databases", &json!({})).await.is_err());
}

#[tokio::test]
async fn refused_mcp_write_is_audited_once_with_redacted_filter() {
    let dir = std::env::temp_dir().join(format!("lumiong_mcp_audit_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let state = AppState::default();
    state.audit.set_dir(dir.clone());
    // A lazily-connecting client: the refusal happens before any network I/O.
    state.insert_session("p1".into(), crate::state::Session::new(mongodb::Client::with_uri_str("mongodb://localhost:1").await.unwrap(), false, "Shop".into(), "prod".into())).await;
    let mut sess = s("p1", "Shop");
    sess.environment = "prod".into();
    let sessions = [sess];
    let ctx = ToolCtx { state: &state, sessions: &sessions, allow_writes: true, redact: &[], audit_reads: false };
    let args = json!({ "database": "shop", "collection": "orders", "filter": { "email": "a@b.c" }, "update": { "$set": { "x": 1 } } });
    let err = call_tool(&ctx, "update_documents", &args).await.unwrap_err();
    assert!(err.contains("production"));
    // reads are not audited by default
    let _ = call_tool(&ctx, "list_databases", &json!({})).await;
    let lines = state.audit.query(0, i64::MAX, None).unwrap();
    assert_eq!(lines.len(), 1);
    let e = &lines[0];
    assert_eq!((e.source.as_str(), e.op.as_str(), e.ns.as_str(), e.environment.as_str()), ("mcp", "update_documents", "shop.orders", "prod"));
    assert!(!e.ok);
    assert_eq!(e.filter_redacted.as_ref().unwrap()["email"], "<str:5>");
    let _ = std::fs::remove_dir_all(&dir);
}

/// End-to-end against a real server: `LUMIO_TEST_MONGO_URI=mongodb://localhost cargo test -- --ignored`.
#[tokio::test]
#[ignore]
async fn tools_against_a_live_server() {
    let uri = std::env::var("LUMIO_TEST_MONGO_URI").unwrap_or_else(|_| "mongodb://localhost:27017".into());
    let state = AppState::default();
    state.insert_session("s1".into(), crate::state::Session::new(mongodb::Client::with_uri_str(&uri).await.unwrap(), false, "".into(), "".into())).await;
    let sessions = [s("s1", "Local")];
    let db = "lumio_mcp_test";
    let ns = |extra: Value| {
        let mut v = json!({ "database": db, "collection": "people" });
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        v
    };
    let read = ToolCtx { state: &state, sessions: &sessions, allow_writes: false, redact: &[], audit_reads: false };
    let write = ToolCtx { state: &state, sessions: &sessions, allow_writes: true, redact: &[], audit_reads: false };
    let _ = state.client("s1").await.unwrap().database(db).drop().await;

    let docs = json!([{ "name": "Ann", "age": 31, "tags": ["a"] }, { "name": "Bo", "age": 25 }, { "name": "Cy", "age": 40, "born": { "$date": "1985-01-02T00:00:00Z" } }]);
    assert!(call_tool(&read, "insert_documents", &ns(json!({ "documents": docs }))).await.is_err());
    assert!(call_tool(&write, "insert_documents", &ns(json!({ "documents": docs }))).await.unwrap().contains("\"insertedCount\": 3"));

    let dbs = call_tool(&read, "list_databases", &json!({})).await.unwrap();
    assert!(dbs.contains(db));
    assert!(call_tool(&read, "list_collections", &json!({ "database": db })).await.unwrap().contains("people"));

    let found: Value = serde_json::from_str(&call_tool(&read, "find", &ns(json!({ "filter": { "age": { "$gt": 30 } }, "sort": { "age": 1 }, "projection": { "_id": 0, "name": 1 } }))).await.unwrap()).unwrap();
    assert_eq!(found, json!([{ "name": "Ann" }, { "name": "Cy" }]));

    let agg: Value = serde_json::from_str(&call_tool(&read, "aggregate", &ns(json!({ "pipeline": [{ "$group": { "_id": null, "n": { "$sum": 1 } } }] }))).await.unwrap()).unwrap();
    assert_eq!(agg[0]["n"], 3);
    assert!(call_tool(&read, "aggregate", &ns(json!({ "pipeline": [{ "$out": "copy" }] }))).await.unwrap_err().contains("refused"));

    assert!(call_tool(&read, "count_documents", &ns(json!({ "filter": { "age": { "$lt": 30 } } }))).await.unwrap().contains("\"count\": 1"));
    let schema: Value = serde_json::from_str(&call_tool(&read, "collection_schema", &ns(json!({})) ).await.unwrap()).unwrap();
    assert_eq!(schema["sampled"], 3);
    assert!(schema["fields"].as_array().unwrap().iter().any(|f| f["path"] == "born" && f["types"]["date"] == 1));
    assert!(call_tool(&read, "list_indexes", &ns(json!({}))).await.unwrap().contains("_id_"));

    assert!(call_tool(&write, "update_documents", &ns(json!({ "filter": {}, "update": { "$set": { "x": 1 } } }))).await.is_err());
    assert!(call_tool(&write, "update_documents", &ns(json!({ "filter": { "name": "Bo" }, "update": { "$set": { "age": 26 } } }))).await.unwrap().contains("\"modifiedCount\": 1"));
    assert!(call_tool(&write, "delete_documents", &ns(json!({ "filter": { "age": { "$gte": 26 } }, "many": true }))).await.unwrap().contains("\"deletedCount\": 3"));

    let _ = state.client("s1").await.unwrap().database(db).drop().await;
}

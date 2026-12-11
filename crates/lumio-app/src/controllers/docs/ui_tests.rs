//! Headless behaviour tests of the document / admin screens (pattern of `src/ui_tests.rs`): the window runs
//! on Slint's testing backend in this test's own thread; no event loop, so async completions never
//! arrive — the tests drive the synchronous paths (editing, validation, confirmation levels).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery};
use lumio_core::{Core, Paths, Sink};
use lumio_domain::confirm_policy::{DestructiveOp, DestructiveTarget};
use serde_json::json;
use slint::{ComponentHandle, Model};

use super::bulk::BulkMode;
use super::gate::{CountKind, Request};
use super::Docs;
use crate::controllers::nav::DocMode;
use crate::bridge::Bridge;
use crate::controllers::nav_ctl::{Nav, NavLinks};
use crate::controllers::query::QueryTabs;
use crate::controllers::server::ServerTabs;
use crate::controllers::{collection_tabs::CollectionTabs, sessions::Sessions, toasts};
use crate::{AppWindow, BulkUi, DocFormUi, DocsUi, GateUi, NavUi};

pub(crate) struct Harness {
    pub ui: AppWindow,
    pub docs: Arc<Docs>,
    pub nav: Arc<Nav>,
    pub sessions: Arc<Sessions>,
    pub tabs: Arc<CollectionTabs>,
    root: std::path::PathBuf,
    _rt: tokio::runtime::Runtime,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

pub(crate) fn harness(name: &str) -> Harness {
    i_slint_backend_testing::init_no_event_loop();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let root = std::env::temp_dir().join(format!("lumio-docs-ui-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let core = Core::new(Paths::rooted_at(&root), Sink::new(|_| {}));
    let prefs = crate::prefs::Prefs::load(&rt, &core);
    let ui = AppWindow::new().unwrap();
    ui.window().set_size(slint::LogicalSize::new(1280.0, 800.0));
    ui.show().unwrap();
    toasts::init(&ui);
    let b = Bridge::new(rt.handle().clone(), core, ui.as_weak());
    let tabs = CollectionTabs::new(b.clone(), prefs.clone());
    tabs.wire(&ui);
    let sessions = Sessions::new(b.clone(), tabs.clone());
    sessions.wire(&ui);
    tabs.set_session_lookup(&sessions);
    let docs = Docs::new(b.clone(), sessions.clone());
    docs.wire(&ui);
    let server = ServerTabs::new(b.clone(), sessions.clone(), prefs.clone());
    server.wire(&ui);
    tabs.set_links(docs.clone(), server.clone());
    let query = QueryTabs::new(b.clone(), sessions.clone(), prefs);
    query.wire(&ui);
    query.set_links(docs.clone(), tabs.clone());
    let nav = Nav::new(b, sessions.clone());
    nav.set_links(NavLinks { tabs: tabs.clone(), query, server, docs: docs.clone() });
    nav.wire(&ui);
    Harness { ui, docs, nav, sessions, tabs, root, _rt: rt }
}

pub(crate) fn find(ui: &AppWindow, label: &str, role: AccessibleRole) -> ElementHandle {
    ElementQuery::from_root(ui)
        .match_descendants()
        .match_accessible_label(label)
        .match_accessible_role(role)
        .find_first()
        .unwrap_or_else(|| {
            let found: Vec<_> = ElementHandle::find_by_accessible_label(ui, label).map(|e| (e.accessible_role(), e.type_name())).collect();
            panic!("no {role:?} labelled `{label}`; with that label: {found:?}")
        })
}

/// A connected saved session `n` with this tree (no server); its id.
fn connected(h: &Harness, n: u32, dbs: &[(&str, &[&str])]) -> String {
    let req = crate::conn_form::ConnectRequest {
        conn_id: Some(n),
        label: format!("S{n}"),
        uri: "mongodb://localhost:1".into(),
        read_only: false,
        ssh: None,
        environment: String::new(),
        color: String::new(),
        mcp_access: String::new(),
        proxy: None,
    };
    h.sessions.focus_or_open(req, |_, _| {});
    let sid = lumio_domain::session::saved_session_id(n);
    h.sessions.set_test_tree(&sid, dbs);
    h.nav.session_connected(&sid);
    sid
}

/// What `Nav` would show: the admin / database pane (set by hand).
fn show_pane(ui: &AppWindow, page: &str, view: &str) {
    let n = ui.global::<NavUi>();
    n.set_on_destination(true);
    n.set_page(page.into());
    n.set_collection_view(view.into());
}

fn row_index(ui: &AppWindow, key: &str) -> usize {
    ui.global::<DocFormUi>().get_rows().iter().position(|r| r.kind == 0 && r.key == key).unwrap_or_else(|| panic!("no row {key}"))
}

#[test]
fn suggestions_admin_and_undo_note_headless() {
    use crate::{AdminUi, SuggestItem, SuggestUtil};
    use slint::{ModelRc, VecModel};
    let h = harness("parity");
    let (ui, docs) = (&h.ui, &h.docs);

    // SuggestInput's filter: case-insensitive label prefix.
    let item = |l: &str| SuggestItem { label: l.into(), detail: "".into() };
    let all = ModelRc::new(VecModel::from(vec![item("orders"), item("Owners"), item("users")]));
    assert_eq!(ui.global::<SuggestUtil>().invoke_filter(all.clone(), "o".into()).row_count(), 2);
    assert_eq!(ui.global::<SuggestUtil>().invoke_filter(all, "".into()).row_count(), 3);

    // Root "add field" suggestions: sampled names the document does not have yet.
    let sid = connected(&h, 30, &[("shop", &["orders"])]);
    crate::bridge::lock(&docs.field_cache).insert((sid.clone(), "shop".into(), "orders".into()), vec!["name".into(), "qty".into(), "tags".into()]);
    h.nav.open_document(Some(&sid), "shop", "orders", DocMode::Edit, Some(json!({ "_id": 1, "name": "a" }).as_object().unwrap().clone()));
    let f = ui.global::<DocFormUi>();
    let names: Vec<String> = f.get_field_suggestions().iter().map(|s| s.label.to_string()).collect();
    assert_eq!(names, ["qty", "tags"]);
    find(ui, "field name…", AccessibleRole::Combobox);
    let last = f.get_rows().row_count() - 1;
    assert_eq!(f.invoke_add(last as i32, "qty".into(), 0).key, "");
    assert_eq!(f.get_field_suggestions().row_count(), 1, "an added field is no longer offered");
    assert!(!f.get_csfle_warning(), "no encrypting session");
    assert!(f.get_rows().iter().all(|r| !r.encryptable && !r.encrypted));

    // An undo that rewrote this very document shows the note.
    docs.note_undo(&sid, "shop", "other", &["1".into()]);
    assert!(!f.get_changed_note());
    docs.note_undo(&sid, "shop", "orders", &["1".into()]);
    assert!(f.get_changed_note());
    f.invoke_cancel();

    // Admin: the Search indexes tab only on Atlas (remembered per session).
    let a = ui.global::<AdminUi>();
    show_pane(ui, "collection", "indexes");
    let indexes = |s: &str| Some((s.to_string(), "shop".to_string(), "orders".to_string(), "indexes"));
    *crate::bridge::lock(&docs.want_admin_tab) = Some("search".into());
    docs.show_admin(indexes("s1"));
    assert!(!a.get_atlas());
    assert_eq!(a.get_tab(), "indexes", "not Atlas (yet): back to the indexes");
    crate::bridge::lock(&docs.atlas).insert("s2".into(), true);
    *crate::bridge::lock(&docs.want_admin_tab) = Some("search".into());
    docs.show_admin(indexes("s2"));
    assert!(a.get_atlas());
    assert_eq!(a.get_tab(), "search");
    find(ui, "Search indexes", AccessibleRole::Tab);
    // The same view shown again keeps its state; another view is a fresh pane (0.6.0 remount).
    docs.show_admin(indexes("s2"));
    assert_eq!(a.get_tab(), "search");
    docs.show_admin(Some(("s2".into(), "shop".into(), "orders".into(), "schema")));
    assert_eq!(a.get_tab(), "schema");
    docs.show_admin(indexes("s2"));
    assert_eq!(a.get_tab(), "indexes");
    docs.show_admin(None);
    assert!(crate::bridge::lock(&docs.admin).is_none(), "dropped when not on screen");
    // The export wizard starts from the remembered format (no prefs store here: JSON).
    assert_eq!(super::export::saved_format(Some("csv")), "csv");
    assert_eq!(super::export::saved_format(Some("xml")), "json");
}

#[test]
fn document_form_bulk_and_gate_headless() {
    let h = harness("form");
    let (ui, docs) = (&h.ui, &h.docs);
    let f = ui.global::<DocFormUi>();

    // ---- edit: typed leaves keep their type, invalid text blocks Save ------------------------
    let doc = json!({
        "_id": {"$oid": "507f1f77bcf86cd799439011"},
        "n": {"$numberInt": "1"},
        "when": {"$date": {"$numberLong": "0"}},
        "ok": true,
        "tags": ["a", "b"]
    });
    let sid = connected(&h, 31, &[("shop", &["orders"])]);
    let nv = ui.global::<NavUi>();
    h.nav.open_document(Some(&sid), "shop", "orders", DocMode::Edit, Some(doc.as_object().unwrap().clone()));
    assert_eq!(nv.get_work_kind(), "document", "a work tab, not a window-level screen");
    assert_eq!(ui.global::<DocsUi>().get_screen(), "");
    assert!(!f.get_insert_mode());
    assert_eq!(f.get_ns(), "shop.orders");
    assert_eq!(f.get_field_count(), 5);
    let id = f.get_rows().row_data(row_index(ui, "_id")).unwrap();
    assert!(id.locked && !id.removable && id.input == 0, "_id is read-only");

    let n = find(ui, "n", AccessibleRole::TextInput);
    n.set_accessible_value("1.5");
    let r = f.get_rows().row_data(row_index(ui, "n")).unwrap();
    assert_eq!(r.error.key, "err_number_int32");
    assert!(!f.get_tree_valid());
    assert!(find(ui, "Save", AccessibleRole::Button).accessible_enabled() == Some(false), "Save is disabled while a field is invalid");
    n.set_accessible_value("7");
    assert!(f.get_tree_valid());
    assert_eq!(f.get_changes().row_count(), 1, "one change against the opened document");

    // Add a field through the adder row (root adder = last row).
    let last = f.get_rows().row_count() - 1;
    let err = f.invoke_add(last as i32, "n".into(), 0);
    assert_eq!(err.key, "err_field_name_duplicate");
    let err = f.invoke_add(last as i32, "note".into(), 0);
    assert_eq!(err.key, "");
    assert_eq!(f.get_field_count(), 6);
    row_index(ui, "note");

    // Expand the array, remove an element.
    f.invoke_toggle(row_index(ui, "tags") as i32);
    let first = f.get_rows().iter().position(|r| r.key == "0").unwrap();
    f.invoke_remove(first as i32);
    assert_eq!(f.get_rows().row_data(row_index(ui, "tags")).unwrap().badge, "array[1]");

    // ---- JSON tab: the text is derived from the tree; back to the tree parses it ---------------
    f.invoke_show_json();
    assert_eq!(f.get_view(), "json");
    let text = super::form::editor_text(docs);
    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(parsed["n"], json!({"$numberInt": "7"}), "the int stays an int");
    assert_eq!(parsed["tags"], json!(["b"]));
    assert_eq!(parsed["note"], json!(""));
    super::form::set_editor_text(docs, "{ \"_id\": {\"$oid\": \"507f1f77bcf86cd799439011\"}, ");
    assert!(!f.get_json_valid());
    f.invoke_show_tree();
    assert_eq!(f.get_view(), "json", "invalid JSON keeps the JSON tab");
    assert_eq!(f.get_error().key, "err_doc_syntax");
    super::form::set_editor_text(docs, "{ \"_id\": {\"$oid\": \"507f1f77bcf86cd799439011\"}, \"n\": {\"$numberLong\": \"9\"} }");
    assert!(f.get_json_valid());
    f.invoke_show_tree();
    assert_eq!(f.get_view(), "tree");
    assert_eq!(f.get_field_count(), 2);
    assert_eq!(f.get_rows().row_data(row_index(ui, "n")).unwrap().badge, "long");

    find(ui, "Cancel", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(nv.get_work_tabs().row_count(), 0, "Cancel closes the tab");

    // ---- duplicate: no _id, insert mode ----------------------------------------------------------
    h.nav.open_document(Some(&sid), "shop", "orders", DocMode::Insert, Some(doc.as_object().unwrap().clone()));
    assert!(f.get_insert_mode());
    assert!(f.get_rows().iter().all(|r| r.key != "_id"));
    f.invoke_cancel();

    // ---- bulk: validation before anything runs ---------------------------------------------------
    docs.open_bulk("s1", "shop", "orders", BulkMode::Update, "{}");
    let bu = ui.global::<BulkUi>();
    assert_eq!(ui.global::<DocsUi>().get_screen(), "bulk");
    assert_eq!(bu.get_mode(), "update");
    assert_eq!(bu.get_scope(), "filter");
    assert!(bu.get_counting(), "the match is counted as the dialog opens");
    assert!(find(ui, "Update", AccessibleRole::Button).accessible_enabled() == Some(false), "a filter run needs a count first");
    bu.invoke_run();
    assert_eq!(bu.get_update_error().key, "err_update_empty");
    find(ui, "Update document (operator)", AccessibleRole::TextInput).set_accessible_value("{ \"name\": 1 }");
    bu.invoke_run();
    assert_eq!(bu.get_update_error().key, "err_update_operator_required");
    find(ui, "Applied filter:", AccessibleRole::TextInput).set_accessible_value("{ a: ");
    bu.invoke_count_now();
    assert_eq!(bu.get_filter_error().key, "err_filter_invalid_json");
    bu.invoke_close();
    assert_eq!(ui.global::<DocsUi>().get_screen(), "");

    // Selection scope: the count is known, Run is enabled; deleting 2 in dev needs one click…
    docs.open_bulk_selection("s1", "shop", "orders", BulkMode::Delete, &["{\"$oid\":\"507f1f77bcf86cd799439011\"}".into(), "{\"$numberInt\":\"2\"}".into()]);
    assert_eq!(bu.get_scope(), "selection");
    assert_eq!(bu.get_selection_count(), 2);
    assert!(find(ui, "Delete", AccessibleRole::Button).accessible_enabled() == Some(true));
    bu.invoke_close();

    // ---- destructive gate: PROD asks for the name; cancel drops the action ------------------------
    let g = ui.global::<GateUi>();
    let ran = Arc::new(AtomicBool::new(false));
    let target = DestructiveTarget { db: "shop".into(), coll: Some("orders".into()), ..Default::default() };
    let mut req = Request::new(DestructiveOp::DeleteMany, target.clone(), "prod".into());
    req.count = Some(3);
    req.count_kind = CountKind::Match;
    let flag = ran.clone();
    docs.gate.request(req, Box::new(move |_| flag.store(true, Ordering::SeqCst)));
    assert!(g.get_open());
    assert_eq!(g.get_expected_name(), "orders");
    assert!(g.get_prod());
    assert_eq!(g.get_action().key, "destructive_action_deleteMany");
    assert_eq!(g.get_count(), "3");
    let confirm = find(ui, "Delete 3 documents", AccessibleRole::Button);
    assert_eq!(confirm.accessible_enabled(), Some(false), "not before the name is typed");
    find(ui, "Type orders to confirm", AccessibleRole::TextInput).set_accessible_value("orders");
    assert_eq!(confirm.accessible_enabled(), Some(true));
    confirm.invoke_accessible_default_action();
    assert!(ran.load(Ordering::SeqCst));
    assert!(!g.get_open());

    // Dev with a known count and skip_confirm (the bulk dialog was the confirmation): runs at once.
    ran.store(false, Ordering::SeqCst);
    let mut req = Request::new(DestructiveOp::UpdateMany, target.clone(), "dev".into());
    req.count = Some(3);
    req.skip_confirm = true;
    let flag = ran.clone();
    docs.gate.request(req, Box::new(move |_| flag.store(true, Ordering::SeqCst)));
    assert!(ran.load(Ordering::SeqCst) && !g.get_open());

    // Drop collection always needs the name; cancel never runs it.
    ran.store(false, Ordering::SeqCst);
    let flag = ran.clone();
    docs.gate.request(Request::new(DestructiveOp::DropCollection, target, "".into()), Box::new(move |_| flag.store(true, Ordering::SeqCst)));
    assert!(g.get_open());
    g.invoke_cancel();
    assert!(!g.get_open() && !ran.load(Ordering::SeqCst));
}

/// Document forms as work tabs (DocumentForm `onsaved` / `oncancel`, sessionManager `openDocument`).
#[test]
fn document_tabs_headless() {
    let h = harness("doctabs");
    let (ui, docs, nav) = (&h.ui, &h.docs, &h.nav);
    let f = ui.global::<DocFormUi>();
    let n = ui.global::<NavUi>();
    let sid = connected(&h, 32, &[("shop", &["orders"])]);
    nav.select_collection(&sid, "shop", "orders");
    let doc = |i: i64| json!({ "_id": i, "name": "a" }).as_object().unwrap().clone();
    let text_of = |key: &str| f.get_rows().row_data(row_index(ui, key)).unwrap().text.to_string();

    // two_document_tabs_keep_their_own_drafts (tree edits, the JSON tab and its editor text)
    let a = nav.open_document(Some(&sid), "shop", "orders", DocMode::Edit, Some(doc(1))).unwrap();
    find(ui, "name", AccessibleRole::TextInput).set_accessible_value("first");
    f.invoke_show_json();
    assert!(super::form::editor_text(docs).contains("first"));
    let b = nav.open_document(Some(&sid), "shop", "orders", DocMode::Insert, None).unwrap();
    assert_ne!(a, b);
    assert!(f.get_insert_mode());
    assert_eq!(f.get_view(), "tree");
    assert_eq!(super::form::editor_text(docs), "", "tab b has its own editor");
    let last = f.get_rows().row_count() - 1;
    assert_eq!(f.invoke_add(last as i32, "only_b".into(), 0).key, "");
    nav.activate_work(a);
    assert!(!f.get_insert_mode());
    assert_eq!(f.get_view(), "json", "tab a is still on its JSON tab");
    assert!(super::form::editor_text(docs).contains("first"));
    f.invoke_show_tree();
    assert_eq!(text_of("name"), "first");
    assert!(f.get_rows().iter().all(|r| r.key != "only_b"));
    nav.activate_work(b);
    row_index(ui, "only_b");

    // edit_of_the_same_document_focuses_the_open_tab
    assert_eq!(nav.open_document(Some(&sid), "shop", "orders", DocMode::Edit, Some(doc(1))), Some(a));
    assert_eq!(n.get_work_tabs().row_count(), 2);
    assert_eq!(text_of("name"), "first", "the open tab keeps its draft");
    let c = nav.open_document(Some(&sid), "shop", "orders", DocMode::Edit, Some(doc(2))).unwrap();
    assert_ne!(c, a, "another document is another tab");

    // oncancel: Cancel closes the tab (its form and editor are released)
    find(ui, "Cancel", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(n.get_work_tabs().row_count(), 2);
    assert!(!crate::bridge::lock(&docs.forms).map.contains_key(&c));
    nav.activate_work(a);

    // saving_closes_the_tab_and_resets_the_collection_view (onsaved: bumpCollection + closeWork)
    let version = || nav.snapshot().nav(&sid).map_or(0, |s| s.collection_version("shop", "orders"));
    let before = version();
    docs.save_succeeded(ui);
    assert_eq!(version(), before + 1, "the collection's next view is fresh");
    assert_eq!(n.get_work_tabs().row_count(), 1);
    assert!(!crate::bridge::lock(&docs.forms).map.contains_key(&a));
    // The shown form is not rebuilt by a transition that keeps it on screen.
    let rows = f.get_rows();
    nav.activate_work(b);
    assert!(f.get_rows() == rows, "same tab shown: rows model kept");
    nav.close_work(b);
    assert!(n.get_on_destination());
    assert!(crate::bridge::lock(&docs.forms).map.is_empty());
}

/// Fix round 1: a renamed collection retargets its open forms; a write that succeeds after its tab closed
/// still logs, records its undo entry and refreshes the collection.
#[test]
fn document_tab_rename_and_close_during_save_headless() {
    use std::sync::Mutex;
    let h = harness("docrename");
    let (ui, docs, nav) = (&h.ui, &h.docs, &h.nav);
    let f = ui.global::<DocFormUi>();
    let n = ui.global::<NavUi>();
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = log.clone();
    docs.set_log(move |_, cmd, _| sink.lock().unwrap().push(cmd));
    let undo: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = undo.clone();
    docs.set_on_undo(move |_, d, c, _| sink.lock().unwrap().push(format!("{d}.{c}")));
    let sid = connected(&h, 33, &[("shop", &["old_c", "orders"])]);
    let version = |c: &str| nav.snapshot().nav(&sid).map_or(0, |s| s.collection_version("shop", c));

    // rename: open doc:new on shop.old_c, rename old_c → new_d, save → the insert targets shop.new_d
    let t = nav.open_document(Some(&sid), "shop", "old_c", DocMode::Insert, None).unwrap();
    nav.ddl(super::Ddl::Renamed { session: sid.clone(), db: "shop".into(), old: "old_c".into(), new: "new_d".into() });
    assert_eq!(f.get_ns(), "shop.new_d");
    let before = version("new_d");
    docs.save_succeeded(ui);
    assert!(log.lock().unwrap().last().is_some_and(|l| l.contains("new_d") && !l.contains("old_c")), "{:?}", log.lock().unwrap());
    assert_eq!(undo.lock().unwrap().last().map(String::as_str), Some("shop.new_d"));
    assert_eq!(version("new_d"), before + 1);
    assert!(n.get_work_tabs().iter().all(|w| w.id != t as i32));

    // close during save: the server's success still logs, records undo and refreshes the collection
    let t = nav.open_document(Some(&sid), "shop", "orders", DocMode::Insert, None).unwrap();
    let w = docs.prepare_save().expect("savable");
    nav.close_work(t);
    assert!(crate::bridge::lock(&docs.forms).map.is_empty());
    let (logs, undos, before) = (log.lock().unwrap().len(), undo.lock().unwrap().len(), version("orders"));
    docs.write_done(ui, w, Ok((Some("{\"$oid\":\"507f1f77bcf86cd799439098\"}".into()), None)), std::time::Duration::ZERO);
    assert_eq!(log.lock().unwrap().len(), logs + 1, "command-log line");
    assert_eq!(undo.lock().unwrap().len(), undos + 1, "undo entry");
    assert_eq!(version("orders"), before + 1, "collection refresh");
}

/// Fix round 1: a late admin-pane result of another view / collection is dropped.
#[test]
fn admin_late_result_of_another_pane_is_dropped_headless() {
    use crate::AdminUi;
    let h = harness("adminlate");
    let (ui, docs) = (&h.ui, &h.docs);
    let a = ui.global::<AdminUi>();
    show_pane(ui, "collection", "schema");
    let schema = |field: &str| lumio_domain::schema::infer_schema(&[json!({ field: 1 }).as_object().unwrap().clone()]);
    docs.show_admin(Some(("s1".into(), "shop".into(), "a".into(), "schema")));
    let seq_a = docs.pane_seq();
    docs.show_admin(Some(("s1".into(), "shop".into(), "b".into(), "schema")));
    assert!(a.get_loading(), "b's sample is loading");
    docs.schema_loaded(ui, seq_a, Ok(schema("only_a")));
    assert_eq!(a.get_schema_rows().row_count(), 0, "a's late result does not reach b's pane");
    assert!(a.get_loading(), "nor ends b's loading");
    docs.schema_loaded(ui, docs.pane_seq(), Ok(schema("only_b")));
    assert_eq!(a.get_schema_rows().row_data(0).map(|r| r.path.to_string()).as_deref(), Some("only_b"));
    assert!(!a.get_loading());
}

#[test]
fn import_and_export_setup_headless() {
    use crate::{ExportUi, ImportUi};
    use lumio_domain::extjson::BsonType;
    let h = harness("transfer");
    let (ui, docs) = (&h.ui, &h.docs);
    let g = ui.global::<ImportUi>();

    // ---- one file into a collection: format from the extension, target validated -------------
    docs.open_import("s1", "shop", Some("orders"));
    assert_eq!(ui.global::<DocsUi>().get_screen(), "import");
    assert_eq!(g.get_target(), "orders", "starts on the dialog's collection");
    assert!(!g.get_can_start(), "no file yet");
    docs.set_import_path("/tmp/data/People.JSONL".into());
    assert_eq!(g.get_format(), "jsonl");
    assert!(g.get_can_start());
    let target = find(ui, "Target collection", AccessibleRole::TextInput);
    target.set_accessible_value("bad$name");
    assert_eq!(g.get_target_error().key, "err_coll_name_dollar");
    assert!(!g.get_can_start());
    target.set_accessible_value("people");
    assert_eq!(g.get_target_notice(), "new");
    assert!(g.get_can_start());
    // CSV waits for its preview (it never arrives here: no event loop).
    docs.set_import_path("/tmp/data/x.csv".into());
    assert_eq!(g.get_format(), "csv");
    assert!(g.get_preview_loading() && !g.get_can_start());
    g.invoke_close();
    assert_eq!(ui.global::<DocsUi>().get_screen(), "");

    // ---- several files into a database: one collection each, duplicates block the start -------
    docs.open_import("s1", "shop", None);
    let files: Vec<String> = ["/d/a.json", "/d/b.csv", "/d/a.metadata.json", "/d/dump.sql", "/d/notes.txt"].iter().map(|s| s.to_string()).collect();
    docs.set_import_batch(files);
    assert_eq!(g.get_format(), "batch");
    assert_eq!(g.get_batch().row_count(), 5);
    assert_eq!(g.get_batch_importable(), 2);
    assert!(g.get_batch_has_csv());
    let skips: Vec<String> = g.get_batch().iter().map(|r| r.skip.to_string()).collect();
    assert_eq!(skips.iter().filter(|s| s.is_empty()).count(), 2);
    assert!(skips.contains(&"sql".to_string()) && skips.contains(&"metadata".to_string()) && skips.contains(&"unsupported".to_string()));
    assert!(g.get_can_start());
    let b_row = g.get_batch().iter().position(|r| r.file == "b.csv").unwrap();
    g.invoke_batch_target_edited(b_row as i32, "a".into());
    assert!(!g.get_can_start(), "two files into one collection");
    assert!(g.get_batch().iter().any(|r| r.error.key == "err_coll_name_duplicate"));
    g.invoke_batch_target_edited(b_row as i32, "b".into());
    assert!(g.get_can_start());
    g.invoke_close();

    // ---- export one collection: columns, lossy-field notice, destination required --------------
    let e = ui.global::<ExportUi>();
    let col = |p: &str, ty| super::export::ColumnChoice { path: p.into(), visible: true, ty: Some(ty) };
    docs.open_export_scoped(
        "s1",
        super::export::Scope {
            db: "shop".into(),
            coll: "orders".into(),
            filter: "{}".into(),
            sort: None,
            columns: vec![col("_id", BsonType::ObjectId), col("name", BsonType::String), col("address", BsonType::Object)],
            summary: String::new(),
        },
    );
    assert_eq!(ui.global::<DocsUi>().get_screen(), "export");
    assert_eq!(e.get_mode(), "scoped");
    assert_eq!(e.get_selected(), 3);
    assert_eq!(e.get_file(), "orders.json");
    e.set_format("csv".into());
    e.invoke_format_changed();
    assert_eq!(e.get_file(), "orders.csv", "the file name follows the format");
    assert_eq!(e.get_lossy_fields(), 1, "a sub-document becomes JSON text in CSV");
    e.invoke_toggle(2);
    assert_eq!(e.get_selected(), 2);
    assert_eq!(e.get_lossy_fields(), 0);
    e.invoke_filter_changed("NA".into());
    assert_eq!(e.get_items().row_count(), 1, "case-insensitive field filter");
    e.invoke_filter_changed("".into());
    e.set_file("".into());
    e.invoke_start();
    assert_eq!(e.get_error().key, "export_wizard_no_folder");
    assert_eq!(e.get_phase(), "setup");
    e.invoke_close();

    // Pick mode without a connected session: nothing to pick, Export refuses.
    docs.open_export("s1", &[]);
    assert_eq!(e.get_mode(), "pick");
    assert_eq!(e.get_items().row_count(), 0);
    e.invoke_start();
    assert_eq!(e.get_error().key, "export_wizard_no_targets");
    e.invoke_close();
}

#[test]
fn collection_admin_screen_headless() {
    use crate::AdminUi;
    let h = harness("admin");
    let (ui, docs) = (&h.ui, &h.docs);
    let a = ui.global::<AdminUi>();
    show_pane(ui, "collection", "indexes");
    docs.show_admin(Some(("s1".into(), "shop".into(), "orders".into(), "indexes")));
    assert_eq!(ui.global::<DocsUi>().get_screen(), "", "a pane, not a window-level screen");
    assert_eq!(a.get_ns(), "shop.orders");
    assert_eq!(a.get_tab(), "indexes");

    // ---- create index: fields validated before anything is sent -------------------------------
    find(ui, "+ Create index", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(a.get_create_open());
    assert_eq!(a.get_create_fields().row_count(), 1);
    a.invoke_create();
    assert_eq!(a.get_create_error().key, "err_index_no_field");
    find(ui, "Field 1", AccessibleRole::TextInput).set_accessible_value("email");
    a.invoke_add_field();
    assert_eq!(a.get_create_fields().row_count(), 2);
    find(ui, "Field 2", AccessibleRole::TextInput).set_accessible_value("email");
    a.invoke_create();
    assert_eq!(a.get_create_error().key, "err_index_field_duplicate");
    a.invoke_remove_field(1);
    assert_eq!(a.get_create_fields().row_count(), 1);
    assert_eq!(a.get_create_fields().row_data(0).unwrap().field, "email", "the kept row keeps its text");
    a.invoke_create();
    assert_eq!(a.get_create_error().key, "", "valid fields go to the server");
    assert!(a.get_busy());

    // ---- search index editor: templates and definition checks ---------------------------------
    a.set_tab("search".into());
    a.invoke_search_new();
    assert!(a.get_search_editor_open() && !a.get_search_edit_mode());
    assert!(a.get_search_definition().contains("mappings"));
    a.set_search_template(2);
    a.invoke_search_template_changed(2);
    assert_eq!(a.get_search_type(), 1, "the vector template switches the type");
    a.set_search_definition("{ \"mappings\": {} }".into());
    a.invoke_search_save();
    assert_eq!(a.get_search_problem().key, "search_index_problem_vectorFields");
    a.set_search_definition("[1]".into());
    a.invoke_search_save();
    assert_eq!(a.get_search_problem().key, "search_index_problem_object");

    // ---- schema: sample size clamps to at least 1 ----------------------------------------------
    a.set_tab("schema".into());
    a.set_sample_size("0".into());
    a.invoke_resample();
    assert_eq!(a.get_sample_size(), "1");
    a.set_sample_size("25.7".into());
    a.invoke_resample();
    assert_eq!(a.get_sample_size(), "25");

    // ---- validator: JSON must be an object before testing or saving ---------------------------
    a.set_tab("info".into());
    a.invoke_edit_validator();
    assert!(a.get_validator_open());
    assert_eq!(a.get_validator_text(), "{}");
    a.set_validator_text("{ \"$jsonSchema\": ".into());
    a.invoke_validator_test();
    assert_eq!(a.get_validator_error().key, "validator_editor_json_error");
    a.set_validator_text("[]".into());
    a.invoke_validator_save();
    assert_eq!(a.get_validator_error().key, "err_filter_not_object");
    assert!(!ui.global::<GateUi>().get_open());

    docs.show_admin(None);
    assert!(crate::bridge::lock(&docs.admin).is_none());
}

#[test]
fn database_screen_and_dialogs_headless() {
    use crate::{DbUi, NameUi};
    use super::db::NameTarget;
    let h = harness("db");
    let (ui, docs) = (&h.ui, &h.docs);

    let n = ui.global::<NavUi>();
    let d = ui.global::<DbUi>();
    let sid = connected(&h, 21, &[("shop", &["orders", "users"])]);
    h.nav.select_database(&sid, "shop");
    assert_eq!(ui.global::<DocsUi>().get_screen(), "", "a pane, not a window-level screen");
    assert_eq!(d.get_db(), "shop");
    assert_eq!(d.get_rows().row_count(), 2);

    // double_click_opens_the_collection
    find(ui, "users", AccessibleRole::ListItem).invoke_accessible_default_action();
    assert_eq!((n.get_page().as_str(), n.get_dest_label().as_str()), ("collection", "shop.users"));
    h.nav.select_database(&sid, "shop");

    // header_click_sorts
    find(ui, "Documents", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!((d.get_sort_col().as_str(), d.get_sort_asc()), ("count", true));

    // bulk_drop_asks_with_the_selected_collections
    find(ui, "users", AccessibleRole::Checkbox).invoke_accessible_default_action();
    assert_eq!(d.get_selected(), 1);
    find(ui, "Drop", AccessibleRole::Button).invoke_accessible_default_action();
    let g = ui.global::<GateUi>();
    assert!(g.get_open());
    assert_eq!(g.get_title().key, "destructive_title_dropCollection");
    assert_eq!(g.get_expected_name(), "users");
    g.invoke_cancel();

    // index_check_runs_on_click_and_opens_indexes (nothing runs before the click)
    let card = || ElementQuery::from_root(ui).match_descendants().match_accessible_label("Unused and rarely used indexes").match_accessible_role(AccessibleRole::Groupbox).find_first();
    assert!(card().is_none() && !d.get_check_running());
    find(ui, "Check indexes in this database", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(d.get_check_running() && d.get_check_shown() && card().is_some());

    // index_check_shows_progress_and_cancel
    find(ui, "0 / 2 collections", AccessibleRole::Text);
    find(ui, "Cancel", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(!d.get_check_running());
    assert!(card().is_some(), "cancelled, the card stays until Close");

    // index_check_warns_under_7_days, then the results list and open the collection's indexes
    let infos = lumio_domain::indexes::parse_index_list(&[r#"{"v":2,"key":{"legacyRef":1},"name":"legacyRef_1"}"#]).unwrap();
    let usage = lumio_domain::index_usage::parse_index_stats(&[r#"{"name":"legacyRef_1","accesses":{"ops":0,"since":{"$date":"2026-12-07T00:00:00Z"}}}"#]).unwrap();
    let mut rows = lumio_domain::index_usage::build_index_rows(&infos, &usage, &std::collections::HashMap::from([("legacyRef_1".to_string(), 356e6)]), 1.8e12, None::<&[String]>);
    rows[0].status = lumio_domain::index_usage::IndexStatus::Unused;
    docs.check_result("orders", rows, Some(2));
    find(ui, "Only 2 days of usage data — not enough to conclude.", AccessibleRole::Text);
    find(ui, "legacyRef_1", AccessibleRole::Text);
    find(ui, "Unused", AccessibleRole::Text);
    find(ui, "Open this collection's indexes", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!((n.get_dest_label().as_str(), n.get_collection_view().as_str()), ("shop.orders", "indexes"));

    // Close drops the card; the diagram opens from its button and can be cancelled.
    h.nav.select_database(&sid, "shop");
    assert!(!d.get_check_shown(), "leaving the page dropped the check");
    find(ui, "Relationship diagram", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(d.get_diag_running() && d.get_diag_shown());
    find(ui, "Cancel", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(!d.get_diag_running());
    // (The card's Close, not the title bar's: it comes later in the tree.)
    let close = ElementQuery::from_root(ui).match_descendants().match_accessible_label("Close").match_accessible_role(AccessibleRole::Button).find_all();
    close.last().expect("diagram Close").invoke_accessible_default_action();
    assert!(!d.get_diag_shown());
    // The sidebar's "Check indexes" opens the card at once.
    docs.request_database(&sid, "shop", "indexcheck");
    assert!(d.get_check_shown() && d.get_check_running());
    h.nav.select_host(&sid);
    assert!(crate::bridge::lock(&docs.db).is_none(), "leaving the page stops its runs and drops the state");

    // ---- name dialogs: names validated before anything is sent ---------------------------------
    let n = ui.global::<NameUi>();
    docs.open_name_dialog(NameTarget::NewDatabase { session: "s1".into() });
    assert_eq!(n.get_mode(), "new-db");
    n.invoke_submit();
    assert_eq!(n.get_error().key, "err_db_name_empty");
    find(ui, "Database name", AccessibleRole::TextInput).set_accessible_value("bad/db");
    n.invoke_submit();
    assert_eq!(n.get_error().key, "err_db_name_invalid_chars");
    find(ui, "Database name", AccessibleRole::TextInput).set_accessible_value("shop2");
    n.invoke_submit();
    assert_eq!(n.get_error().key, "err_coll_name_empty", "a database needs its first collection");
    find(ui, "First collection", AccessibleRole::TextInput).set_accessible_value("orders");
    n.invoke_submit();
    assert_eq!(n.get_error().key, "");
    assert!(n.get_busy(), "valid names go to the server");
    n.set_busy(false);
    n.invoke_cancel();
    assert_eq!(n.get_mode(), "");

    docs.open_name_dialog(NameTarget::Duplicate { session: "s1".into(), db: "shop".into(), coll: "orders".into() });
    assert_eq!(n.get_mode(), "duplicate");
    assert_eq!(n.get_value2(), "orders_copy");
    n.set_value2("a$b".into());
    n.invoke_submit();
    assert_eq!(n.get_error().key, "err_coll_name_dollar");
    n.invoke_cancel();
    docs.open_name_dialog(NameTarget::Rename { session: "s1".into(), db: "shop".into(), coll: "orders".into() });
    assert_eq!(n.get_value2(), "orders");
    n.invoke_cancel();

    // ---- drops count first, then always ask for the name ---------------------------------------
    let g = ui.global::<GateUi>();
    docs.request_drop_or_truncate("s1".into(), "shop".into(), vec!["a".into(), "b".into()], true);
    assert!(g.get_open());
    assert!(g.get_counting(), "the documents of both collections are counted first");
    assert_eq!(g.get_title().key, "destructive_title_dropCollections");
    assert_eq!(g.get_detail(), "a, b");
    g.invoke_cancel();
    docs.request_drop_database("s1", "shop");
    assert!(g.get_open());
    assert_eq!(g.get_title().key, "destructive_title_dropDatabase");
    assert_eq!(g.get_expected_name(), "shop");
    g.invoke_cancel();
    assert!(!g.get_open());
}

#[test]
fn validator_tree_and_open_violators_headless() {
    use crate::AdminUi;
    use std::sync::Mutex;
    let h = harness("validator");
    let (ui, docs) = (&h.ui, &h.docs);
    let a = ui.global::<AdminUi>();
    show_pane(ui, "collection", "info");
    docs.show_admin(Some(("s1".into(), "shop".into(), "orders".into(), "info")));
    a.invoke_edit_validator();
    assert_eq!(a.get_validator_tab(), "tree");
    assert_eq!(a.get_v_rows().row_count(), 0);
    assert_eq!(a.get_v_selected(), -1, "the root is selected");

    // Add a field at the root, select it, mark it required and add a type.
    find(ui, "Add field", AccessibleRole::TextInput).set_accessible_value("age");
    a.invoke_v_add_field();
    assert_eq!(a.get_v_new_field(), "", "the adder clears");
    assert_eq!(a.get_v_rows().row_count(), 1);
    find(ui, "age", AccessibleRole::ListItem).invoke_accessible_default_action();
    assert_eq!((a.get_v_selected(), a.get_v_leaf().as_str(), a.get_v_name().as_str()), (0, "age", "age"));
    find(ui, "Required", AccessibleRole::Checkbox).invoke_accessible_default_action();
    assert!(a.get_v_required());
    find(ui, "int", AccessibleRole::Checkbox).invoke_accessible_default_action();
    a.invoke_v_number("minimum".into(), "18".into());
    a.invoke_v_enum_edited("[1, ".into());
    assert!(a.get_v_enum_error(), "not a JSON array yet");
    let v: serde_json::Value = serde_json::from_str(&a.get_validator_text()).unwrap();
    assert_eq!(v["$jsonSchema"]["required"], json!(["age"]));
    assert_eq!(v["$jsonSchema"]["properties"]["age"], json!({ "bsonType": ["string", "int"], "minimum": 18 }));
    assert_eq!(a.get_v_rows().row_data(0).unwrap().types, "string | int");

    // JSON → tree; invalid JSON keeps the tree and reports.
    let tags = r#"{"$jsonSchema":{"bsonType":"object","properties":{"tags":{"bsonType":"array"}}},"p":{"$gt":1}}"#;
    a.set_validator_tab("json".into());
    a.invoke_validator_json_edited(tags.into());
    assert_eq!(a.get_validator_error().key, "");
    assert_eq!(a.get_v_selected(), -1, "the selected field is gone: back to the root");
    assert_eq!(a.get_v_rows().row_data(0).unwrap().name, "tags");
    a.invoke_validator_json_edited("{ nope".into());
    assert_eq!(a.get_validator_error().key, "validator_editor_json_error");
    assert_eq!(a.get_v_rows().row_count(), 1);
    a.invoke_validator_json_edited(tags.into());
    a.set_validator_tab("tree".into());
    a.invoke_v_select(0);
    assert!(a.get_v_can_add_items());
    a.invoke_v_add_items();
    assert_eq!(a.get_v_rows().row_count(), 2);
    assert!(a.get_v_rows().row_data(1).unwrap().items);
    a.invoke_v_select(1);
    assert!(a.get_v_is_items() && a.get_v_leaf().is_empty());

    // A non-object $jsonSchema locks the tree.
    a.invoke_validator_json_edited(r#"{"$jsonSchema":"oops"}"#.into());
    assert!(a.get_v_locked());
    a.invoke_validator_json_edited(r#"{"$jsonSchema":{"bsonType":"object"},"p":{"$gt":1}}"#.into());
    assert!(!a.get_v_locked());

    // "Open violators": the whole validator under $nor, in a Query tab; the screen closes.
    let opened: Arc<Mutex<Vec<(String, String, String)>>> = Arc::default();
    let sink = opened.clone();
    docs.set_on_open_query(move |s, d, stmt| sink.lock().unwrap().push((s.into(), d.into(), stmt.into())));
    a.set_violators("3".into());
    find(ui, "Open first 20 violators", AccessibleRole::Button).invoke_accessible_default_action();
    let got = opened.lock().unwrap().clone();
    assert_eq!(got.len(), 1);
    assert_eq!((got[0].0.as_str(), got[0].1.as_str()), ("s1", "shop"));
    assert_eq!(got[0].2, r#"db.getCollection("orders").find({"$nor":[{"$jsonSchema":{"bsonType":"object"},"p":{"$gt":1}}]}).limit(20)"#);
    assert!(crate::bridge::lock(&docs.admin).is_none(), "the query work tab covers the pane: its state is dropped");
}

/// The collection tab's "All matching filter…" items (Update / Delete / Export ▸) act on every
/// matching document, not on the loaded page: 120 documents, 100 matching the tab's filter, a page of
/// 50. Writes only to `lumio_test_many.all_matching_scope` (dropped at the end).
/// `LUMIO_TEST_MONGO_URI=mongodb://localhost:27017 cargo test -p lumio-app all_matching -- --ignored`
#[test]
#[ignore = "needs a MongoDB server (LUMIO_TEST_MONGO_URI, default mongodb://localhost:27017)"]
fn all_matching_items_act_on_every_matching_document() {
    use crate::controllers::collection_query::PageResult;
    use crate::controllers::grid_bridge::View;
    use crate::{CollUi, ExportUi};
    use lumio_core::state::{AppState, Session};
    use lumio_grid::GridAction;
    use mongodb::bson::{doc, Document};

    const DB: &str = "lumio_test_many";
    const COLL: &str = "all_matching_scope";
    let uri = std::env::var("LUMIO_TEST_MONGO_URI").unwrap_or_else(|_| "mongodb://localhost:27017".into());
    let h = harness("allmatch");
    let ui = &h.ui;
    let core = h.docs.b.core.clone();
    let sid = connected(&h, 31, &[(DB, &[COLL])]);
    let client = h._rt.block_on(mongodb::Client::with_uri_str(&uri)).unwrap();
    let coll = client.database(DB).collection::<Document>(COLL);
    h._rt.block_on(async {
        let _ = coll.drop().await;
        let docs: Vec<Document> = (0..120).map(|i| doc! { "_id": i, "grp": if i < 100 { "a" } else { "b" } }).collect();
        coll.insert_many(docs).await.unwrap();
        core.state::<AppState>().insert_session(sid.clone(), Session::new(client.clone(), false, "S31".into(), String::new())).await;
    });
    let count = |f: Document| h._rt.block_on(async { coll.count_documents(f).await }).unwrap();

    // The tab with filter {"grp":"a"} (100 matching) and its first page of 50.
    let filter = r#"{"grp":"a"}"#;
    h.nav.select_collection(&sid, DB, COLL);
    let id = h.tabs.shown_id().expect("collection tab");
    let c = ui.global::<CollUi>();
    c.invoke_draft_changed("filter".into(), filter.into());
    c.invoke_run();
    let st = core.state::<AppState>();
    let (total, page) = h._rt.block_on(async {
        let n = lumio_core::services::query::count_documents(sid.clone(), DB.into(), COLL.into(), Some(filter.into()), None, core.state::<AppState>()).await.unwrap();
        let p = lumio_core::services::query::query_page(sid.clone(), DB.into(), COLL.into(), 0, 50, Some(filter.into()), None, None, None, core.clone(), st).await.unwrap();
        (n, p)
    });
    assert_eq!((total, page.len()), (100, 50));
    h.tabs.apply(ui, id, 2, Some(Ok(total as usize)), Ok(PageResult { docs: page, used_skip: 0, loaded: None }), 1);
    assert_eq!((c.get_total(), c.get_table_rows().row_count()), (100, 50), "the tab shows the filter applied");

    // Menu labels: "All matching filter…" carries no page count; "Selected (n)" is the selection.
    h.tabs.grid_action(id, View::Table, GridAction::ContextMenu { row: 0, path: Some("grp".into()), x: 10.0, y: 10.0 });
    let rows = crate::controllers::grid_menu::rows_with_children(ui);
    let label = |action: &str| rows.iter().find(|r| r.id == action).map(|r| (r.label.key.to_string(), r.label.arg.to_string())).expect(action);
    assert_eq!(label("update_filter"), ("context_menu_update_all_filter".into(), String::new()));
    assert_eq!(label("delete_filter"), ("context_menu_delete_all_filter".into(), String::new()));
    assert_eq!(label("export_filter"), ("context_menu_export_all_filter".into(), String::new()));
    assert_eq!(label("update_sel").1, "1", "the clicked row only");

    let wait = |what: &str, done: &dyn Fn() -> bool| {
        let t0 = std::time::Instant::now();
        while !done() {
            assert!(t0.elapsed() < std::time::Duration::from_secs(20), "timed out: {what}");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };

    // Export ▸ All matching filter…: the summary counts every match; the file gets all 100.
    c.invoke_menu_action("export_filter".into());
    let e = ui.global::<ExportUi>();
    assert!(e.get_summary().contains("100"), "{}", e.get_summary());
    let file = h.root.join("all_matching.json");
    e.set_format("json".into());
    e.set_include_metadata(false);
    e.set_file(file.to_string_lossy().as_ref().into());
    e.invoke_start();
    let exported = || std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str::<Vec<serde_json::Value>>(&t).ok()).map(|v| v.len());
    wait("export", &|| exported().is_some());
    assert_eq!(exported(), Some(100), "every matching document, not the page");

    // Update ▸ All matching filter…: the dialog runs on the tab's filter; 100 documents change.
    h.tabs.grid_action(id, View::Table, GridAction::ContextMenu { row: 0, path: Some("grp".into()), x: 10.0, y: 10.0 });
    c.invoke_menu_action("update_filter".into());
    let b = ui.global::<BulkUi>();
    let same = |t: &str| serde_json::from_str::<serde_json::Value>(t).unwrap() == serde_json::from_str::<serde_json::Value>(filter).unwrap();
    assert!(b.get_scope() == "filter" && same(&b.get_filter()), "{}", b.get_filter());
    b.set_update_text(r#"{"$set":{"touched":true}}"#.into());
    b.invoke_run();
    // Without a count (it arrives on the event loop, absent here) the gate asks; confirm it.
    if ui.global::<GateUi>().get_open() {
        ui.global::<GateUi>().invoke_confirm();
    }
    wait("update_many", &|| count(doc! { "touched": true }) == 100);
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(count(doc! { "touched": true }), 100);
    assert_eq!(count(doc! { "grp": "b", "touched": true }), 0, "outside the filter untouched");
    b.invoke_close();

    // Delete ▸ All matching filter…: all 100 matching go, the other 20 stay.
    h.tabs.grid_action(id, View::Table, GridAction::ContextMenu { row: 0, path: Some("grp".into()), x: 10.0, y: 10.0 });
    c.invoke_menu_action("delete_filter".into());
    assert!(b.get_scope() == "filter" && b.get_mode() == "delete" && same(&b.get_filter()), "{}", b.get_filter());
    b.invoke_run();
    // Without a count (it arrives on the event loop, absent here) the gate asks; confirm it.
    if ui.global::<GateUi>().get_open() {
        ui.global::<GateUi>().invoke_confirm();
    }
    wait("delete_many", &|| count(doc! {}) == 20);
    assert_eq!(count(doc! { "grp": "b" }), 20);

    h._rt.block_on(async { coll.drop().await }).unwrap();
}

/// "Show all" loads every matching document, whatever the page size: 6,000 documents (over the
/// confirmation threshold), a page size of 100. Writes only to `lumio_test_many.show_all_rows`.
/// `LUMIO_TEST_MONGO_URI=mongodb://localhost:27017 cargo test -p lumio-app show_all_loads -- --ignored`
#[test]
#[ignore = "needs a MongoDB server (LUMIO_TEST_MONGO_URI, default mongodb://localhost:27017)"]
fn show_all_loads_every_matching_document() {
    use crate::controllers::collection_query::fetch_page;
    use crate::CollUi;
    use lumio_core::state::{AppState, Session};
    use mongodb::bson::{doc, Document};

    const DB: &str = "lumio_test_many";
    const COLL: &str = "show_all_rows";
    const N: usize = 6000;
    let uri = std::env::var("LUMIO_TEST_MONGO_URI").unwrap_or_else(|_| "mongodb://localhost:27017".into());
    let h = harness("showall");
    let ui = &h.ui;
    let core = h.docs.b.core.clone();
    let sid = connected(&h, 33, &[(DB, &[COLL])]);
    let client = h._rt.block_on(mongodb::Client::with_uri_str(&uri)).unwrap();
    let coll = client.database(DB).collection::<Document>(COLL);
    h._rt.block_on(async {
        let _ = coll.drop().await;
        let docs: Vec<Document> = (0..N as i32).map(|i| doc! { "_id": i, "name": format!("n{i}") }).collect();
        coll.insert_many(docs).await.unwrap();
        core.state::<AppState>().insert_session(sid.clone(), Session::new(client.clone(), false, "S33".into(), String::new())).await;
    });
    // Answers the tab's latest load the way the runtime would.
    let answer = |count: Option<usize>| {
        let id = h.tabs.shown_id().expect("collection tab");
        let (req, generation) = h.tabs.last_load(id).expect("tab");
        let page = h._rt.block_on(fetch_page(core.clone(), req, lumio_core::Sink::noop())).unwrap();
        h.tabs.apply(ui, id, generation, count.map(Ok), Ok(page), 1);
    };

    h.nav.select_collection(&sid, DB, COLL);
    let c = ui.global::<CollUi>();
    answer(Some(N));
    c.invoke_set_page_size(100);
    answer(None);
    assert_eq!((c.get_total(), c.get_page_size(), c.get_table_rows().row_count()), (N as i32, 100, 100usize));

    // Over the threshold Show all asks first; confirmed, every document arrives.
    c.invoke_show_all(false);
    assert!(c.get_confirm_show_all_open() && !c.get_all_shown());
    assert_eq!(c.get_confirm_show_all_count(), N as i32);
    c.set_confirm_show_all_open(false);
    c.invoke_show_all(true);
    assert!(c.get_loading_all() && !c.get_all_shown(), "paged until the rows are there");
    answer(None);
    assert!(c.get_all_shown() && !c.get_loading_all());
    assert_eq!((c.get_total(), c.get_table_rows().row_count()), (N as i32, N), "every document, not the page size");

    // Back to paged: pages of the page size again.
    c.invoke_back_to_paged();
    answer(None);
    assert_eq!(c.get_table_rows().row_count(), 100);
    h._rt.block_on(async { coll.drop().await }).unwrap();
}

/// Show all (0.6.0 loading bar): while it loads the pager stays paged ("N docs", not "all N docs"),
/// shows the documents read so far and offers Cancel; Cancel keeps the page on screen and drops the
/// late answer; a failed Show all clears the state and leaves its error above the grid.
#[test]
fn show_all_progress_cancel_and_error_headless() {
    use crate::controllers::collection_query::PageResult;
    use crate::CollUi;
    let h = harness("showallprog");
    let ui = &h.ui;
    let sid = connected(&h, 35, &[("shop", &["orders"])]);
    h.nav.select_collection(&sid, "shop", "orders");
    let id = h.tabs.shown_id().expect("collection tab");
    let c = ui.global::<CollUi>();
    let raw = |n: usize| (0..n).map(|i| serde_json::value::RawValue::from_string(format!(r#"{{"_id":{i}}}"#)).unwrap()).collect::<Vec<_>>();
    let (_, gen) = h.tabs.last_load(id).unwrap();
    h.tabs.apply(ui, id, gen, Some(Ok(300)), Ok(PageResult { docs: raw(50), used_skip: 0, loaded: None }), 1);
    assert!(!c.get_busy() && c.get_table_rows().row_count() == 50);

    // Show all starts: still paged, busy, nothing read yet.
    c.invoke_show_all(true);
    let (req, gen) = h.tabs.last_load(id).unwrap();
    assert!(req.all, "the load fetches every match");
    assert!(c.get_busy() && c.get_loading_all() && !c.get_all_shown());
    assert_eq!((c.get_total(), c.get_load_done()), (300, 0));
    // Progress of this load shows; a stale load's does not.
    h.tabs.load_progress(ui, id, gen, 120);
    assert_eq!(c.get_load_done(), 120);
    h.tabs.load_progress(ui, id, gen - 1, 7);
    assert_eq!(c.get_load_done(), 120);

    // Cancel: idle again, the 50 rows stay, the late answer is dropped.
    c.invoke_cancel_load();
    assert!(!c.get_busy() && !c.get_loading_all() && !c.get_all_shown());
    assert_eq!(c.get_table_rows().row_count(), 50);
    h.tabs.apply(ui, id, gen, None, Ok(PageResult { docs: raw(300), used_skip: 0, loaded: None }), 1);
    assert!(!c.get_all_shown());
    assert_eq!(c.get_table_rows().row_count(), 50, "cancelled: the page stays");

    // A failed Show all: the state clears, the page stays, the error stays above the grid.
    c.invoke_show_all(true);
    let (_, gen) = h.tabs.last_load(id).unwrap();
    h.tabs.apply(ui, id, gen, None, Err("over the limit".into()), 1);
    assert!(!c.get_busy() && !c.get_loading_all() && !c.get_all_shown());
    assert_eq!(c.get_table_rows().row_count(), 50);
    assert_eq!(c.get_load_error().key, "app_query_failed");
    assert_eq!(c.get_load_error().arg, "over the limit");

    // Show all succeeds: "all" only now, every row there, the error gone.
    c.invoke_show_all(true);
    assert_eq!(c.get_load_error().key, "", "a new load clears the error");
    let (_, gen) = h.tabs.last_load(id).unwrap();
    h.tabs.apply(ui, id, gen, None, Ok(PageResult { docs: raw(300), used_skip: 0, loaded: None }), 1);
    assert!(c.get_all_shown() && !c.get_loading_all() && !c.get_busy());
    assert_eq!(c.get_table_rows().row_count(), 300);
}

/// Collection loads use the "Query timeout" setting (0.6.0 `settings.queryTimeoutMs`), not a fixed 30 s.
#[test]
fn collection_loads_use_the_query_timeout_setting_headless() {
    use crate::{CollUi, QueryUi};
    let h = harness("timeout");
    let ui = &h.ui;
    let sid = connected(&h, 34, &[("shop", &["orders"])]);
    h.nav.select_collection(&sid, "shop", "orders");
    let id = h.tabs.shown_id().expect("collection tab");
    assert_eq!(h.tabs.last_load(id).unwrap().0.timeout_ms, 30_000, "0.6.0 default");

    let q = ui.global::<QueryUi>();
    q.set_timeout_text("120000".into());
    q.invoke_settings_changed();
    ui.global::<CollUi>().invoke_show_all(true);
    let (req, _) = h.tabs.last_load(id).unwrap();
    assert!(req.all);
    assert_eq!(req.timeout_ms, 120_000, "Show all, pages and counts follow the setting");
}

/// The long-string editor keeps what was typed across a form push (a refused save, extras arriving):
/// the re-created editor reads `long-edit-text`, which follows the edits.
#[test]
fn long_string_edits_survive_a_form_push_headless() {
    let h = harness("longedit");
    let (ui, docs) = (&h.ui, &h.docs);
    let f = ui.global::<DocFormUi>();
    let doc = json!({ "_id": {"$oid": "507f1f77bcf86cd799439011"}, "note": "line one\nline two" });
    let sid = connected(&h, 32, &[("shop", &["orders"])]);
    h.nav.open_document(Some(&sid), "shop", "orders", DocMode::Edit, Some(doc.as_object().unwrap().clone()));
    find(ui, "note", AccessibleRole::TextInput).invoke_accessible_default_action();
    assert_eq!(f.get_long_edit(), row_index(ui, "note") as i32, "the editor is open");
    find(ui, "note", AccessibleRole::TextInput).set_accessible_value("typed");
    assert_eq!(f.get_long_edit_text(), "typed");
    docs.push_form(ui);
    assert_eq!(find(ui, "note", AccessibleRole::TextInput).accessible_value().as_deref(), Some("typed"), "not the opened text");
    assert_eq!(f.get_rows().row_data(row_index(ui, "note")).unwrap().text, "typed");
}

fn numbered_lines(n: usize) -> String {
    (1..=n).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n")
}

/// Wrap on: a long string's preview grows with its lines up to 12 and offers "Show more"; the editor
/// opens at least 20 lines tall, its grip resizes it, "Show less" closes it. Wrap off: fixed boxes.
#[test]
fn long_string_preview_grows_and_expands_headless() {
    use slint::platform::PointerEventButton;
    let h = harness("longgrow");
    let ui = &h.ui;
    let f = ui.global::<DocFormUi>();
    let doc = json!({
        "_id": {"$oid": "507f1f77bcf86cd799439011"},
        "a": numbered_lines(3), "b": numbered_lines(6), "c": numbered_lines(40),
    });
    let sid = connected(&h, 32, &[("shop", &["orders"])]);
    h.nav.open_document(Some(&sid), "shop", "orders", DocMode::Edit, Some(doc.as_object().unwrap().clone()));
    let height = |k: &str| find(ui, k, AccessibleRole::TextInput).size().height;
    let show_more = || ElementHandle::find_by_accessible_label(ui, "Show more").filter(|e| e.accessible_role() == Some(AccessibleRole::Button)).count();

    ui.global::<crate::ShellUi>().set_wrap_long_lines(false);
    let fixed = height("a");
    assert!(fixed > 0.0 && height("b") == fixed && height("c") == fixed, "wrap off: one box size");
    assert_eq!(show_more(), 2, "b and c overflow the fixed box");

    ui.global::<crate::ShellUi>().set_wrap_long_lines(true);
    let (ha, hb, hc) = (height("a"), height("b"), height("c"));
    let line = (hb - ha) / 3.0;
    assert!(line > 8.0, "the preview grows with its lines: {ha} {hb}");
    assert!(((hc - ha) / line - 9.0).abs() < 0.5, "capped at 12 lines: {ha} {hb} {hc}");
    assert_eq!(show_more(), 1, "only the cut preview offers more");

    // Show more: the editor opens 20 lines tall with the whole value.
    ElementHandle::find_by_accessible_label(ui, "Show more").next().unwrap().invoke_accessible_default_action();
    assert_eq!(f.get_long_edit(), row_index(ui, "c") as i32);
    assert_eq!(f.get_long_edit_text(), numbered_lines(40));
    let editor = find(ui, "c", AccessibleRole::TextInput);
    assert!(editor.size().height > hc + 7.0 * line, "taller than the preview: {} vs {hc}", editor.size().height);

    // The grip resizes it.
    let before = f.get_long_edit_h();
    // The editor's footer is below the form's fold: scroll the tree (the wheel over another row).
    find(ui, "Remove", AccessibleRole::Button).scroll(0.0, -400.0);
    let grip = find(ui, "Drag to resize", AccessibleRole::Button);
    let at = grip.absolute_position();
    let size = grip.size();
    let target = slint::LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0 + 60.0);
    grip.mock_drag(target, PointerEventButton::Left);
    assert!((f.get_long_edit_h() - before - 60.0).abs() < 1.0, "{before} → {}", f.get_long_edit_h());
    assert_eq!(f.get_long_edit(), row_index(ui, "c") as i32, "resizing keeps it open");

    find(ui, "Remove", AccessibleRole::Button).scroll(0.0, -400.0);
    find(ui, "Show less", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(f.get_long_edit(), -1);
    assert_eq!(f.get_long_edit_text(), "");
}

/// The editor's own context menu (it takes the focus while open) leaves the editor open and its Cut
/// applies to it; Escape, Tab and a click on another field still close it (M2).
#[test]
fn long_string_editor_survives_its_context_menu_headless() {
    use slint::platform::{Key, PointerEventButton, WindowEvent};
    let h = harness("longmenu");
    let ui = &h.ui;
    let f = ui.global::<DocFormUi>();
    let doc = json!({ "_id": {"$oid": "507f1f77bcf86cd799439011"}, "note": "line one\nline two", "n": "x" });
    let sid = connected(&h, 32, &[("shop", &["orders"])]);
    h.nav.open_document(Some(&sid), "shop", "orders", DocMode::Edit, Some(doc.as_object().unwrap().clone()));
    let note = row_index(ui, "note") as i32;
    let key = |k: Key| {
        ui.window().dispatch_event(WindowEvent::KeyPressed { text: k.into() });
        ui.window().dispatch_event(WindowEvent::KeyReleased { text: k.into() });
    };

    find(ui, "note", AccessibleRole::TextInput).invoke_accessible_default_action();
    let editor = find(ui, "note", AccessibleRole::TextInput);
    editor.set_accessible_selection_offsets(5, 8);
    editor.mock_single_click(PointerEventButton::Right);
    assert_eq!(f.get_long_edit(), note, "the menu leaves the editor open");
    editor.set_accessible_selection_offsets(5, 8);
    let cut = ElementHandle::find_by_accessible_label(ui, "Cut").next().expect("the editor's menu is open");
    cut.mock_single_click(PointerEventButton::Left);
    assert_eq!(f.get_long_edit(), note);
    assert_eq!(f.get_long_edit_text(), "line \nline two", "Cut applied to the editor");
    assert_eq!(f.get_rows().row_data(note as usize).unwrap().text, "line \nline two", "and flowed back to the tree");

    key(Key::Escape);
    assert_eq!(f.get_long_edit(), -1, "Escape closes it");

    find(ui, "note", AccessibleRole::TextInput).invoke_accessible_default_action();
    find(ui, "note", AccessibleRole::TextInput);
    key(Key::Tab);
    assert_eq!(f.get_long_edit(), -1, "Tab leaves and closes it");

    find(ui, "note", AccessibleRole::TextInput).invoke_accessible_default_action();
    find(ui, "note", AccessibleRole::TextInput);
    find(ui, "n", AccessibleRole::TextInput).mock_single_click(PointerEventButton::Left);
    assert_eq!(f.get_long_edit(), -1, "a click on another field closes it");
}

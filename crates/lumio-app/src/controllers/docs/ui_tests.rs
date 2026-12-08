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
use crate::bridge::Bridge;
use crate::controllers::{collection_tabs::CollectionTabs, sessions::Sessions, toasts};
use crate::{AppWindow, BulkUi, DocFormUi, DocsUi, GateUi};

pub(crate) struct Harness {
    pub ui: AppWindow,
    pub docs: Arc<Docs>,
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
    let tabs = CollectionTabs::new(b.clone(), prefs);
    tabs.wire(&ui);
    let sessions = Sessions::new(b.clone(), tabs.clone());
    sessions.wire(&ui);
    tabs.set_session_lookup(&sessions);
    let docs = Docs::new(b, sessions);
    docs.wire(&ui);
    Harness { ui, docs, root, _rt: rt }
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
    crate::bridge::lock(&docs.field_cache).insert(("s1".into(), "shop".into(), "orders".into()), vec!["name".into(), "qty".into(), "tags".into()]);
    docs.open_edit("s1", "shop", "orders", json!({ "_id": 1, "name": "a" }).as_object().unwrap().clone());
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
    docs.note_undo("s1", "shop", "other", &["1".into()]);
    assert!(!f.get_changed_note());
    docs.note_undo("s1", "shop", "orders", &["1".into()]);
    assert!(f.get_changed_note());
    f.invoke_cancel();

    // Admin: the Search indexes tab only on Atlas (remembered per session).
    let a = ui.global::<AdminUi>();
    docs.open_admin("s1", "shop", "orders", "search");
    assert!(!a.get_atlas());
    assert_eq!(a.get_tab(), "indexes", "not Atlas (yet): back to the indexes");
    crate::bridge::lock(&docs.atlas).insert("s2".into(), true);
    docs.open_admin("s2", "shop", "orders", "search");
    assert!(a.get_atlas());
    assert_eq!(a.get_tab(), "search");
    find(ui, "Search indexes", AccessibleRole::Tab);
    a.invoke_close();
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
    docs.open_edit("s1", "shop", "orders", doc.as_object().unwrap().clone());
    assert_eq!(ui.global::<DocsUi>().get_screen(), "doc-form");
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
    let text = super::form::editor_text();
    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(parsed["n"], json!({"$numberInt": "7"}), "the int stays an int");
    assert_eq!(parsed["tags"], json!(["b"]));
    assert_eq!(parsed["note"], json!(""));
    super::form::set_editor_text("{ \"_id\": {\"$oid\": \"507f1f77bcf86cd799439011\"}, ");
    assert!(!f.get_json_valid());
    f.invoke_show_tree();
    assert_eq!(f.get_view(), "json", "invalid JSON keeps the JSON tab");
    assert_eq!(f.get_error().key, "err_doc_syntax");
    super::form::set_editor_text("{ \"_id\": {\"$oid\": \"507f1f77bcf86cd799439011\"}, \"n\": {\"$numberLong\": \"9\"} }");
    assert!(f.get_json_valid());
    f.invoke_show_tree();
    assert_eq!(f.get_view(), "tree");
    assert_eq!(f.get_field_count(), 2);
    assert_eq!(f.get_rows().row_data(row_index(ui, "n")).unwrap().badge, "long");

    find(ui, "Cancel", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(ui.global::<DocsUi>().get_screen(), "");

    // ---- duplicate: no _id, insert mode ----------------------------------------------------------
    docs.open_duplicate("s1", "shop", "orders", doc.as_object().unwrap());
    assert!(f.get_insert_mode());
    assert!(f.get_rows().iter().all(|r| r.key != "_id"));
    f.invoke_cancel();

    // ---- bulk: validation before anything runs ---------------------------------------------------
    docs.open_bulk("s1", "shop", "orders", BulkMode::Update, "{}");
    let bu = ui.global::<BulkUi>();
    assert_eq!(ui.global::<DocsUi>().get_screen(), "bulk");
    assert_eq!(bu.get_mode(), "update");
    assert_eq!(bu.get_scope(), "filter");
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
    docs.open_admin("s1", "shop", "orders", "indexes");
    assert_eq!(ui.global::<DocsUi>().get_screen(), "admin");
    assert_eq!(a.get_ns(), "shop.orders");
    assert_eq!(a.get_tab(), "indexes");

    // ---- create index: fields validated before anything is sent -------------------------------
    find(ui, "＋ Create index", AccessibleRole::Button).invoke_accessible_default_action();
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

    a.invoke_close();
    assert_eq!(ui.global::<DocsUi>().get_screen(), "");
}

#[test]
fn database_screen_and_dialogs_headless() {
    use crate::{DbUi, NameUi};
    use super::db::NameTarget;
    let h = harness("db");
    let (ui, docs) = (&h.ui, &h.docs);

    // ---- database screen: tabs; the diagram starts at once and can be cancelled ---------------
    docs.open_database("s1", "shop", "diagram");
    let d = ui.global::<DbUi>();
    assert_eq!(ui.global::<DocsUi>().get_screen(), "database");
    assert_eq!(d.get_db(), "shop");
    assert!(d.get_diag_running());
    find(ui, "Cancel", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(!d.get_diag_running());
    d.set_tab("indexcheck".into());
    d.invoke_check_start();
    assert!(d.get_check_running());
    d.invoke_check_cancel();
    assert!(!d.get_check_running());
    d.invoke_close();
    assert_eq!(ui.global::<DocsUi>().get_screen(), "");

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
    docs.open_admin("s1", "shop", "orders", "info");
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
    assert_eq!(ui.global::<DocsUi>().get_screen(), "");
}

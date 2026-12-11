//! Headless behaviour of the query tabs, run from `crate::ui_tests` (one Slint platform per process).
//! No MongoDB and no event loop: runs, pages and explains never come back by themselves, so their
//! results are handed in with `apply_run` / `apply_explain` (the functions the async completions
//! call), and the synchronous paths are driven through the window.

use std::sync::Arc;

use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery};
use lumio_core::script::outcome::{ConsoleEntry, ExplainHint, Provenance, ResultDisplay, ScriptOutcome};
use slint::{ComponentHandle, Model};

use super::{editor, QueryTabs, RunDone};
use crate::controllers::nav_ctl::Nav;
use crate::prefs::Prefs;
use crate::controllers::server::ServerTabs;
use crate::{AppWindow, CmdLogUi, NavUi, QueryUi, ShellUi};

fn find(ui: &AppWindow, label: &str, role: AccessibleRole) -> ElementHandle {
    ElementQuery::from_root(ui)
        .match_descendants()
        .match_accessible_label(label)
        .match_accessible_role(role)
        .find_first()
        .unwrap_or_else(|| panic!("no {role:?} labelled `{label}`"))
}

fn press(ui: &AppWindow, label: &str) {
    find(ui, label, AccessibleRole::Button).invoke_accessible_default_action();
}

/// Ctrl+S through the window (the root key handler takes it when no field claims it).
fn ctrl_s(ui: &AppWindow) {
    use slint::platform::{Key, WindowEvent};
    let ctrl: slint::SharedString = Key::Control.into();
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: ctrl.clone() });
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: "s".into() });
    ui.window().dispatch_event(WindowEvent::KeyReleased { text: "s".into() });
    ui.window().dispatch_event(WindowEvent::KeyReleased { text: ctrl });
}

fn outcome(result: ResultDisplay, console: &[&str]) -> ScriptOutcome {
    ScriptOutcome {
        console: console.iter().map(|t| ConsoleEntry { level: "log".into(), text: t.to_string() }).collect(),
        result,
        provenance: Some(Provenance { db: "shop".into(), coll: "orders".into() }),
        reshaped: false,
        capped: false,
        error: None,
        explain_hint: None,
    }
}

fn done(o: ScriptOutcome) -> RunDone {
    RunDone { outcome: Ok(o), page: None, total: None, elapsed_ms: 12, cap: 1000 }
}

fn rows(n: usize) -> Vec<String> {
    (0..n).map(|i| format!(r#"{{"_id":{{"$numberInt":"{i}"}},"status":"s{i}"}}"#)).collect()
}

const COLLSCAN: &str = r#"{"queryPlanner":{"winningPlan":{"stage":"COLLSCAN"}},"executionStats":{"executionTimeMillis":9,"totalDocsExamined":5000,"nReturned":3,"executionStages":{"stage":"COLLSCAN","nReturned":3,"docsExamined":5000,"executionTimeMillisEstimate":9}}}"#;

pub fn query_tab_flow(ui: &AppWindow, nav: &Arc<Nav>, q: &Arc<QueryTabs>, prefs: &Arc<Prefs>) {
    let g = ui.global::<QueryUi>();
    let n = ui.global::<NavUi>();
    assert_eq!(n.get_work_tabs().row_count(), 0);
    let id_at = |i: usize| n.get_work_tabs().row_data(i).expect("work tab").id as u64;

    // ---- open: a work tab that covers the destination; its editor holds the statement --------
    let id = nav.open_query(Some("s1"), Some("shop"), "db.orders.find({})", None).expect("query tab");
    assert_eq!((n.get_active_work(), n.get_work_kind().as_str()), (0, "query"));
    assert_eq!((g.get_seq(), g.get_db_label().as_str()), (1, "shop"));
    assert_eq!(editor::text(id), "db.orders.find({})");
    assert!(!g.get_can_builder(), "find() has no builder");
    find(ui, "Query #1", AccessibleRole::Tab);

    // ---- View › Density / UI size reach the open result grids -----------------------------------
    let row_h = || g.get_table_state().row_data(0).map(|s| s.4).unwrap_or_default(); // row-h
    let theme = ui.global::<crate::Theme>();
    let font = theme.get_font_size();
    theme.set_font_size(font + 3.0);
    crate::controllers::settings::sync_row_heights(ui);
    assert_eq!(row_h(), crate::controllers::collection_tabs::row_height(font + 3.0));
    theme.set_font_size(font);
    crate::controllers::settings::sync_row_heights(ui);
    assert_eq!(row_h(), crate::controllers::collection_tabs::row_height(font));

    // ---- Format: the real formatter's output applied as one edit; stale results are dropped ----
    let src = editor::text(id);
    let formatted = lumio_core::script::format::beautify("db.orders.find({a:1})").unwrap();
    assert!(!super::apply_format(id, "db.other.find()", &formatted), "the text changed meanwhile");
    assert!(!super::apply_format(id, &src, &src), "unchanged text is not rewritten");
    let version = q.open_tab_versions().0[0].3;
    editor::set_text(id, "db.orders.find({a:1})");
    assert!(q.open_tab_versions().0[0].3 > version, "a text change bumps the version the autosave compares");
    assert!(super::apply_format(id, "db.orders.find({a:1})", &formatted));
    assert_eq!(editor::text(id), "db.orders.find({\n  a: 1\n})");
    editor::set_text(id, &src);

    // ---- bottom pane (QueryTab.test.ts): Result / Command log tabs, collapsed by View > toggle log ----
    assert!(!g.get_bottom_log() && !g.get_bottom_collapsed());
    find(ui, "Command log", AccessibleRole::Tab).invoke_accessible_default_action();
    assert!(g.get_bottom_log() && ui.get_log_visible());
    // toggle_log_collapses_the_bottom_pane: the command goes to the tab, not to the dock.
    let sh = ui.global::<ShellUi>();
    assert!(sh.invoke_run("view.toggleLog".into()));
    assert!(g.get_bottom_collapsed() && !sh.get_log_open() && !ui.get_log_visible());
    assert!(ElementQuery::from_root(ui).match_descendants().match_accessible_label("Command log").match_accessible_role(AccessibleRole::Tab).find_first().is_none(), "no bottom pane while collapsed");
    q.command("toggle-log");
    assert!(!g.get_bottom_collapsed());
    // running_switches_back_to_result
    assert!(g.get_bottom_log());
    press(ui, "Run query");
    assert!(!g.get_bottom_log() && !g.get_bottom_collapsed());

    // ---- run on a session that is not connected: an error, nothing runs --------------------
    assert_eq!(g.get_error().key, "app_query_session_closed");
    assert!(!g.get_running());

    // ---- confirm gates ---------------------------------------------------------------------
    editor::set_text(id, "db.orders.deleteMany({ status: 'old' })");
    q.run(super::RunKind::All, None);
    assert_eq!(g.get_dialog(), "destructive");
    assert!(g.get_dialog_text().contains("deleteMany"), "{}", g.get_dialog_text());
    press(ui, "Cancel");
    assert_eq!(g.get_dialog(), "");
    editor::set_text(id, "db.orders.drop()");
    q.run(super::RunKind::All, None);
    assert_eq!(g.get_dialog(), "critical");
    g.set_dialog_input("nope".into());
    g.invoke_dialog_confirm();
    assert_eq!(g.get_dialog(), "critical", "the typed name must match");
    g.invoke_dialog_cancel();

    // ---- a run's documents: grid, timing, console, capped notice, history -----------------
    editor::set_text(id, "db.orders.find({ status: 'x' })");
    let mut o = outcome(ResultDisplay::Docs { rows: rows(3) }, &["hi"]);
    o.capped = true;
    o.explain_hint = Some(ExplainHint {
        cursor_kind: "find".into(),
        db: "shop".into(),
        coll: "orders".into(),
        query: r#"{"status":"x"}"#.into(),
        sort: None,
        projection: None,
        skip: 0,
        limit: None,
    });
    q.apply_run(ui, id, 0, "shop", "db.orders.find({ status: 'x' })", done(o));
    assert_eq!((g.get_display().as_str(), g.get_view().as_str()), ("docs", "grid"));
    assert_eq!(g.get_table_rows().row_count(), 3);
    assert_eq!(g.get_elapsed(), "12 ms");
    assert!(g.get_capped());
    // The notice states this run's cap: 3 rows kept under a 1000-row cap, so the 48 MB cap stopped it.
    assert_eq!((g.get_cap(), g.get_cap_bytes()), (3, true));
    assert_eq!(g.get_console().row_count(), 1);
    assert_eq!(q.history.entries().len(), 1, "the run is in the history");
    assert!(prefs.get("lumio.queryHistory.v1").is_some_and(|h| h.contains("db.orders.find")), "0.6.0 key");
    // Views: Tree, JSON and Console show the same run.
    find(ui, "Tree", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!((g.get_view().as_str(), g.get_tree_rows().row_count()), ("tree", 3));
    find(ui, "JSON", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(g.get_json_rows().row_count(), 3);
    find(ui, "Console", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(g.get_view(), "console");
    find(ui, "hi", AccessibleRole::Text);
    find(ui, "Grid", AccessibleRole::Tab).invoke_accessible_default_action();
    // Quick search narrows the rows.
    g.invoke_search_changed("s1".into());
    assert_eq!(super::grid::row_count(id), 1);
    g.invoke_search_changed("".into());

    // ---- result actions (0.6.0 scriptResultGrid): row menu on the shared popup, drawer ----
    q.grid_action(id, 0, lumio_grid::GridAction::ContextMenu { row: 1, path: Some("status".into()), x: 0.0, y: 0.0 });
    let c = ui.global::<crate::CollUi>();
    // Copy and Export are submenus here (editable results).
    assert!(c.get_menu().iter().any(|r| r.sub && r.label.key == "context_menu_copy"));
    assert!(c.get_menu().iter().any(|r| r.sub && r.label.key == "context_menu_export"));
    let menu: Vec<String> = crate::controllers::grid_menu::rows_with_children(ui).iter().map(|r| r.id.to_string()).collect();
    for item in ["peek", "open", "follow", "refresh", "copy_value", "copy_id", "copy_json", "copy_csv", "export_sel", "export_all", "delete"] {
        assert!(menu.contains(&item.to_string()), "{item} in {menu:?}");
    }
    // The capped run holds only its first rows: "All" says "Loaded results (3)".
    assert!(crate::controllers::grid_menu::rows_with_children(ui).iter().any(|r| r.id == "export_all" && r.label.key == "context_menu_export_loaded_results" && r.label.arg == "3"));
    // "Selected" writes the selected rows as shown (not the source documents re-read by `_id`).
    c.invoke_menu_action("export_sel".into());
    let e = ui.global::<crate::ExportUi>();
    assert!(e.get_memory());
    assert_eq!((e.get_file().as_str(), e.get_summary().as_str()), ("orders.json", "Export 1 selected document"));
    e.invoke_close();
    q.grid_action(id, 0, lumio_grid::GridAction::ContextMenu { row: 1, path: Some("status".into()), x: 0.0, y: 0.0 });
    ui.set_status(crate::Msg::default());
    c.invoke_menu_action("copy_csv".into());
    assert_eq!(ui.get_status().key, "about_dialog_copied", "the query's handler got the click");
    q.grid_action(id, 0, lumio_grid::GridAction::Peek { row: 1, edit: false });
    assert!(g.get_peek().open, "Quick look opens the results' drawer");
    g.invoke_peek_action("close".into());
    assert!(!g.get_peek().open);
    // Edit cell (0.6.0 scriptResultGrid): in the cell, written at once on Enter.
    q.grid_action(id, 0, lumio_grid::GridAction::ContextMenu { row: 1, path: Some("status".into()), x: 0.0, y: 0.0 });
    assert!(c.get_menu().iter().any(|r| r.id == "edit" && r.enabled));
    c.invoke_menu_action("edit".into());
    assert!(!c.get_edit_open(), "a short value is edited in its cell");
    assert_eq!(super::grid::inline_edit(id).map(|e| (e.row, e.path, e.text)), Some((1, "status".into(), "s1".into())));
    assert_eq!(g.get_table_edit().row_data(0).map(|e| e.1), Some(1));
    q.grid_action(id, 0, lumio_grid::GridAction::CommitEdit { row: 1, path: "status".into(), text: "done".into(), advance: true });
    assert!(super::grid::inline_edit(id).is_some_and(|e| e.saving), "the write runs in the background");
    super::grid::end_inline_edit(id);
    q.grid_action(id, 0, lumio_grid::GridAction::EditCell { row: 1, path: "_id".into() });
    assert!(!c.get_edit_open(), "_id is not editable");
    // Tree view: "Expand full depth" (0.6.0 scriptResultGrid).
    q.grid_action(id, 1, lumio_grid::GridAction::ContextMenu { row: 0, path: None, x: 0.0, y: 0.0 });
    assert!(c.get_menu().iter().any(|r| r.id == "expand_full"));
    // Mod+F / "/" in the result grid focuses its quick search.
    let seq = g.get_search_focus_seq();
    q.grid_action(id, 0, lumio_grid::GridAction::FocusSearch);
    assert_eq!(g.get_search_focus_seq(), seq + 1);
    // Results without a source collection export the loaded rows.
    let mut o = outcome(ResultDisplay::Docs { rows: rows(2) }, &[]);
    o.provenance = None;
    o.reshaped = true;
    q.apply_run(ui, id, 0, "shop", "db.orders.aggregate([{ $group: { _id: '$status' } }])", done(o));
    assert!(g.get_reshaped(), "a reshaping pipeline says why its rows are read-only");
    q.grid_action(id, 0, lumio_grid::GridAction::ContextMenu { row: 0, path: None, x: 0.0, y: 0.0 });
    assert!(crate::controllers::grid_menu::rows_with_children(ui).iter().any(|r| r.id == "export_all" && r.enabled));
    assert!(c.get_menu().iter().any(|r| r.id == "copy_value"), "Copy items inline without a source collection (0.6.0)");
    assert!(!c.get_menu().iter().any(|r| r.id == "edit"), "no Edit cell without a source collection");
    c.invoke_menu_action("export_all".into());
    let e = ui.global::<crate::ExportUi>();
    assert!(e.get_memory());
    assert_eq!((e.get_mode().as_str(), e.get_file().as_str()), ("scoped", "results.json"));
    e.invoke_close();
    // Back to the first run's result (the explain steps below need its hint).
    let mut o = outcome(ResultDisplay::Docs { rows: rows(3) }, &["hi"]);
    o.explain_hint = Some(ExplainHint {
        cursor_kind: "find".into(),
        db: "shop".into(),
        coll: "orders".into(),
        query: r#"{"status":"x"}"#.into(),
        sort: None,
        projection: None,
        skip: 0,
        limit: None,
    });
    q.apply_run(ui, id, 0, "shop", "db.orders.find({ status: 'x' })", done(o));
    assert!(!g.get_reshaped());

    // ---- explain: the plan, a suggested index, the confirmation ---------------------------
    g.invoke_set_view("explain".into());
    assert!(g.get_explain_loading(), "the plan is asked for");
    q.apply_explain(id, 1, Ok(COLLSCAN.into()));
    assert!(g.get_has_explain() && !g.get_explain_loading());
    assert_eq!(g.get_verdict(), "collscan");
    assert_eq!(g.get_eff_examined(), "5,000");
    assert!(g.get_suggestion().contains("createIndex"), "{}", g.get_suggestion());
    find(ui, "Create index", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(g.get_dialog(), "create-index");
    assert_eq!(g.get_dialog_text2(), "orders");
    g.invoke_dialog_cancel();

    // ---- console-only, value and paged results ---------------------------------------------
    let mut o = outcome(ResultDisplay::None, &["only output"]);
    o.provenance = None;
    q.apply_run(ui, id, 0, "shop", "print('only output')", done(o));
    assert_eq!(g.get_view(), "console", "console-only output jumps to Console");
    let mut o = outcome(ResultDisplay::Value { json: r#"{"n":{"$numberInt":"2"}}"#.into() }, &[]);
    o.provenance = None;
    q.apply_run(ui, id, 0, "shop", "db.orders.stats()", done(o));
    assert_eq!((g.get_display().as_str(), g.get_view().as_str()), ("value", "grid"));
    assert!(g.get_value_text().contains("\"$numberInt\": \"2\""));
    let cursor = ResultDisplay::CursorQuery {
        cursor_kind: "find".into(),
        db: "shop".into(),
        coll: "orders".into(),
        query: "{}".into(),
        sort: None,
        projection: None,
        base_skip: 0,
        fixed_limit: None,
    };
    let page: Vec<lumio_core::bson_json::RawDoc> = rows(50).into_iter().map(|r| serde_json::value::RawValue::from_string(r).unwrap()).collect();
    q.apply_run(ui, id, 0, "shop", "db.orders.find()", RunDone { outcome: Ok(outcome(cursor, &[])), page: Some(Ok(page)), total: Some(Ok(120)), elapsed_ms: 3, cap: 1000 });
    assert!(g.get_paged());
    assert_eq!((g.get_page(), g.get_page_count(), g.get_total()), (1, 3, 120));
    assert_eq!(g.get_table_rows().row_count(), 50);
    // "All results to file…" never exports just the loaded page: a paged result streams its whole
    // find / pipeline (skip kept, no metadata sidecar), a fixed `.limit(5)` exports its 5 rows.
    let c = ui.global::<crate::CollUi>();
    let e = ui.global::<crate::ExportUi>();
    let page = || -> Vec<lumio_core::bson_json::RawDoc> { rows(50).into_iter().map(|r| serde_json::value::RawValue::from_string(r).unwrap()).collect() };
    let agg = ResultDisplay::CursorQuery { cursor_kind: "agg".into(), db: "shop".into(), coll: "orders".into(), query: "[]".into(), sort: None, projection: None, base_skip: 0, fixed_limit: None };
    q.apply_run(ui, id, 0, "shop", "db.orders.aggregate([])", RunDone { outcome: Ok(outcome(agg, &[])), page: Some(Ok(page())), total: Some(Ok(120)), elapsed_ms: 3, cap: 1000 });
    assert_eq!((g.get_total(), g.get_table_rows().row_count()), (120, 50));
    q.grid_action(id, 0, lumio_grid::GridAction::ContextMenu { row: 0, path: None, x: 0.0, y: 0.0 });
    c.invoke_menu_action("export_all".into());
    assert_eq!(e.get_summary(), "Export 120 selected documents", "the whole result, not the loaded page");
    assert!(!e.get_memory() && e.get_no_metadata());
    assert_eq!(e.get_file(), "orders.json");
    e.invoke_close();
    let skipped = ResultDisplay::CursorQuery { cursor_kind: "find".into(), db: "shop".into(), coll: "orders".into(), query: "{}".into(), sort: None, projection: Some(r#"{"status":1}"#.into()), base_skip: 20, fixed_limit: None };
    q.apply_run(ui, id, 0, "shop", "db.orders.find({}, {status: 1}).skip(20)", RunDone { outcome: Ok(outcome(skipped, &[])), page: Some(Ok(page())), total: Some(Ok(120)), elapsed_ms: 3, cap: 1000 });
    q.grid_action(id, 0, lumio_grid::GridAction::ContextMenu { row: 0, path: None, x: 0.0, y: 0.0 });
    c.invoke_menu_action("export_all".into());
    assert_eq!(e.get_summary(), "Export 100 selected documents", "the skipped rows are not exported");
    e.invoke_close();
    let limited = ResultDisplay::CursorQuery { cursor_kind: "find".into(), db: "shop".into(), coll: "orders".into(), query: "{}".into(), sort: None, projection: None, base_skip: 0, fixed_limit: Some(5) };
    let five: Vec<lumio_core::bson_json::RawDoc> = page().into_iter().take(5).collect();
    q.apply_run(ui, id, 0, "shop", "db.orders.find().limit(5)", RunDone { outcome: Ok(outcome(limited, &[])), page: Some(Ok(five)), total: None, elapsed_ms: 3, cap: 1000 });
    q.grid_action(id, 0, lumio_grid::GridAction::ContextMenu { row: 0, path: None, x: 0.0, y: 0.0 });
    c.invoke_menu_action("export_all".into());
    assert_eq!(e.get_summary(), "Export 5 selected documents", "the 5 results, not every match");
    e.invoke_close();
    // A script error is shown with its location.
    let mut o = outcome(ResultDisplay::None, &[]);
    o.error = Some("ReferenceError: x is not defined (line 1, column 1)".into());
    q.apply_run(ui, id, 0, "shop", "x", done(o));
    assert!(g.get_error().arg.contains("line 1, column 1"));
    find(ui, "ReferenceError: x is not defined (line 1, column 1)", AccessibleRole::Text);

    // ---- run settings: the 0.6.0 keys ------------------------------------------------------
    g.set_timeout_text("5000".into());
    g.set_cap_unlimited(true);
    g.invoke_settings_changed();
    assert_eq!(prefs.get("query-timeout-ms").as_deref(), Some("5000"));
    assert_eq!(prefs.get("query-result-cap-unlimited").as_deref(), Some("true"));
    g.set_cap_unlimited(false);
    g.invoke_settings_changed();

    // ---- history panel: rows, load (asks before replacing), open needs the session ----------
    q.command("history");
    assert!(g.get_history_open());
    let history: Vec<_> = g.get_history().iter().collect();
    assert!(history[0].header);
    let first = history.iter().find(|r| !r.header).expect("an entry").clone();
    g.invoke_history_toggle(first.id.clone());
    assert!(g.get_history().iter().any(|r| r.expanded));
    editor::set_text(id, "something else");
    g.invoke_history_load(first.id.clone());
    assert_eq!(g.get_dialog(), "replace");
    g.invoke_dialog_confirm();
    assert_eq!(editor::text(id), first.script.as_str());
    g.set_history_errors(true);
    g.invoke_history_changed();
    assert!(g.get_history().iter().filter(|r| !r.header).all(|r| r.error), "errors only");
    g.set_history_errors(false);
    g.invoke_history_changed();
    q.command("history");
    assert!(!g.get_history_open());

    // ---- saved queries panel (SavedQueriesPanel.test.ts), in the sidebar --------------------
    assert!(sh.get_saved_queries_open() && sh.get_saved_queries_height() == 180.0, "defaults_open_with_height_180");
    find(ui, "No saved queries", AccessibleRole::Text); // empty_state

    // ---- save: Ctrl+S = Save as asks for a name, then the tab is associated ---------------
    ctrl_s(ui);
    assert_eq!(g.get_dialog(), "save", "Ctrl+S on a shown query tab saves it");
    g.set_dialog_input("Recent orders".into());
    g.invoke_dialog_confirm();
    assert_eq!(g.get_dialog(), "");
    let title = n.get_work_tabs().row_data(0).unwrap().title;
    assert_eq!((title.key.as_str(), title.arg.as_str()), ("", "Recent orders"), "titled by the saved query's name");
    // header_click_collapses / toggle_flips_and_persists (`saved-queries-open`).
    assert_eq!(g.get_saved().row_count(), 1);
    find(ui, "Saved Queries", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(!sh.get_saved_queries_open());
    assert_eq!(prefs.get("saved-queries-open").as_deref(), Some("false"));
    assert!(ElementQuery::from_root(ui).match_descendants().match_accessible_label("Recent orders").match_accessible_role(AccessibleRole::Button).find_first().is_none(), "no rows while collapsed");
    assert!(sh.invoke_run("view.toggleSavedQueries".into()));
    assert!(sh.get_saved_queries_open());
    assert_eq!(prefs.get("saved-queries-open").as_deref(), Some("true"));
    // height_clamps_80_500_and_persists (`saved-queries-height-px`).
    assert_eq!((sh.invoke_clamp_saved_queries_height(20.0), sh.invoke_clamp_saved_queries_height(900.0)), (80.0, 500.0));
    sh.invoke_saved_queries_resized(900.0);
    assert_eq!(prefs.get("saved-queries-height-px").as_deref(), Some("500"));
    sh.invoke_saved_queries_resized(180.0);
    assert_eq!(g.get_saved().row_count(), 1);
    // Saving again overwrites without asking.
    press(ui, "Save");
    assert_eq!(g.get_dialog(), "");
    // double_click_opens_a_query: a single click does not; activating the row opens a new tab bound to it.
    let saved_id = g.get_saved().row_data(0).unwrap().id;
    g.invoke_saved_click(saved_id);
    assert_eq!(n.get_work_tabs().row_count(), 1);
    // (The testing backend does not deliver a double-click gesture: the row's activation is driven.)
    find(ui, "Recent orders", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(n.get_work_tabs().row_count(), 2);
    assert_eq!(g.get_seq(), 2);
    n.invoke_close_work(id_at(1) as i32);
    assert_eq!(n.get_active_work(), 0);
    // Drag-and-drop move: onto a folder row = into it; elsewhere = back to the root.
    press(ui, "New folder"); // plus_creates_a_root_folder
    assert_eq!(g.get_dialog(), "name");
    g.set_dialog_input("Reports".into());
    g.invoke_dialog_confirm();
    let saved_rows: Vec<_> = g.get_saved().iter().collect();
    let folder_row = saved_rows.iter().position(|r| r.folder).expect("folder row") as i32;
    g.invoke_saved_move(saved_id, folder_row);
    let moved = g.get_saved().iter().find(|r| r.id == saved_id).expect("still listed");
    assert_eq!(moved.depth, 1, "inside the folder (which opened)");
    g.invoke_saved_move(saved_id, -1);
    assert_eq!(g.get_saved().iter().find(|r| r.id == saved_id).unwrap().depth, 0, "back at the root");

    // ---- builder: aggregate() as cards, edits rewrite the script ---------------------------
    editor::set_text(id, "db.getCollection(\"orders\").aggregate([\n  { \"$match\": { \"status\": \"x\" } }\n])");
    assert!(g.get_can_builder());
    g.invoke_set_mode("builder".into());
    assert_eq!(g.get_mode(), "builder");
    assert_eq!(g.get_stages().row_count(), 1);
    g.invoke_stage_add("$limit".into());
    assert_eq!(g.get_stages().row_count(), 2);
    assert!(editor::text(id).contains("$limit"), "{}", editor::text(id));
    find(ui, "$limit", AccessibleRole::Groupbox);
    // The card buttons send their own actions (a mix-up with their icon paths compiles fine).
    press(ui, "Duplicate stage");
    assert_eq!(g.get_stages().row_count(), 3, "Duplicate adds a card");
    press(ui, "Cut");
    assert_eq!((g.get_stages().row_count(), g.get_has_stage_clipboard()), (2, true), "Cut removes a card into the clipboard");
    press(ui, "Paste");
    assert_eq!(g.get_stages().row_count(), 3, "Paste puts it back");
    // Preview of a card replaces the result until "Show full result".
    q.apply_run(ui, id, 0, "shop", "db.orders.aggregate([])", done(outcome(ResultDisplay::Docs { rows: rows(4) }, &[])));
    q.show_preview(id, rows(2), 1, 2);
    assert_eq!((g.get_preview_stage(), g.get_preview_of()), (1, 2));
    assert_eq!(g.get_table_rows().row_count(), 2);
    g.invoke_preview_back();
    assert_eq!(g.get_preview_stage(), 0);
    assert_eq!(g.get_table_rows().row_count(), 4, "the run's own result is back");
    g.invoke_set_mode("script".into());

    // ---- builder forms: $group of the selected card, counts, templates, clipboard ----------
    editor::set_text(id, "db.getCollection(\"orders\").aggregate([{ \"$group\": { \"_id\": \"$city\", \"n\": { \"$sum\": 1 } } }])");
    g.invoke_set_mode("builder".into());
    assert_eq!(g.get_builder_coll(), "orders");
    assert_eq!(g.get_stages().row_data(0).unwrap().count.key, "builder_counting", "every card counts");
    g.invoke_stage_select(0);
    assert_eq!(g.get_form_stage(), 0);
    let kinds: Vec<String> = g.get_form_rows().iter().map(|r| r.kind.to_string()).collect();
    assert_eq!(kinds, ["by", "acc"]);
    find(ui, "Group by 1", AccessibleRole::Combobox);
    g.invoke_form_add("acc".into());
    assert_eq!(g.get_form_rows().row_count(), 3, "the new calculation shows while its field is empty");
    assert!(!editor::text(id).contains("sum_"), "not written before it is valid: {}", editor::text(id));
    g.invoke_form_edit(2, "a".into(), "price".into());
    assert!(editor::text(id).contains("\"sum_\"") && editor::text(id).contains("\"$price\""), "{}", editor::text(id));
    g.invoke_form_edit(0, "check".into(), "true".into());
    assert!(editor::text(id).contains("\"_id\": null"), "{}", editor::text(id));
    // Templates ask their questions first.
    g.invoke_stage_template(1);
    assert_eq!(g.get_tpl_picked(), 1);
    assert_eq!(g.get_tpl_questions().row_count(), 2);
    assert!(!g.get_tpl_ready());
    g.invoke_tpl_edit(0, "city".into());
    assert!(g.get_tpl_ready());
    g.invoke_tpl_apply();
    assert_eq!((g.get_tpl_picked(), g.get_stages().row_count()), (-1, 4));
    // Copy pipeline; copy / paste a card.
    g.invoke_copy_pipeline();
    assert!(g.get_pipeline_copied());
    g.invoke_stage_action(0, "copy".into());
    assert!(g.get_has_stage_clipboard());
    g.invoke_stage_action(3, "paste".into());
    assert_eq!(g.get_stages().row_count(), 5);
    assert!(!g.get_pipeline_copied(), "a change resets the Copied label");
    // "Next?" chips follow the last stage; the selected card has an operator picker; Explain.
    let next: Vec<String> = g.get_next_steps().iter().map(|s| s.to_string()).collect();
    assert_eq!(next, ["Sort by n ↓", "Limit 10"], "after the pasted $group");
    g.invoke_next_step(1);
    assert_eq!((g.get_stages().row_count(), g.get_selected_stage()), (6, 5));
    assert!(g.get_next_steps().row_count() == 0, "nothing after $limit");
    g.invoke_stage_select(0); // (cards further down are scrolled out of the accessibility tree)
    find(ui, "Stage type", AccessibleRole::Combobox);
    g.invoke_stage_rename(5, "$skip".into());
    assert_eq!(g.get_stages().row_data(5).unwrap().name, "$skip");
    assert!(editor::text(id).contains("\"$skip\": 10"), "{}", editor::text(id));
    find(ui, "Explain", AccessibleRole::Button);
    g.invoke_set_mode("script".into());

    // ---- templates, compat dialog ----------------------------------------------------------
    editor::set_text(id, "");
    g.invoke_insert_template(0);
    assert!(editor::text(id).starts_with("db.getCollection(\"collection\").find("), "{}", editor::text(id));
    q.command("compat");
    assert_eq!(g.get_dialog(), "compat");
    assert!(g.get_compat_text().starts_with("# mongosh compatibility"));
    g.invoke_dialog_cancel(); // (several "Close" buttons exist in the window)
    assert_eq!(g.get_dialog(), "");

    // ---- workspace snapshot: tabs with their script; a restored tab comes back unrun -------
    let (open, shown) = q.open_tabs();
    assert_eq!(open, vec![("s1".to_string(), "shop".to_string(), editor::text(id))]);
    assert_eq!(shown, Some(0));
    let restored = nav.open_query(Some("s1"), Some("shop"), "db.items.find()", None).expect("restored tab");
    assert_eq!((n.get_work_tabs().row_count(), n.get_active_work()), (2, 1));
    assert_eq!(editor::text(restored), "db.items.find()");
    assert!(!g.get_running(), "nothing is run automatically");
    n.invoke_activate_work(id as i32);
    nav.activate_work(q.find_by_script("s1", "db.items.find()").expect("the restored tab"));
    assert_eq!(n.get_active_work(), 1, "the restored focus goes to the tab holding the script");
    n.invoke_close_work(restored as i32);

    // ---- strip: the destination hides the query tab, its tab shows it again --------------------
    n.invoke_show_destination();
    assert_eq!((n.get_active_work(), n.get_work_kind().as_str()), (-1, ""));
    ctrl_s(ui);
    assert_eq!(g.get_dialog(), "", "Ctrl+S does nothing without a shown query tab");
    n.invoke_activate_work(id as i32);
    assert_eq!(n.get_active_work(), 0);

    // ---- editor_menu_paste_reads_the_clipboard (the paste callback fires): the editor menu's Paste
    // (0.6.0 CodeEditor.paste()) asks the view to paste; `changed paste-seq` then calls the editor's
    // `paste-text()` = its hidden TextInput's `paste()`, the platform clipboard read. Run through the
    // testing backend's clipboard this proved order-dependent here, so only the hop is asserted (last
    // step on this tab: the closing below drops the view before the handler would run).
    let e = ui.global::<crate::QueryEditorUi>();
    let seq = e.get_paste_seq();
    e.invoke_command("menu-paste".into(), 0);
    assert_eq!(e.get_paste_seq(), seq.wrapping_add(1), "menu-paste reaches the view's paste-text");
    n.invoke_close_work(id as i32);
    assert_eq!((n.get_work_tabs().row_count(), n.get_active_work()), (0, -1));
    assert_eq!(editor::text(id), "", "closing releases the editor");
}

/// The query tab's Command log tab shows the shared log (QueryTab.test.ts
/// `command_log_tab_clear_empties_the_shared_log`).
pub fn log_tab_flow(ui: &AppWindow, nav: &Arc<Nav>, server: &Arc<ServerTabs>) {
    let (g, l, n) = (ui.global::<QueryUi>(), ui.global::<CmdLogUi>(), ui.global::<NavUi>());
    let id = nav.open_query(Some("s1"), Some("shop"), "db.orders.find({})", None).expect("query tab");
    let before = l.get_unseen();
    server.cmdlog.record("s1", "db.orders.find()".into(), 4);
    server.cmdlog.after_record(ui);
    assert_eq!(l.get_unseen(), before + 1, "the Result tab is up: the log is off screen");
    find(ui, "Command log", AccessibleRole::Tab).invoke_accessible_default_action();
    assert!(g.get_bottom_log());
    find(ui, "Clear", AccessibleRole::Button); // builds the pane: the log body pushes the entries
    assert_eq!(l.get_unseen(), 0);
    assert!(l.get_rows().row_count() >= 1);
    press(ui, "Clear");
    assert_eq!(l.get_rows().row_count(), 0, "Clear empties the shared log");
    n.invoke_close_work(id as i32);
}

/// Query tab session binding (stores/queryScript.test.ts "session switch gate", QueryTab.test.ts).
pub fn session_switch_flow(ui: &AppWindow, nav: &Arc<Nav>, q: &Arc<QueryTabs>) {
    let (g, n) = (ui.global::<QueryUi>(), ui.global::<NavUi>());
    let tab_session = |id: u64| q.with_tab(id, |t| t.session.clone()).unwrap();
    let pending = || super::lock(&q.st).pending_switch.clone().map(|p| p.to);

    // No database anywhere: asks for one first.
    nav.session_opened("s3", false);
    nav.session_connected("s3");
    nav.open_query(Some("s3"), Some(""), "db.a.find()", None).expect("query tab");
    q.run(super::RunKind::All, None);
    assert_eq!(g.get_error().key, "query_tab_select_db_first");
    assert_eq!(g.get_db_label(), "");
    nav.session_closed("s3");
    assert_eq!(n.get_work_tabs().row_count(), 0, "closing the session closed its tab");

    nav.focus_session("s1");
    let id = nav.open_query(Some("s1"), Some("shop"), "db.orders.find({})", None).expect("query tab");
    let editor_text = editor::text(id);

    // own_session_runs_immediately: the intended session is the tab's own.
    q.run(super::RunKind::All, Some("s1".into()));
    assert_eq!((g.get_dialog().as_str(), g.get_error().key.as_str()), ("", "app_query_session_closed"), "got as far as the run");
    assert_eq!(pending(), None::<String>);

    // Focusing another session re-binds the strip's tab, not the store (Review Focus 4).
    nav.focus_session("s2");
    assert_eq!(q.intended_session(id).as_deref(), Some("s2"));
    assert_eq!(tab_session(id), "s1");

    // run_on_a_rebound_tab_asks_before_switching_session: nothing runs, from / to recorded.
    q.with_tab(id, |t| t.error = None);
    press(ui, "Run query");
    assert_eq!(g.get_dialog(), "switch-session");
    assert_eq!((g.get_dialog_text().as_str(), g.get_dialog_text2().as_str()), ("s1", "s2"), "labels fall back to the ids");
    assert_eq!(pending().as_deref(), Some("s2"));
    assert_eq!((g.get_error().key.as_str(), g.get_running()), ("", false), "no run was started");
    assert_eq!(tab_session(id), "s1", "not rebound yet");
    find(ui, "Switch session before running?", AccessibleRole::Text);

    // cancel_switch_neither_runs_nor_rebinds
    press(ui, "Cancel");
    assert_eq!((g.get_dialog().as_str(), pending()), ("", None::<String>));
    assert_eq!((tab_session(id).as_str(), g.get_error().key.as_str()), ("s1", ""));

    // run_selection_gates_the_same_way / explain_gates_before_running (no plan yet: it must run first)
    q.run(super::RunKind::Selection, q.intended_session(id));
    assert_eq!(g.get_dialog(), "switch-session");
    g.invoke_dialog_cancel();
    press(ui, "Explain");
    assert_eq!((g.get_dialog().as_str(), pending()), ("switch-session", Some("s2".to_string())));
    g.invoke_dialog_cancel();
    assert_eq!(q.with_tab(id, |t| t.explain.after_run), Some(false), "a cancelled switch does not explain later");
    // explain_gates_even_with_a_plan_at_hand (0.6.0 explainAfterRun guards first): no plan request, nothing shown.
    q.with_tab(id, |t| {
        t.explain.hint = Some(ExplainHint { cursor_kind: "find".into(), db: "shop".into(), coll: "orders".into(), query: "{}".into(), sort: None, projection: None, skip: 0, limit: None });
        t.view = super::View::Grid;
    });
    press(ui, "Explain");
    assert_eq!((g.get_dialog().as_str(), pending()), ("switch-session", Some("s2".to_string())));
    assert_eq!(q.with_tab(id, |t| (t.view, t.explain.loading)), Some((super::View::Grid, false)));
    g.invoke_dialog_cancel();
    q.with_tab(id, |t| t.explain.hint = None);

    // confirm_switch_rebinds_and_runs_on_the_new_session, title_row_run_uses_the_current_db_and_session:
    // the run goes to the session the strip shows with the database selected there.
    nav.select_database("s2", "analytics");
    n.invoke_activate_work(id as i32);
    assert_eq!(g.get_db_label(), "analytics", "currentDb follows the focused session's selection");
    press(ui, "Run query");
    assert_eq!(g.get_dialog(), "switch-session");
    g.invoke_dialog_confirm();
    assert_eq!((g.get_dialog().as_str(), pending()), ("", None::<String>));
    assert_eq!(tab_session(id), "s2");
    assert_eq!(q.with_tab(id, |t| t.db.clone()).as_deref(), Some("analytics"));
    assert_eq!(g.get_error().key, "app_query_session_closed", "the run went ahead on the new session");

    // rebind_session_updates_the_tab
    q.rebind_session(id, "s1");
    assert_eq!(tab_session(id), "s1");

    // confirm_run_aborts_when_the_session_changed_meanwhile
    nav.focus_session("s1");
    editor::set_text(id, "db.orders.deleteMany({ status: 'old' })");
    q.run(super::RunKind::All, Some("s1".into()));
    assert_eq!(g.get_dialog(), "destructive");
    q.rebind_session(id, "s2");
    q.with_tab(id, |t| t.error = None);
    g.invoke_dialog_confirm();
    assert_eq!(g.get_error().key, "script_confirm_session_changed");
    assert!(!g.get_running());

    // A rebound tab on a session with no database selected: "select a database first", nothing executes
    // (never the tab's old database, which may name another server's).
    editor::set_text(id, &editor_text);
    nav.session_opened("s4", false);
    nav.session_connected("s4");
    nav.activate_work(id);
    nav.focus_session("s4");
    assert_eq!(q.intended_session(id).as_deref(), Some("s4"));
    assert_eq!(g.get_db_label(), "", "no database selected on s4");
    q.with_tab(id, |t| t.error = None);
    press(ui, "Run query");
    assert_eq!(g.get_dialog(), "switch-session");
    g.invoke_dialog_confirm();
    assert_eq!(tab_session(id), "s4");
    assert_eq!((g.get_error().key.as_str(), g.get_running()), ("query_tab_select_db_first", false));
    nav.session_closed("s4");
    nav.focus_session("s1");
    assert_eq!(n.get_work_tabs().row_count(), 0);
}

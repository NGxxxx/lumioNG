//! Headless behaviour of the query tabs, run from `crate::ui_tests` (one Slint platform per process).
//! No MongoDB and no event loop: runs, pages and explains never come back by themselves, so their
//! results are handed in with `apply_run` / `apply_explain` (the functions the async completions
//! call), and the synchronous paths are driven through the window.

use std::sync::Arc;

use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery};
use lumio_core::script::outcome::{ConsoleEntry, ExplainHint, Provenance, ResultDisplay, ScriptOutcome};
use slint::{ComponentHandle, Model};

use super::{editor, QueryTabs, RunDone};
use crate::prefs::Prefs;
use crate::{AppWindow, QueryUi};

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
        capped: false,
        error: None,
        explain_hint: None,
    }
}

fn done(o: ScriptOutcome) -> RunDone {
    RunDone { outcome: Ok(o), page: None, total: None, elapsed_ms: 12 }
}

fn rows(n: usize) -> Vec<String> {
    (0..n).map(|i| format!(r#"{{"_id":{{"$numberInt":"{i}"}},"status":"s{i}"}}"#)).collect()
}

const COLLSCAN: &str = r#"{"queryPlanner":{"winningPlan":{"stage":"COLLSCAN"}},"executionStats":{"executionTimeMillis":9,"totalDocsExamined":5000,"nReturned":3,"executionStages":{"stage":"COLLSCAN","nReturned":3,"docsExamined":5000,"executionTimeMillisEstimate":9}}}"#;

pub fn query_tab_flow(ui: &AppWindow, q: &Arc<QueryTabs>, prefs: &Arc<Prefs>) {
    let g = ui.global::<QueryUi>();
    assert_eq!(g.get_tabs().row_count(), 0);

    // ---- open: the tab covers the content, its editor holds the statement ------------------
    let id = q.open("s1", "shop", "db.orders.find({})", None);
    assert_eq!((g.get_active(), g.get_seq(), g.get_db().as_str()), (0, 1, "shop"));
    assert_eq!(editor::text(id), "db.orders.find({})");
    assert!(!g.get_can_builder(), "find() has no builder");
    find(ui, "Query #1", AccessibleRole::Tab);

    // ---- Format: the real formatter's output applied as one edit; stale results are dropped ----
    let src = editor::text(id);
    let formatted = lumio_core::script::format::beautify("db.orders.find({a:1})").unwrap();
    assert!(!super::apply_format(id, "db.other.find()", &formatted), "the text changed meanwhile");
    assert!(!super::apply_format(id, &src, &src), "unchanged text is not rewritten");
    editor::set_text(id, "db.orders.find({a:1})");
    assert!(super::apply_format(id, "db.orders.find({a:1})", &formatted));
    assert_eq!(editor::text(id), "db.orders.find({\n  a: 1\n})");
    editor::set_text(id, &src);

    // ---- run on a session that is not connected: an error, nothing runs --------------------
    press(ui, "Run query");
    assert_eq!(g.get_error().key, "app_query_session_closed");
    assert!(!g.get_running());

    // ---- confirm gates ---------------------------------------------------------------------
    editor::set_text(id, "db.orders.deleteMany({ status: 'old' })");
    q.run(super::RunKind::All);
    assert_eq!(g.get_dialog(), "destructive");
    assert!(g.get_dialog_text().contains("deleteMany"), "{}", g.get_dialog_text());
    press(ui, "Cancel");
    assert_eq!(g.get_dialog(), "");
    editor::set_text(id, "db.orders.drop()");
    q.run(super::RunKind::All);
    assert_eq!(g.get_dialog(), "critical");
    g.set_dialog_input("nope".into());
    g.invoke_dialog_confirm();
    assert_eq!(g.get_dialog(), "critical", "the typed name must match");
    g.invoke_dialog_cancel();
    // No database: asks for one first.
    g.invoke_set_db("".into());
    q.run(super::RunKind::All);
    assert_eq!(g.get_error().key, "query_tab_select_db_first");
    g.invoke_set_db("shop".into());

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
    let menu: Vec<String> = c.get_menu().iter().map(|r| r.id.to_string()).collect();
    for item in ["peek", "open", "follow", "refresh", "copy_value", "copy_id", "copy_json", "copy_csv", "export_sel", "export_all", "delete"] {
        assert!(menu.contains(&item.to_string()), "{item} in {menu:?}");
    }
    ui.set_status(crate::Msg::default());
    c.invoke_menu_action("copy_csv".into());
    assert_eq!(ui.get_status().key, "about_dialog_copied", "the query's handler got the click");
    q.grid_action(id, 0, lumio_grid::GridAction::Peek { row: 1, edit: false });
    assert!(g.get_peek().open, "Quick look opens the results' drawer");
    g.invoke_peek_action("close".into());
    assert!(!g.get_peek().open);
    // Edit cell (ruling 220): the shared edit dialog, written at once on Save.
    q.grid_action(id, 0, lumio_grid::GridAction::ContextMenu { row: 1, path: Some("status".into()), x: 0.0, y: 0.0 });
    assert!(c.get_menu().iter().any(|r| r.id == "edit" && r.enabled));
    c.invoke_menu_action("edit".into());
    assert!(c.get_edit_open());
    assert_eq!((c.get_edit_path().as_str(), c.get_edit_text().as_str()), ("status", "s1"));
    c.invoke_edit_commit("done".into());
    assert!(!c.get_edit_open(), "a valid value closes the dialog (the write runs in the background)");
    q.grid_action(id, 0, lumio_grid::GridAction::EditCell { row: 1, path: "_id".into() });
    assert!(!c.get_edit_open(), "_id is not editable");
    // Tree view: "Expand full depth" (0.6.0 scriptResultGrid).
    q.grid_action(id, 1, lumio_grid::GridAction::ContextMenu { row: 0, path: None, x: 0.0, y: 0.0 });
    assert!(c.get_menu().iter().any(|r| r.id == "expand_full"));
    // Mod+F / "/" in the result grid focuses its quick search.
    let seq = g.get_search_focus_seq();
    q.grid_action(id, 0, lumio_grid::GridAction::FocusSearch);
    assert_eq!(g.get_search_focus_seq(), seq + 1);
    // Results without a source collection export the loaded rows (ruling 222).
    let mut o = outcome(ResultDisplay::Docs { rows: rows(2) }, &[]);
    o.provenance = None;
    q.apply_run(ui, id, 0, "shop", "db.orders.aggregate([])", done(o));
    q.grid_action(id, 0, lumio_grid::GridAction::ContextMenu { row: 0, path: None, x: 0.0, y: 0.0 });
    assert!(c.get_menu().iter().any(|r| r.id == "export_all" && r.enabled));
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
    q.apply_run(ui, id, 0, "shop", "db.orders.find()", RunDone { outcome: Ok(outcome(cursor, &[])), page: Some(Ok(page)), total: Some(Ok(120)), elapsed_ms: 3 });
    assert!(g.get_paged());
    assert_eq!((g.get_page(), g.get_page_count(), g.get_total()), (1, 3, 120));
    assert_eq!(g.get_table_rows().row_count(), 50);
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

    // ---- save: Ctrl+S = Save as asks for a name, then the tab is associated ---------------
    ctrl_s(ui);
    assert_eq!(g.get_dialog(), "save", "Ctrl+S on a shown query tab saves it");
    g.set_dialog_input("Recent orders".into());
    g.invoke_dialog_confirm();
    assert_eq!(g.get_dialog(), "");
    assert!(g.get_tabs().row_data(0).unwrap().title.contains("Recent orders"));
    // The saved-queries panel: open by default, toggled and remembered (0.6.0 `saved-queries-open`).
    assert!(g.get_saved_open(), "open while `saved-queries-open` is not \"false\"");
    q.command("saved");
    assert!(!g.get_saved_open());
    assert_eq!(prefs.get("saved-queries-open").as_deref(), Some("false"));
    q.command("saved");
    assert!(g.get_saved_open());
    assert_eq!(prefs.get("saved-queries-open").as_deref(), Some("true"));
    assert_eq!(g.get_saved().row_count(), 1);
    // Saving again overwrites without asking.
    press(ui, "Save");
    assert_eq!(g.get_dialog(), "");
    // Open from the panel: a new tab bound to the saved query.
    let saved_id = g.get_saved().row_data(0).unwrap().id;
    g.invoke_saved_click(saved_id);
    assert_eq!(g.get_tabs().row_count(), 2);
    assert_eq!(g.get_seq(), 2);
    g.invoke_close(1);
    assert_eq!(g.get_active(), 0);
    // Drag-and-drop move: onto a folder row = into it; elsewhere = back to the root.
    g.invoke_saved_action(-1, "new-folder".into());
    g.set_dialog_input("Reports".into());
    g.invoke_dialog_confirm();
    let saved_rows: Vec<_> = g.get_saved().iter().collect();
    let folder_row = saved_rows.iter().position(|r| r.folder).expect("folder row") as i32;
    g.invoke_saved_move(saved_id, folder_row);
    let moved = g.get_saved().iter().find(|r| r.id == saved_id).expect("still listed");
    assert_eq!(moved.depth, 1, "inside the folder (which opened)");
    g.invoke_saved_move(saved_id, -1);
    assert_eq!(g.get_saved().iter().find(|r| r.id == saved_id).unwrap().depth, 0, "back at the root");
    q.command("saved");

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
    let restored = q.restore("s1", Some("shop"), "db.items.find()");
    assert_eq!((g.get_tabs().row_count(), g.get_active()), (2, 1));
    assert_eq!(editor::text(restored), "db.items.find()");
    assert!(!g.get_running(), "nothing is run automatically");
    g.invoke_select(0);
    q.show_restored("s1", "db.items.find()");
    assert_eq!(g.get_active(), 1, "the restored focus goes to the tab holding the script");
    g.invoke_close(1);

    // ---- strip: another kind of tab hides the query tab, selecting it shows it again --------
    g.invoke_deactivate();
    assert_eq!(g.get_active(), -1);
    ctrl_s(ui);
    assert_eq!(g.get_dialog(), "", "Ctrl+S does nothing without a shown query tab");
    g.invoke_select(0);
    assert_eq!(g.get_active(), 0);
    g.invoke_close(0);
    assert_eq!((g.get_tabs().row_count(), g.get_active()), (0, -1));
}

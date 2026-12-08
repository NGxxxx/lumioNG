//! Headless behaviour tests of the window with Slint's testing backend (nothing is shown on screen).
//! One `#[test]` only: the platform can be initialised once per process. Widgets are found by their
//! accessible label (the English `@tr` text) and driven like a screen reader would.
//!
//! No event loop runs, so async completions (`Bridge::run`) never come back: the tests cover the
//! synchronous paths (validation, paste-to-fill, list filtering, selection, duplicate).

use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery};
use lumio_core::registry::SavedConnection;
use lumio_core::{Core, Paths, Sink};
use slint::{ComponentHandle, Model};

use crate::bridge::Bridge;
use crate::controllers::{collection_tabs::CollectionTabs, connections::Connections, palette::Palette, sessions::Sessions, shell, toasts, vault::Vault};
use crate::{AppWindow, ConnUi, SessionsUi, ShellUi};

fn saved(id: u32, label: &str, host: &str, last: Option<i64>) -> SavedConnection {
    serde_json::from_value(serde_json::json!({ "id": id, "label": label, "host": host, "port": 27017, "lastConnectedAt": last, "environment": "prod" })).unwrap()
}

fn find(ui: &AppWindow, label: &str, role: AccessibleRole) -> ElementHandle {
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

fn find_all(ui: &AppWindow, label: &str, role: AccessibleRole) -> Vec<ElementHandle> {
    ElementQuery::from_root(ui).match_descendants().match_accessible_label(label).match_accessible_role(role).find_all()
}

/// The title bar laid over Slint's MenuBar row (ruling 360). The testing backend has no native menu
/// bar, so the row is drawn; OS window moves and resize edges cannot be exercised headless.
fn title_bar_behaviour(ui: &AppWindow) {
    let sh = ui.global::<ShellUi>();
    let menus: Vec<_> = ElementHandle::find_by_element_type_name(ui, "MenuBarItem").collect();
    assert_eq!(menus.len(), 6, "File, View, Query, Go to, Tools, Help");
    let row_height = menus[0].size().height;
    let menus_end = menus.iter().map(|m| m.absolute_position().x + m.size().width).fold(0.0, f32::max);
    // The drag area starts where the measured menus end: not over them, no dead gap.
    let drag = ElementHandle::find_by_element_type_name(ui, "WindowMoveArea").next().expect("title bar drag area");
    let (start, top) = (drag.absolute_position().x, drag.absolute_position().y);
    assert!((start - menus_end).abs() < 1.0, "drag area at {start}, menus end at {menus_end}");
    assert!(top.abs() < 1.0 && (drag.size().height - row_height).abs() < 1.0, "the bar is the menu row");
    // Its widgets take clicks in that row.
    let pill = button(ui, "Search or run command");
    assert!(pill.absolute_position().y < row_height);
    pill.mock_single_click(slint::platform::PointerEventButton::Left);
    assert_eq!(sh.get_modal(), "palette");
    sh.set_modal("".into());
    // Maximize / restore: the label follows the state.
    let was = ui.window().is_maximized();
    button(ui, if was { "Restore Down" } else { "Maximize" }).invoke_accessible_default_action();
    assert_eq!(sh.get_maximized(), !was);
    assert!(!find_all(ui, if was { "Maximize" } else { "Restore Down" }, AccessibleRole::Button).is_empty());
    assert!(find_all(ui, if was { "Restore Down" } else { "Maximize" }, AccessibleRole::Button).is_empty());
    sh.invoke_toggle_maximize();
    assert_eq!(sh.get_maximized(), was);
    assert!(!find_all(ui, "Minimize", AccessibleRole::Button).is_empty());
}

fn input(ui: &AppWindow, label: &str) -> ElementHandle {
    find(ui, label, AccessibleRole::TextInput)
}

fn button(ui: &AppWindow, label: &str) -> ElementHandle {
    find(ui, label, AccessibleRole::Button)
}

fn raw_docs(n: usize) -> Vec<lumio_core::bson_json::RawDoc> {
    (0..n)
        .map(|i| serde_json::value::RawValue::from_string(format!(r#"{{"_id":{{"$numberInt":"{i}"}},"name":"n{i}","at":{{"$date":{{"$numberLong":"0"}}}}}}"#)).unwrap())
        .collect()
}

/// Sort editor / fields chooser popovers (ruling 225), Mod+F (ruling 227), the Tree view's "Expand
/// full depth" and the reference menu's filter (ruling 224) on the shown collection tab.
fn toolbar_popovers_behaviour(ui: &AppWindow, tabs: &std::sync::Arc<CollectionTabs>) {
    use crate::controllers::grid_bridge::{self as gb, View};
    use crate::CollUi;
    use lumio_grid::GridAction;

    let c = ui.global::<CollUi>();
    // Sort: "+ Add field", reverse, clear — each reloads at once.
    c.invoke_sort_op("add".into(), "name".into());
    assert_eq!(c.get_sort_summary(), " name▲");
    assert_eq!(c.get_sort_keys().row_count(), 1);
    assert!(!c.get_sort_fields().iter().any(|f| f == "name"), "a sorted field is not offered again");
    c.invoke_sort_op("reverse".into(), "name".into());
    assert_eq!(c.get_sort_summary(), " name▼");
    c.invoke_sort_op("clear".into(), "".into());
    assert_eq!(c.get_sort_summary(), "");
    // Fields: untick `name`, Apply → hidden (left out by the server); `_id` stays locked.
    c.invoke_fields_open();
    let choices: Vec<_> = c.get_field_choices().iter().collect();
    assert_eq!(choices[0].path, "_id");
    assert!(choices[0].locked && choices.iter().all(|f| f.shown));
    assert!(c.get_fields_all_checked());
    c.invoke_fields_toggle("name".into());
    assert!(!c.get_fields_all_checked() && c.get_fields_some());
    c.invoke_fields_apply();
    assert!(gb::table_layout(1).is_some_and(|l| l.hidden == vec!["name".to_string()]));
    c.invoke_fields_open();
    c.invoke_fields_all_toggle(true);
    c.invoke_fields_apply();
    assert!(gb::table_layout(1).is_some_and(|l| l.hidden.is_empty()));
    // Mod+F on a shown collection tab focuses the quick search.
    let seq = c.get_search_focus_seq();
    assert!(ui.global::<ShellUi>().invoke_global_key("f".into(), true, false, false, false));
    assert_eq!(c.get_search_focus_seq(), seq + 1);
    tabs.grid_action(1, View::Table, GridAction::FocusSearch);
    assert_eq!(c.get_search_focus_seq(), seq + 2);
    // Tree view row menu: "Expand full depth".
    tabs.grid_action(1, View::Tree, GridAction::ContextMenu { row: 0, path: None, x: 0.0, y: 0.0 });
    assert!(c.get_menu().iter().any(|r| r.id == "expand_full"));
    assert!(!c.get_menu_filter_shown());
    c.invoke_menu_action("expand_full".into());
}

/// A collection tab with a page delivered by hand (no event loop, no server): grid models, pager,
/// view switcher, header sort + layout persistence, copy through the grid menu.
fn collection_tab_behaviour(ui: &AppWindow, tabs: &std::sync::Arc<CollectionTabs>, prefs: &std::sync::Arc<crate::prefs::Prefs>) {
    use crate::controllers::collection_query::PageResult;
    use crate::controllers::grid_layout::{load_layout, LAYOUT_KEY};
    use crate::CollUi;
    use lumio_grid::GridAction;

    let c = ui.global::<CollUi>();
    tabs.open("s1".into(), None, "shop".into(), "orders".into());
    assert_eq!(ui.get_current_tab(), 1);
    assert!(c.get_busy(), "first page is loading");
    // The first load (generation 1) answers: 120 documents in total, 50 on this page.
    // LoadingState: the placeholder covers the empty grid until the first page arrives.
    assert!(c.get_first_loading());
    tabs.apply(ui, 1, 1, Some(Ok(120)), Ok(PageResult { docs: raw_docs(50), used_skip: 0, loaded: None }), 7);
    assert!(!c.get_busy());
    assert!(!c.get_first_loading());
    assert_eq!(ui.get_table_rows().row_count(), 50);
    assert_eq!((c.get_page(), c.get_page_count(), c.get_total(), c.get_page_size()), (1, 3, 120, 50));
    assert_eq!(c.get_query_time(), "7 ms");
    let titles: Vec<String> = ui.get_table_header().iter().map(|h| h.5.to_string()).collect();
    assert!(titles.contains(&"_id".to_string()) && titles.contains(&"name".to_string()), "{titles:?}");

    // View switcher: Tree and JSON get the same page.
    find(ui, "Tree", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(c.get_view(), 1);
    assert_eq!(ui.get_tree_rows().row_count(), 50, "one collapsed row per document");
    find(ui, "JSON", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(ui.get_json_rows().row_count(), 50);
    find(ui, "Grid", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(c.get_view(), 0);

    // Header sort: re-queries from page 1 and remembers the sort in the 0.6.0 layout entry.
    tabs.grid_action(1, crate::controllers::grid_bridge::View::Table, GridAction::Sort(vec![lumio_domain::grid::SortKey::desc("name")]));
    assert!(c.get_busy());
    let saved = load_layout(prefs.get(LAYOUT_KEY).as_deref(), "s1/shop/orders").expect("layout saved");
    assert_eq!(saved.sort, vec![lumio_domain::grid::SortKey::desc("name")]);
    assert_eq!(saved.mode, "grid");

    // Copy through the row menu → clipboard helper + status.
    tabs.grid_action(1, crate::controllers::grid_bridge::View::Table, GridAction::ContextMenu { row: 3, path: Some("name".into()), x: 10.0, y: 10.0 });
    assert!(c.get_menu().iter().any(|r| r.id == "copy_value"));
    c.invoke_menu_action("copy_value".into());
    assert_eq!(ui.get_status().key, "about_dialog_copied");

    // ---- toolbar ----
    // The sort field follows the header sort.
    assert_eq!(c.get_sort_text(), r#"{"name":-1}"#);
    // Quick search narrows the loaded rows (n1, n10…n19).
    input(ui, "Search…").set_accessible_value("^n1");
    assert_eq!(ui.get_table_rows().row_count(), 11);
    input(ui, "Search…").set_accessible_value("(");
    assert!(c.get_search_invalid());
    assert_eq!(ui.get_table_rows().row_count(), 50, "an invalid pattern shows every row");
    input(ui, "Search…").set_accessible_value("");
    // An invalid sort draft (no text field since r225; presets / Run still read it) is reported
    // under the toolbar and nothing runs.
    c.invoke_draft_changed("sort".into(), "{name: 2}".into());
    c.invoke_run();
    assert_eq!(c.get_toolbar_error().key, "app_sort_invalid");
    // A valid filter (mongosh syntax) runs from page 1, shows as a chip and lands in the history.
    c.invoke_draft_changed("sort".into(), "".into());
    // The filter starts as conditions; "{ }" switches to the JSON text field.
    button(ui, "Edit as JSON").invoke_accessible_default_action();
    assert_eq!(c.get_filter_mode(), 1);
    input(ui, "Filter, e.g. {status: \"shipped\"}").set_accessible_value("{name: 'n3'}");
    c.invoke_run();
    assert_eq!(c.get_toolbar_error().key, "");
    assert!(c.get_busy());
    let chips: Vec<_> = c.get_chips().iter().collect();
    assert_eq!(chips.len(), 1);
    assert_eq!((chips[0].field.as_str(), chips[0].op.key.as_str(), chips[0].value.as_str()), ("name", "chip_op_is", "n3"));
    let history = crate::controllers::collection_toolbar::load_history(prefs.get("lumio.filterHistory.v1").as_deref(), "s1/shop/orders");
    assert_eq!(history.len(), 1);
    // Back to conditions ("≡"); removing the chip runs without a filter.
    button(ui, "Edit as conditions").invoke_accessible_default_action();
    assert_eq!(c.get_filter_mode(), 0);
    c.invoke_remove_chip(0);
    assert_eq!(c.get_chips().row_count(), 0);
    assert_eq!(c.get_filter_text(), "");
    // View presets: save, then listed in the Views menu.
    c.invoke_save_view("Mine".into());
    c.invoke_open_views(0.0, 0.0);
    assert!(c.get_menu().iter().any(|r| r.id == "view:0" && r.label.arg == "Mine"));
    toolbar_popovers_behaviour(ui, tabs);

    // ---- editing ----
    use crate::controllers::grid_bridge::{self as gb, View};
    tabs.grid_action(1, View::Table, GridAction::EditCell { row: 2, path: "name".into() });
    assert!(c.get_edit_open());
    assert_eq!(c.get_edit_text(), "n2");
    input(ui, "name").set_accessible_value("renamed");
    button(ui, "Save").invoke_accessible_default_action();
    assert!(!c.get_edit_open());
    assert_eq!(c.get_pending_count(), 1);
    let cells: Vec<_> = ui.get_table_rows().row_data(2).unwrap().iter().collect();
    assert!(cells.iter().any(|cell| cell.6 == "renamed" && cell.3), "the staged value is drawn with the pending mark");
    // Discard asks first (0.6.0 PendingEditsBar). The page load started by the last Run never
    // answers here (no event loop): clear `busy` so the bar's buttons are enabled.
    c.set_busy(false);
    button(ui, "Discard").invoke_accessible_default_action();
    assert!(c.get_discard_confirm_open());
    assert_eq!(c.get_pending_count(), 1, "nothing discarded before the confirmation");
    find(ui, "Discard 1 unsaved change? The cell goes back to its stored value.", AccessibleRole::Text);
    c.set_discard_confirm_open(false);
    c.invoke_discard_pending();
    assert_eq!(c.get_pending_count(), 0);
    tabs.grid_action(1, View::Table, GridAction::EditCell { row: 2, path: "_id".into() });
    assert!(!c.get_edit_open(), "_id is not editable");

    // DocPeek follows the document.
    tabs.grid_action(1, View::Table, GridAction::Peek { row: 3, edit: false });
    assert!(c.get_peek_open());
    assert!(c.get_peek_text().contains("\"n3\""));
    drawer_behaviour(ui, tabs, prefs);
    chips_behaviour(ui, tabs, prefs);
    toast_and_undo_behaviour(ui);

    // Delete selected: confirm policy of an unlabeled environment = a plain confirmation.
    gb::select_rows(1, &[4, 5]);
    tabs.grid_action(1, View::Table, GridAction::DeleteSelected);
    assert!(c.get_delete_open());
    assert_eq!(c.get_delete_title().key, "destructive_title_deleteMany");
    assert_eq!(c.get_delete_action().arg, "2");
    assert_eq!(c.get_delete_expected(), "");
    button(ui, "Cancel").invoke_accessible_default_action();
    assert!(!c.get_delete_open());

    // Closing the tab drops its views.
    ui.invoke_close_tab(1);
    assert_eq!(ui.get_current_tab(), 0);
    assert_eq!(crate::controllers::grid_bridge::doc_count(1), 0);
}

/// DocPeek drawer of tab 1 (open on row 3): fields, edit with the change list, discard, pin.
fn drawer_behaviour(ui: &AppWindow, tabs: &std::sync::Arc<CollectionTabs>, prefs: &std::sync::Arc<crate::prefs::Prefs>) {
    use crate::CollUi;
    let c = ui.global::<CollUi>();
    let _ = tabs;
    let p = c.get_peek();
    assert!(p.open && !p.edit);
    assert!(!p.short_id.is_empty());
    let keys: Vec<String> = p.fields.iter().map(|f| f.key.to_string()).collect();
    assert_eq!(keys, ["name", "at"], "_id is in the header, the other fields are listed");
    assert!(p.can_edit, "a document with an _id from the tab's collection can be edited");
    button(ui, "Edit").invoke_accessible_default_action();
    assert!(c.get_peek().edit);
    assert!(c.get_peek_draft().contains("\"n3\""));
    assert!(!c.get_peek().can_save, "no change yet");
    let changed = c.get_peek_draft().replace("\"n3\"", "\"n33\"");
    c.invoke_peek_draft_edited(changed.into());
    let p = c.get_peek();
    assert_eq!(p.changes.row_count(), 1);
    assert!(p.can_save);
    c.invoke_peek_draft_edited("{".into());
    assert_eq!(c.get_peek().draft_error.key, "err_doc_syntax");
    // Closing with unsaved edits asks Save / Discard / Stay.
    c.invoke_peek_action("close".into());
    assert_eq!(c.get_peek().confirm, 1);
    c.invoke_peek_action("confirm-stay".into());
    assert_eq!(c.get_peek().confirm, 0);
    c.invoke_peek_action("discard".into());
    assert!(!c.get_peek().edit);
    // Pin (prefs `peek-pinned`, 0.6.0 key).
    c.invoke_peek_action("pin".into());
    assert!(c.get_peek().pinned);
    assert_eq!(prefs.get("peek-pinned").as_deref(), Some("true"));
    c.invoke_peek_action("unpin".into());
    assert_eq!(prefs.get("peek-pinned").as_deref(), Some("false"));
    c.invoke_peek_action("tab-json".into());
    assert_eq!(c.get_peek().tab, 1);
    c.invoke_peek_action("tab-fields".into());
    // Copy selected as CSV from the row menu.
    tabs.grid_action(1, crate::controllers::grid_bridge::View::Table, lumio_grid::GridAction::ContextMenu { row: 2, path: Some("name".into()), x: 0.0, y: 0.0 });
    assert!(c.get_menu().iter().any(|r| r.id == "copy_csv" && r.label.key == "context_menu_copy_selected_csv"));
    ui.set_status(crate::Msg::default());
    c.invoke_menu_action("copy_csv".into());
    assert_eq!(ui.get_status().key, "about_dialog_copied");
}

/// Filter chips of tab 1: quick syntax, the condition editor, "or", edit, JSON mode, history pins.
fn chips_behaviour(ui: &AppWindow, tabs: &std::sync::Arc<CollectionTabs>, prefs: &std::sync::Arc<crate::prefs::Prefs>) {
    use crate::CollUi;
    let c = ui.global::<CollUi>();
    let _ = tabs;
    assert_eq!(c.get_filter_mode(), 0);
    assert!(c.get_chips_ok());
    // Quick syntax adds a chip and runs.
    c.invoke_quick_accepted("name:n5".into());
    let chips: Vec<_> = c.get_chips().iter().collect();
    assert_eq!(chips.len(), 1);
    assert_eq!((chips[0].field.as_str(), chips[0].op.key.as_str(), chips[0].value.as_str()), ("name", "chip_op_is", "n5"), "text-like values read \"is\"");
    c.invoke_quick_accepted("?!".into());
    assert!(c.get_quick_error());
    c.invoke_quick_edited("".into());
    assert!(!c.get_quick_error());
    // ↓ opens the editor: field suggestions, then the operator / value of the picked field.
    c.invoke_quick_down();
    assert!(c.get_ce_open() && c.get_ce_adding() && c.get_ce_field_open());
    c.invoke_ce_field_edited("na".into());
    assert!(c.get_ce_suggestions().iter().any(|s| s.path == "name"));
    c.invoke_ce_field_accept();
    assert_eq!((c.get_ce_field().as_str(), c.get_ce_op().as_str(), c.get_ce_count()), ("name", "eq", 1));
    assert!(c.get_ce_op_labels().iter().any(|l| l == "is"));
    c.invoke_ce_value_edited(0, "n7".into());
    c.invoke_ce_apply();
    assert!(!c.get_ce_open());
    let chips: Vec<_> = c.get_chips().iter().collect();
    assert_eq!(chips.len(), 2);
    assert!(chips[0].or_next, "two equality chips on one field can be joined");
    c.invoke_join_or(0);
    let chips: Vec<_> = c.get_chips().iter().collect();
    assert_eq!(chips.len(), 1);
    assert_eq!((chips[0].op.key.as_str(), chips[0].value.as_str()), ("chip_op_in", "n5, n7"));
    // Editing a chip opens the editor on it.
    c.invoke_edit_chip(0);
    assert!(c.get_ce_open() && !c.get_ce_adding());
    assert_eq!((c.get_ce_field().as_str(), c.get_ce_count(), c.get_ce_list().as_str()), ("name", 3, "n5, n7"));
    c.invoke_ce_cancel();
    assert!(!c.get_ce_open());
    // JSON mode shows the applied filter as text; back to conditions.
    c.invoke_set_filter_mode(1);
    assert_eq!(c.get_filter_mode(), 1);
    assert!(c.get_filter_text().contains("$in"));
    assert!(c.get_draft_chips_ok());
    c.invoke_set_filter_mode(0);
    // Backspace in the empty quick input removes the last chip.
    c.invoke_quick_backspace();
    assert_eq!(c.get_chips().row_count(), 0);
    // History: condition labels, pin / unpin.
    c.invoke_open_history(0.0, 0.0);
    let rows: Vec<_> = c.get_menu().iter().filter(|r| r.id.starts_with("hist:")).collect();
    assert!(!rows.is_empty());
    assert!(rows.iter().all(|r| r.pin == 1));
    assert!(rows.iter().any(|r| r.label.arg.starts_with("name is n5   ")), "condition labels + age: {:?}", rows.iter().map(|r| r.label.arg.to_string()).collect::<Vec<_>>());
    c.invoke_menu_pin(rows[0].id.clone());
    assert_eq!(c.get_menu().iter().find(|r| r.id == rows[0].id).unwrap().pin, 2, "the reopened menu shows the pin");
    let history = crate::controllers::collection_toolbar::load_history(prefs.get("lumio.filterHistory.v1").as_deref(), "s1/shop/orders");
    assert!(history.iter().any(|e| e.pinned));
}

/// Toast action buttons and the app-wide undo stack.
fn toast_and_undo_behaviour(ui: &AppWindow) {
    use crate::controllers::undo;
    use crate::CollUi;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    let hit = Arc::new(AtomicBool::new(false));
    let h = hit.clone();
    let id = toasts::push_action(ui, crate::ToastLevel::Success, crate::msg::msg("undo_done", &[]), crate::msg::msg("undo_action", &[]), std::time::Duration::from_secs(10), move |_| h.store(true, Ordering::SeqCst));
    assert!(ui.get_toasts().iter().any(|t| t.id == id && t.action.key == "undo_action"));
    find(ui, "Undo", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(hit.load(Ordering::SeqCst), "the action ran");
    assert!(!ui.get_toasts().iter().any(|t| t.id == id), "and the toast is gone");
    // A recorded write offers "Undo" in its toast and the pending bar.
    let u = undo::get().expect("installed by the collection tabs");
    let doc: lumio_domain::doc::Doc = serde_json::from_str(r#"{"_id":1}"#).unwrap();
    u.record("s1", "shop", "orders", lumio_domain::undo::UndoKind::Insert { doc }, true);
    assert!(ui.global::<CollUi>().get_undo_available());
    assert!(ui.get_toasts().iter().any(|t| t.msg.key == "undo_insert" && t.action.key == "undo_action"));
    assert_eq!(u.entries().len(), 1);
}

#[test]
fn connection_ui_behaviour_headless() {
    i_slint_backend_testing::init_no_event_loop();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let root = std::env::temp_dir().join(format!("lumio-app-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let core = Core::new(Paths::rooted_at(&root), Sink::new(|_| {}));

    let ui = AppWindow::new().unwrap();
    ui.window().set_size(slint::LogicalSize::new(1280.0, 800.0));
    ui.show().unwrap();
    toasts::init(&ui);
    let prefs = crate::prefs::Prefs::load(&rt, &core);
    shell::init(&ui, &prefs);
    let b = Bridge::new(rt.handle().clone(), core, ui.as_weak());
    let tabs = CollectionTabs::new(b.clone(), prefs.clone());
    tabs.wire(&ui);
    let vault = Vault::new(b.clone());
    vault.wire(&ui);
    let sessions = Sessions::new(b.clone(), tabs.clone());
    sessions.wire(&ui);
    tabs.set_session_lookup(&sessions);
    let palette = Palette::new(b.clone(), sessions.clone());
    palette.wire(&ui);
    let settings = crate::controllers::settings::Settings::new(b.clone(), prefs.clone(), sessions.clone());
    settings.wire(&ui);
    let commands = crate::controllers::commands::Commands::new(b.clone(), sessions.clone(), tabs.clone(), settings);
    commands.wire(&ui);
    palette.set_links(commands.clone(), prefs.clone());
    let server = crate::controllers::server::ServerTabs::new(b.clone(), sessions.clone(), prefs.clone());
    server.wire(&ui);
    let docs = crate::controllers::docs::Docs::new(b.clone(), sessions.clone());
    docs.wire(&ui);
    tabs.set_links(docs.clone(), server.clone());
    crate::controllers::csfle_settings::CsfleSettings::new(b.clone()).wire(&ui);
    let query = crate::controllers::query::QueryTabs::new(b.clone(), sessions.clone(), prefs.clone());
    query.wire(&ui);
    query.set_links(docs.clone(), tabs.clone());
    let bridge = b.clone();
    let conns = Connections::new(b, sessions.clone(), vault);
    conns.wire(&ui);
    let g = ui.global::<ConnUi>();
    assert_eq!(ui.global::<SessionsUi>().get_session_count(), 0);

    // ---- saved list: recency order, Welcome recent list, filter ------------------------------
    conns.set_list(&ui, vec![saved(1, "Old box", "old.example.com", Some(1)), saved(2, "Orders", "db.orders.io", Some(2)), saved(3, "Never", "n.local", None)]);
    let labels = |m: slint::ModelRc<crate::SavedRow>| m.iter().map(|r| r.label.to_string()).collect::<Vec<_>>();
    assert_eq!(labels(g.get_rows()), ["Orders", "Old box", "Never"], "most recent first, never-connected last");
    assert_eq!(labels(g.get_recent()), ["Orders", "Old box", "Never"]);
    assert_eq!(g.get_recent().row_data(2).unwrap().last.key, "session_manager_last_never");

    g.set_manager_open(true);
    let filter = input(&ui, "Filter sessions");
    filter.set_accessible_value("ORDERS");
    assert_eq!(labels(g.get_rows()), ["Orders"], "label or host, case-insensitive");
    filter.set_accessible_value("example");
    assert_eq!(labels(g.get_rows()), ["Old box"]);
    filter.set_accessible_value("zzz");
    assert_eq!(g.get_rows().row_count(), 0);
    assert!(!g.get_list_empty());
    filter.set_accessible_value("");
    assert_eq!(g.get_rows().row_count(), 3);

    // ---- selecting a row loads it into the form ----------------------------------------------
    find(&ui, "Orders", AccessibleRole::ListItem).invoke_accessible_default_action();
    assert_eq!(g.get_selected_id(), 2);
    assert_eq!(g.get_editing_id(), 2);
    assert_eq!(g.get_form().host, "db.orders.io");
    assert_eq!(g.get_form().environment, "prod");
    assert_eq!(input(&ui, "Hostname / IP:").accessible_value().unwrap(), "db.orders.io", "the field shows the loaded value");

    // ---- Encryption tab (CSFLE builds only; forced on here): settings of the saved connection ----
    let cs = ui.global::<crate::CsfleFormUi>();
    cs.set_available(true);
    find(&ui, "Encryption", AccessibleRole::Tab).invoke_accessible_default_action();
    // Without an event loop the tab's content is built on the first query (its `init` loads).
    let _ = ElementHandle::find_by_accessible_label(&ui, "Decrypt on read").count();
    assert_eq!(cs.get_conn_id(), 2, "loads the settings of the connection in the form");
    find(&ui, "Decrypt on read", AccessibleRole::Checkbox).invoke_accessible_default_action();
    assert!(cs.get_enabled());
    assert_eq!(cs.get_problem().key, "csfle_problem_providers");
    find(&ui, "AWS KMS", AccessibleRole::Checkbox).invoke_accessible_default_action();
    assert_eq!(cs.get_problem().key, "csfle_problem_credentials", "a selected provider needs credentials");
    input(&ui, "Access key ID").set_accessible_value("AKIA1");
    input(&ui, "Secret access key").set_accessible_value("s3cret");
    assert_eq!(cs.get_problem().key, "", "typed credentials satisfy the provider");
    input(&ui, "Key vault").set_accessible_value("nodot");
    assert_eq!(cs.get_problem().key, "csfle_problem_namespace");
    input(&ui, "Key vault").set_accessible_value("encryption.__keyVault");
    find(&ui, "General", AccessibleRole::Tab).invoke_accessible_default_action();
    cs.set_available(false);

    // Duplicate: same settings, new unsaved entry, translated "(copy)" label.
    button(&ui, "Duplicate").invoke_accessible_default_action();
    assert_eq!(g.get_editing_id(), -1);
    assert_eq!(g.get_selected_id(), -1);
    assert_eq!(g.get_form().label, "Orders (copy)");
    assert_eq!(g.get_form().host, "db.orders.io");

    // ---- validation messages (typed into the real widgets, Save clicked) ----------------------
    button(&ui, "+ New").invoke_accessible_default_action();
    assert_eq!(g.get_form().host, "localhost", "New clears the form");
    button(&ui, "Save").invoke_accessible_default_action();
    assert_eq!(g.get_form_error().key, "conn_val_name_empty");

    input(&ui, "Session name").set_accessible_value("Local");
    assert_eq!(g.get_form().label, "Local", "typing updates the bound form");
    input(&ui, "Port:").set_accessible_value("70000");
    button(&ui, "Save").invoke_accessible_default_action();
    assert_eq!(g.get_form_error().key, "conn_val_port_range");

    input(&ui, "Port:").set_accessible_value("27017");
    let mut f = g.get_form();
    f.auth_method = "password".into();
    g.set_form(f);
    button(&ui, "Save").invoke_accessible_default_action();
    assert_eq!(g.get_form_error().key, "conn_val_user_required");
    input(&ui, "User:").set_accessible_value("alice");

    // Test with an invalid form opens the dialog with the validation message, no Diagnose.
    // Test is disabled without a host (legacy); with an empty host it does nothing.
    input(&ui, "Hostname / IP:").set_accessible_value("");
    button(&ui, "Test").invoke_accessible_default_action();
    assert!(!g.get_test_open());
    input(&ui, "Hostname / IP:").set_accessible_value("db1");
    input(&ui, "Port:").set_accessible_value("0");
    button(&ui, "Test").invoke_accessible_default_action();
    assert!(g.get_test_open());
    assert!(!g.get_test_ok());
    assert_eq!(g.get_test_message().key, "conn_val_port_range");
    assert!(!g.get_can_diagnose());
    button(&ui, "OK").invoke_accessible_default_action();
    assert!(!g.get_test_open());

    // ---- paste a connection string into the URI field -----------------------------------------
    input(&ui, "Connection string").set_accessible_value("mongodb+srv://bob:secret@cluster0.abcd.mongodb.net/?authSource=admin");
    let f = g.get_form();
    assert_eq!(f.scheme, "mongodb+srv");
    assert_eq!(f.host, "cluster0.abcd.mongodb.net");
    assert_eq!(f.user, "bob");
    assert_eq!(f.password, "secret");
    assert_eq!(f.label, "Local", "a typed label is kept");
    assert!(g.get_filled() >= 3, "{}", g.get_filled());
    button(&ui, "Undo").invoke_accessible_default_action();
    assert_eq!(g.get_form().host, "db1", "undo restores the fields from before the paste");
    assert_eq!(g.get_form().port, "0");

    input(&ui, "Connection string").set_accessible_value("http://not-a-mongo-uri/xx");
    // Not applied on a plain edit of a non-URI; Enter / focus loss apply it.
    g.invoke_apply_uri("http://not-a-mongo-uri/xx".into());
    assert!(g.get_uri_error());

    // ---- Welcome: an invalid pasted string is refused without connecting -----------------------
    g.set_manager_open(false);
    g.invoke_welcome_connect_uri("nope".into());
    assert_eq!(g.get_welcome_error().key, "welcome_paste_invalid");
    assert_eq!(g.get_welcome_busy(), -1);

    // ---- shell: one window-level modal at a time, palette, shortcut sheet, "?" ----------------
    let sh = ui.global::<ShellUi>();
    assert_eq!(sh.get_modal(), "");
    // `changed` handlers (the root key handler takes focus back when the last overlay closes) run
    // from the event loop; there is none here, so run them by hand.
    sh.set_modal("about".into());
    slint::platform::update_timers_and_animations();
    sh.set_modal("".into());
    slint::platform::update_timers_and_animations();
    ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: "?".into() });
    ui.window().dispatch_event(slint::platform::WindowEvent::KeyReleased { text: "?".into() });
    assert_eq!(sh.get_modal(), "shortcuts", "? opens the shortcut sheet when no field has focus");
    assert!(sh.get_shortcut_rows().row_count() > 60);
    // The sheet's Close, not the title bar's (the dialog comes later in the tree).
    find_all(&ui, "Close", AccessibleRole::Button).last().expect("sheet Close").invoke_accessible_default_action();
    assert_eq!(sh.get_modal(), "");

    ui.invoke_open_palette();
    assert_eq!(sh.get_modal(), "palette");
    assert!(sh.get_palette_count() >= 5, "all commands listed with an empty query");
    input(&ui, "Type a command, or jump to a database or collection…").set_accessible_value("abou");
    assert!(sh.get_palette_count() >= 1, "About is found (keywords can surface more rows)");
    let first = sh.get_palette_rows().iter().find(|r| !r.header).unwrap();
    let label: String = first.parts.iter().map(|p| p.text.to_string()).collect();
    assert_eq!(label, "About");
    assert!(first.parts.iter().any(|p| p.hit && p.text == "Abou"), "the match is highlighted");
    sh.invoke_palette_run(0);
    assert_eq!(sh.get_modal(), "about", "running About replaces the palette");
    sh.set_modal("".into());

    // Own title bar by default off macOS (ruling 360); the View menu / palette toggle flips it.
    assert_eq!(sh.get_native_frame(), cfg!(target_os = "macos"));
    sh.invoke_set_native_frame(false);
    title_bar_behaviour(&ui);
    sh.invoke_set_native_frame(true);
    assert!(sh.get_native_frame());
    assert!(find_all(&ui, "Minimize", AccessibleRole::Button).is_empty(), "no own window buttons with the system frame");
    sh.invoke_set_native_frame(false);
    assert!(ui.window().is_visible());

    crate::controllers::server::ui_tests::host_tab_flow(&ui, &server);
    collection_tab_behaviour(&ui, &tabs, &prefs);
    crate::controllers::server::ui_tests::watch_and_compare_flow(&ui, &server);
    crate::controllers::server::ui_tests::tools_flow(&ui, &server);
    collection_links_flow(&ui, &bridge, &tabs, &docs, &server, &sessions, &prefs);
    crate::controllers::query::ui_tests::query_tab_flow(&ui, &query, &prefs);
    commands.set_links(server.clone(), docs.clone());
    commands.set_query(query.clone());
    palette.set_query(query.clone());
    shell_commands_flow(&ui, &commands, &tabs, &server, &prefs);

    drop(ui);
    let _ = std::fs::remove_dir_all(&root);
}

/// Collection tab ↔ Phase 7 screens, Watch, background tasks, column chooser, reset layout,
/// remembered reference choice and the workspace snapshot (no event loop: pages are delivered by hand).
fn collection_links_flow(ui: &AppWindow, b: &Bridge, tabs: &std::sync::Arc<CollectionTabs>, docs: &std::sync::Arc<crate::controllers::docs::Docs>, server: &std::sync::Arc<crate::controllers::server::ServerTabs>, sessions: &std::sync::Arc<Sessions>, prefs: &std::sync::Arc<crate::prefs::Prefs>) {
    use crate::controllers::collection_query::PageResult;
    use crate::controllers::grid_bridge::{self as gb, View};
    use crate::controllers::grid_layout::{load_layout, LAYOUT_KEY};
    use crate::controllers::workspace::{Workspace, SNAPSHOT_KEY};
    use crate::{BulkUi, CollUi, DocsUi, ExportUi, ServerUi, ToolsUi, WorkspaceUi};
    use lumio_grid::GridAction;

    let c = ui.global::<CollUi>();
    let d = ui.global::<DocsUi>();
    // A saved connection's session (its connect never completes here) so the snapshot can name it.
    let req = crate::conn_form::ConnectRequest {
        conn_id: Some(5),
        label: "Five".into(),
        uri: "mongodb://localhost:1".into(),
        read_only: false,
        ssh: None,
        environment: "dev".into(),
        color: String::new(),
        mcp_access: String::new(),
        proxy: None,
    };
    sessions.focus_or_open(req, |_, _| {});
    let sid = lumio_domain::session::saved_session_id(5);
    tabs.open(sid.clone(), None, "shop".into(), "items".into());
    let id = 2; // the second tab ever opened in this window
    tabs.apply(ui, id, 1, Some(Ok(10)), Ok(PageResult { docs: raw_docs(10), used_skip: 0, loaded: None }), 3);

    // ---- row menu → document form / duplicate / Watch -------------------------------------------
    tabs.grid_action(id, View::Table, GridAction::ContextMenu { row: 3, path: Some("name".into()), x: 5.0, y: 5.0 });
    let enabled = |key: &str| c.get_menu().iter().any(|r| r.id == key && r.enabled);
    for key in ["open", "watch_doc", "duplicate", "new_doc", "export_sel", "export_filter", "update_sel", "update_filter", "delete_filter"] {
        assert!(enabled(key), "row menu offers {key}");
    }
    c.invoke_menu_action("open".into());
    assert_eq!(d.get_screen(), "doc-form");
    d.invoke_close_screen();
    assert_eq!(d.get_screen(), "");
    tabs.grid_action(id, View::Table, GridAction::NewDocument);
    assert_eq!(d.get_screen(), "doc-form", "Insert opens a new document");
    d.invoke_close_screen();

    tabs.grid_action(id, View::Table, GridAction::ContextMenu { row: 3, path: Some("name".into()), x: 5.0, y: 5.0 });
    c.invoke_menu_action("watch_doc".into());
    let sg = ui.global::<ServerUi>();
    let shown = sg.get_tabs().row_data(sg.get_active() as usize).expect("watch tab shown");
    assert_eq!(shown.kind, "watch");
    assert!(shown.title.contains("shop.items · _id"), "{}", shown.title);
    sg.invoke_close(sg.get_active());
    tabs.show_tab(&sid, "shop", "items");

    // ---- bulk with the selection / the applied filter ----------------------------------------------
    gb::select_rows(id, &[1, 2]);
    tabs.grid_action(id, View::Table, GridAction::ContextMenu { row: 1, path: None, x: 5.0, y: 5.0 });
    c.invoke_menu_action("update_sel".into());
    let bulk = ui.global::<BulkUi>();
    assert_eq!(d.get_screen(), "bulk");
    assert_eq!((bulk.get_scope().as_str(), bulk.get_mode().as_str(), bulk.get_selection_count()), ("selection", "update", 2));
    d.invoke_close_screen();
    tabs.draft_changed(id, "filter", "{name: 'n3'}".into());
    tabs.run(id); // applies the filter (its load never answers here)
    c.invoke_open_more(0.0, 0.0);
    assert!(enabled("delete_filter") && enabled("indexes") && enabled("columns"));
    c.invoke_menu_action("delete_filter".into());
    assert_eq!((bulk.get_scope().as_str(), bulk.get_mode().as_str()), ("filter", "delete"));
    assert!(bulk.get_filter().contains("n3"), "{}", bulk.get_filter());
    d.invoke_close_screen();

    // ---- scoped export: selection, columns from the page, hidden ones unticked ----------------------
    tabs.apply(ui, id, 2, Some(Ok(1)), Ok(PageResult { docs: raw_docs(4), used_skip: 0, loaded: None }), 3);
    gb::select_rows(id, &[0, 1]);
    tabs.grid_action(id, View::Table, GridAction::ContextMenu { row: 0, path: None, x: 5.0, y: 5.0 });
    c.invoke_menu_action("export_sel".into());
    let ex = ui.global::<ExportUi>();
    assert_eq!(d.get_screen(), "export");
    assert_eq!(ex.get_mode(), "scoped");
    assert_eq!(ex.get_summary(), "Export 2 selected documents");
    let cols: Vec<String> = ex.get_items().iter().map(|r| r.name.to_string()).collect();
    assert_eq!(cols, ["_id", "name", "at"]);
    d.invoke_close_screen();
    c.invoke_open_more(0.0, 0.0);
    c.invoke_menu_action("export_filter".into());
    assert!(ex.get_summary().contains("matching"), "{}", ex.get_summary());
    d.invoke_close_screen();
    c.invoke_open_more(0.0, 0.0);
    c.invoke_menu_action("indexes".into());
    assert_eq!(d.get_screen(), "admin");
    d.invoke_close_screen();

    // ---- a write elsewhere reloads the open tab; import / export runs are background tasks ----------
    assert!(!c.get_busy());
    docs.changed(ui, &sid, "shop", "items");
    assert!(c.get_busy(), "the tab reloads after a write");
    tabs.apply(ui, id, 3, Some(Ok(4)), Ok(PageResult { docs: raw_docs(4), used_skip: 0, loaded: None }), 3);
    let tools = ui.global::<ToolsUi>();
    let before = tools.get_jobs_running();
    let job = docs.register_job(ui, "jobs_export_label", "shop.items", None);
    assert_eq!(tools.get_jobs_running(), before + 1);
    assert!(tools.get_jobs().iter().any(|j| j.label == "Exporting shop.items"));
    docs.job_finish(job, "done", false);
    assert_eq!(tools.get_jobs_running(), before);
    let _ = server;

    // ---- Ctrl+Z reaching the grid unhandled is taken by the tab ------------------------------------
    let key = |t: &str, mods: i32| (0, 0.0, 9, mods, 0, slint::SharedString::from(t), 0.0, 0.0, 0.0);
    assert!(ui.invoke_table_event(key("z", 1)), "Ctrl+Z is handled (undo)");
    assert!(!ui.invoke_table_event(key("z", 3)), "Ctrl+Shift+Z is not undo");

    // ---- column chooser + reset layout ---------------------------------------------------------------
    tabs.grid_action(id, View::Table, GridAction::HeaderMenu { path: "name".into(), x: 0.0, y: 0.0 });
    c.invoke_menu_action("columns".into());
    let col = c.get_menu().iter().find(|r| r.label.arg.ends_with(" name")).map(|r| r.id.to_string()).expect("name listed");
    assert!(c.get_menu().iter().any(|r| r.label.arg.ends_with(" _id") && !r.enabled), "_id cannot be hidden");
    c.invoke_menu_action(col.into());
    assert!(gb::table_layout(id).unwrap().hidden.contains(&"name".to_string()));
    assert_eq!(load_layout(prefs.get(LAYOUT_KEY).as_deref(), &format!("{sid}/shop/items")).unwrap().hidden, ["name"]);
    c.invoke_menu_action("reset_layout".into());
    assert!(load_layout(prefs.get(LAYOUT_KEY).as_deref(), &format!("{sid}/shop/items")).is_none(), "the remembered layout is forgotten");
    assert!(gb::table_layout(id).unwrap().hidden.is_empty());

    // ---- workspace: the snapshot names the saved connection; the offer and its two stages ------------
    let vault = crate::controllers::vault::Vault::new(b.clone());
    let ws = Workspace::new(b.clone(), prefs.clone(), tabs.clone(), sessions.clone(), vault);
    ws.wire(ui);
    prefs.set(SNAPSHOT_KEY, "");
    ws.init(); // nothing to offer: settles and starts saving
    let snap = lumio_domain::workspace_snapshot::parse_snapshot(prefs.get(SNAPSHOT_KEY).as_deref()).expect("snapshot written");
    assert_eq!(snap.tabs.len(), 1);
    assert_eq!((snap.tabs[0].conn_id, snap.tabs[0].coll.as_deref()), (5, Some("items")));
    assert_eq!(snap.tabs[0].filter_text, "{name: 'n3'}", "the typed filter is kept");

    let w = ui.global::<WorkspaceUi>();
    let prod: lumio_core::registry::SavedConnection = serde_json::from_value(serde_json::json!({ "id": 9, "label": "Main", "host": "h", "environment": "prod" })).unwrap();
    let old = lumio_domain::workspace_snapshot::parse_snapshot(Some(r#"{"version":1,"tabs":[{"kind":"collection","connId":9,"db":"a","coll":"b","filterText":"","scriptText":""},{"kind":"collection","connId":4,"db":"x","coll":"y","filterText":"","scriptText":""}],"activeTab":0}"#)).unwrap();
    let ws2 = Workspace::new(b.clone(), prefs.clone(), tabs.clone(), sessions.clone(), crate::controllers::vault::Vault::new(b.clone()));
    ws2.wire(ui);
    ws2.offer(&old, vec![prod]);
    assert_eq!((w.get_stage().as_str(), w.get_tab_count(), w.get_dropped()), ("restore", 1, 1));
    find(ui, "Restore", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(w.get_stage(), "prod", "PROD connections are asked about once more");
    assert_eq!(w.get_prod_list(), "Main (PROD)");
    find(ui, "Skip these", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(w.get_stage(), "");
}

/// App shell: quit confirmation (running tasks), command registry (enabled states, Go to / tab
/// cycling, refused under a dialog), global keys, View settings (sort, system databases, wrap),
/// Reset to default confirmation, palette groups, About build facts + Copy.
fn shell_commands_flow(
    ui: &AppWindow,
    commands: &std::sync::Arc<crate::controllers::commands::Commands>,
    tabs: &std::sync::Arc<CollectionTabs>,
    server: &std::sync::Arc<crate::controllers::server::ServerTabs>,
    prefs: &std::sync::Arc<crate::prefs::Prefs>,
) {
    use slint::platform::Key;

    let sh = ui.global::<ShellUi>();
    sh.set_modal("".into());
    slint::platform::update_timers_and_animations();

    // ---- quit: always asked (0.6.0); running background tasks are named ----------------------
    ui.invoke_quit();
    assert_eq!(sh.get_modal(), "quit");
    let keys = || sh.get_quit_lines().iter().map(|m| (m.key.to_string(), m.arg.to_string())).collect::<Vec<_>>();
    assert_eq!(keys(), [("page_quit_message".to_string(), String::new())]);
    button(ui, "Cancel").invoke_accessible_default_action();
    assert_eq!(sh.get_modal(), "");
    let job = server.jobs.register("Export".into(), None);
    assert!(sh.invoke_run("file.quit".into()));
    assert_eq!(keys()[1], ("jobs_running_warning".to_string(), "1".to_string()));
    assert!(!sh.invoke_run("help.about".into()), "commands are refused while a dialog is open (0.6.0 modal)");
    sh.set_modal("".into());
    server.jobs.finish(job, "done", false);

    // ---- Go to / tabs: the collection tab is the shown one ------------------------------------
    tabs.open("s1".into(), None, "shop".into(), "users".into());
    let n = ui.get_tabs().row_count() as i32 - 1;
    assert!(n >= 2, "two collection tabs are open ({n})");
    ui.global::<crate::ServerUi>().invoke_deactivate();
    ui.global::<crate::QueryUi>().invoke_deactivate();
    ui.invoke_select_tab(1);
    assert!(sh.invoke_run("goto.nextTab".into()));
    assert_eq!(ui.get_current_tab(), 2);
    // Ctrl+Shift+Tab (Backtab) through the root key handler goes back.
    let backtab: slint::SharedString = char::from(Key::Backtab).to_string().into();
    assert!(sh.invoke_global_key(backtab, true, true, false, false));
    assert_eq!(ui.get_current_tab(), 1);
    assert!(!sh.invoke_global_key("q".into(), true, false, false, false), "unbound keys go on to the widget");
    assert!(!sh.invoke_run("query.run".into()), "no query tab shown: Run is disabled");
    // Ctrl+F4 closes the shown tab.
    let before = ui.get_tabs().row_count();
    let f4: slint::SharedString = char::from(Key::F4).to_string().into();
    assert!(sh.invoke_global_key(f4, true, false, false, false));
    assert_eq!(ui.get_tabs().row_count(), before - 1);

    // ---- View settings: same prefs keys and values as 0.6.0 -----------------------------------
    sh.invoke_set_collection_sort("asc".into());
    assert_eq!(sh.get_collection_sort(), "asc");
    assert_eq!(prefs.get("collection-sort").as_deref(), Some("asc"));
    sh.invoke_set_show_system_dbs(true);
    assert_eq!(prefs.get("show-system-databases").as_deref(), Some("true"));
    assert!(sh.invoke_run("view.toggleWrap".into()));
    assert!(sh.get_wrap_long_lines());
    assert_eq!(prefs.get("wrap-long-lines").as_deref(), Some("true"));
    sh.invoke_set_collection_sort("default".into());
    sh.invoke_set_show_system_dbs(false);
    sh.invoke_set_wrap(false);

    // ---- panel header (r254): the collection data view's 0.6.0 entries, breadcrumb, hints ------
    ui.invoke_select_tab(1);
    commands.push_status();
    let ids = |m: slint::ModelRc<crate::ToolbarItem>| m.iter().map(|i| i.id.to_string()).collect::<Vec<_>>();
    assert_eq!(ids(sh.get_toolbar_items()), ["file.refresh", "file.import", "file.export", "query.watch"]);
    assert_eq!(sh.get_toolbar_primary().id, "file.newDocument");
    assert_eq!(ids(sh.get_toolbar_more()), ["query.aggregate", "grid.focusFilter", "view.toggleWrap", "view.toggleSavedQueries", "view.resetLayout"]);
    // ⋯ › Find runs the Mod+F handler: the quick search takes focus (r300).
    let seq = ui.global::<crate::CollUi>().get_search_focus_seq();
    assert!(sh.get_toolbar_more().iter().any(|i| i.id == "grid.focusFilter" && i.enabled));
    sh.invoke_run("grid.focusFilter".into());
    assert_eq!(ui.global::<crate::CollUi>().get_search_focus_seq(), seq.wrapping_add(1));
    assert_eq!(sh.get_toolbar_items().row_data(0).unwrap().hint, "F5");
    assert_eq!(sh.get_toolbar_crumb().iter().next().as_deref(), Some("shop"));
    ui.invoke_select_tab(0);
    commands.push_status();
    assert_eq!(sh.get_toolbar_items().row_count(), 0, "Welcome has no header");
    assert_eq!(sh.get_toolbar_primary().id, "");

    // ---- sidebar width (r252): clamped to 160–600 px, prefs `sidebar-width-px` -----------------
    sh.invoke_sidebar_resized(2000.0);
    assert_eq!(prefs.get("sidebar-width-px").as_deref(), Some("600"));
    sh.invoke_sidebar_resized(300.0);
    assert_eq!(prefs.get("sidebar-width-px").as_deref(), Some("300"));

    // Reset to default asks first.
    assert!(sh.invoke_run("view.resetToDefault".into()));
    assert_eq!(sh.get_modal(), "reset");
    button(ui, "Cancel").invoke_accessible_default_action();
    assert_eq!(sh.get_modal(), "");

    // ---- palette: 0.6.0 groups, toggles, density rows; a toggle runs its command ---------------
    ui.invoke_open_palette();
    let groups: Vec<String> = sh.get_palette_rows().iter().filter(|r| r.header).map(|r| r.group.key.to_string()).collect();
    for g in ["palette_group_actions", "palette_group_navigate", "palette_group_view"] {
        assert!(groups.iter().any(|x| x == g), "{g} in {groups:?}");
    }
    input(ui, "Type a command, or jump to a database or collection…").set_accessible_value("wrap long");
    let first = sh.get_palette_rows().iter().find(|r| !r.header).unwrap();
    assert_eq!(first.parts.iter().map(|p| p.text.to_string()).collect::<String>(), "Toggle wrap long lines");
    sh.invoke_palette_run(0);
    assert_eq!(sh.get_modal(), "");
    assert!(sh.get_wrap_long_lines(), "the palette toggle ran view.toggleWrap");
    sh.invoke_set_wrap(false);

    // ---- About: build facts and Copy info -------------------------------------------------------
    sh.set_modal("about".into());
    assert!(sh.get_about_build().contains(" · "), "{}", sh.get_about_build());
    assert!(!sh.get_about_platform().is_empty());
    button(ui, "Copy info").invoke_accessible_default_action();
    assert!(sh.get_about_copied());
    sh.set_modal("".into());

    // ---- status bar: no live session, no segment ------------------------------------------------
    commands.push_status();
    assert_eq!(sh.get_status_label(), "");
}

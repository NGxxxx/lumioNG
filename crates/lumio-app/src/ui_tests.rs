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
use crate::controllers::nav_ctl::{Nav, NavLinks};
use crate::controllers::{collection_tabs::CollectionTabs, connections::Connections, palette::Palette, sessions::Sessions, shell, toasts, vault::Vault};
use crate::{AppWindow, CollUi, ConnUi, NavUi, SessionsUi, ShellUi};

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

/// The title bar laid over Slint's MenuBar row. The testing backend has no native menu
/// bar, so the row is drawn; OS window moves and resize edges cannot be exercised headless.
fn title_bar_behaviour(ui: &AppWindow) {
    let sh = ui.global::<ShellUi>();
    let menus: Vec<_> = ElementHandle::find_by_element_type_name(ui, "MenuBarItem").collect();
    assert_eq!(menus.len(), 7, "the logo slot, then File, View, Query, Go to, Tools, Help");
    let row_height = menus[0].size().height;
    let menus_end = menus.iter().map(|m| m.absolute_position().x + m.size().width).fold(0.0, f32::max);
    // Two drag areas: one over the blank first entry (with the logo), one from where the menus end.
    let drags: Vec<_> = ElementHandle::find_by_element_type_name(ui, "WindowMoveArea").collect();
    assert_eq!(drags.len(), 2, "logo slot + title area");
    let (slot, area) = (&drags[0], &drags[1]);
    let slot_end = menus[0].absolute_position().x + menus[0].size().width;
    assert!(slot.absolute_position().x.abs() < 1.0 && (slot.size().width - slot_end).abs() < 1.0, "the logo slot covers the blank entry");
    assert!((area.absolute_position().x - menus_end).abs() < 1.0, "drag area at {}, menus end at {menus_end}", area.absolute_position().x);
    assert!(area.absolute_position().y.abs() < 1.0 && (area.size().height - row_height).abs() < 1.0, "the bar is the menu row");
    // The logo leads the row, before File, centred in its slot and the row.
    let logo = ElementHandle::find_by_element_id(ui, "TitleBar::logo").next().expect("title bar logo");
    let (lx, ly) = (logo.absolute_position().x, logo.absolute_position().y);
    assert!(lx > 0.0 && lx + logo.size().width <= menus[1].absolute_position().x, "logo at {lx}, File at {}", menus[1].absolute_position().x);
    assert!((lx + logo.size().width / 2.0 - slot_end / 2.0).abs() < 1.0);
    assert!((ly + logo.size().height / 2.0 - row_height / 2.0).abs() < 1.0 && logo.size().width == 16.0);
    // A double click on the logo, or on the title area, toggles maximize: the drag area takes the
    // pointer, not the blank menu entry under the logo.
    for (x, y) in [(lx + 8.0, ly + 8.0), (area.absolute_position().x + area.size().width / 2.0, row_height / 2.0)] {
        let was = sh.get_maximized();
        double_click_at(ui, x, y);
        assert_eq!(sh.get_maximized(), !was, "double click at ({x}, {y})");
        sh.invoke_toggle_maximize();
    }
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

fn double_click_at(ui: &AppWindow, x: f32, y: f32) {
    use slint::platform::{PointerEventButton, WindowEvent};
    let position = slint::LogicalPosition::new(x, y);
    ui.window().dispatch_event(WindowEvent::PointerMoved { position });
    for _ in 0..2 {
        ui.window().dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
        ui.window().dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
    }
    ui.window().dispatch_event(WindowEvent::PointerExited);
}

/// T3.1: Geist / Geist Mono come from the binary (`import` in app.slint) as static faces 400–700;
/// `Theme.fw` 450 matches Medium (CSS weight matching).
fn fonts_are_bundled() {
    use slint::fontique_012::fontique::{FontStyle, FontWeight, FontWidth, SourceKind};
    let mut fonts = slint::fontique_012::shared_collection();
    for family in ["Geist", "Geist Mono"] {
        let info = fonts.family_by_name(family).unwrap_or_else(|| panic!("{family} is not registered"));
        let mut weights: Vec<f32> = info
            .fonts()
            .iter()
            .filter(|f| matches!(f.source().kind, SourceKind::Memory(_)))
            .inspect(|f| assert!(!f.has_weight_axis(), "{family}: variable face embedded"))
            .map(|f| f.weight().value())
            .collect();
        weights.sort_by(f32::total_cmp);
        assert_eq!(weights, [400.0, 500.0, 600.0, 700.0], "{family}: embedded static weights");
        let matched = |w: f32| info.match_font(FontWidth::NORMAL, FontStyle::Normal, FontWeight::new(w), false).map(|f| f.weight().value());
        assert_eq!(matched(450.0), Some(500.0), "{family}: Theme.fw");
        assert_eq!(matched(400.0), Some(400.0), "{family}");
        assert_eq!(matched(700.0), Some(700.0), "{family}");
    }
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

/// Sort editor / fields chooser popovers, Mod+F, the Tree view's "Expand
/// full depth" and the reference menu's filter on the shown collection tab.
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
fn collection_tab_behaviour(ui: &AppWindow, nav: &std::sync::Arc<Nav>, tabs: &std::sync::Arc<CollectionTabs>, prefs: &std::sync::Arc<crate::prefs::Prefs>) {
    use crate::controllers::collection_query::PageResult;
    use crate::controllers::grid_layout::{load_layout, LAYOUT_KEY};
    use lumio_grid::GridAction;

    let c = ui.global::<CollUi>();
    let n = ui.global::<NavUi>();
    nav.session_opened("s1", false);
    nav.session_connected("s1");
    nav.select_collection("s1", "shop", "orders");
    assert_eq!((n.get_page().as_str(), n.get_dest_label().as_str(), n.get_collection_view().as_str()), ("collection", "shop.orders", "data"));
    assert!(n.get_on_destination());
    assert_eq!(tabs.shown_id(), Some(1), "the first view ever");
    assert_eq!(tabs.shown_target(), Some(("s1".into(), "shop".into(), "orders".into())));
    assert!(c.get_busy(), "first page is loading");
    // The first load (generation 1) answers: 120 documents in total, 50 on this page.
    // LoadingState: the placeholder covers the empty grid until the first page arrives.
    assert!(c.get_first_loading());
    tabs.apply(ui, 1, 1, Some(Ok(120)), Ok(PageResult { docs: raw_docs(50), used_skip: 0, loaded: None }), 7);
    assert!(!c.get_busy());
    assert!(!c.get_first_loading());
    assert_eq!(c.get_table_rows().row_count(), 50);
    assert_eq!((c.get_page(), c.get_page_count(), c.get_total(), c.get_page_size()), (1, 3, 120, 50));
    assert_eq!(c.get_query_time(), "7 ms");
    let titles: Vec<String> = c.get_table_header().iter().map(|h| h.5.to_string()).collect();
    assert!(titles.contains(&"_id".to_string()) && titles.contains(&"name".to_string()), "{titles:?}");

    // View switcher: Tree and JSON get the same page.
    find(ui, "Tree", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(c.get_view(), 1);
    assert_eq!(c.get_tree_rows().row_count(), 50, "one collapsed row per document");
    find(ui, "JSON", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(c.get_json_rows().row_count(), 50);
    find(ui, "Grid", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(c.get_view(), 0);

    // Header sort: re-queries from page 1 and remembers the sort in the 0.6.0 layout entry.
    tabs.grid_action(1, crate::controllers::grid_bridge::View::Table, GridAction::Sort(vec![lumio_domain::grid::SortKey::desc("name")]));
    assert!(c.get_busy());
    let saved = load_layout(prefs.get(LAYOUT_KEY).as_deref(), "s1/shop/orders").expect("layout saved");
    assert_eq!(saved.sort, vec![lumio_domain::grid::SortKey::desc("name")]);
    assert_eq!(saved.mode, "grid");

    // The event loop's turn before the next input: pending change handlers run (the Grid tab's
    // `focus-seq` → grid focus). Without it the first key press below would run that handler and move
    // the focus from the open menu to the grid.
    slint::platform::update_timers_and_animations();
    // Copy through the row menu → clipboard helper + status.
    tabs.grid_action(1, crate::controllers::grid_bridge::View::Table, GridAction::ContextMenu { row: 3, path: Some("name".into()), x: 10.0, y: 10.0 });
    assert!(crate::controllers::grid_menu::rows_with_children(ui).iter().any(|r| r.id == "copy_value"));
    // 0.6.0 submenus: Copy / Export / Update / Delete ▸, their items not in the shown rows.
    let parents: Vec<String> = c.get_menu().iter().filter(|r| r.sub).map(|r| r.label.key.to_string()).collect();
    assert_eq!(parents, ["context_menu_copy", "context_menu_export", "context_menu_update", "context_menu_delete"]);
    assert!(!c.get_menu().iter().any(|r| r.id == "copy_value" || r.child));
    c.invoke_menu_action("copy_value".into());
    assert_eq!(ui.get_status().key, "about_dialog_copied");
    // The same menu by keyboard: Down / End / Up move the highlight over the clickable rows
    // (wrapping, skipping headings and disabled rows); Right opens the highlighted parent's submenu,
    // Left closes it, Up / Down move inside it, Return runs the highlighted row.
    {
        use slint::platform::Key;
        tabs.grid_action(1, crate::controllers::grid_bridge::View::Table, GridAction::ContextMenu { row: 3, path: Some("name".into()), x: 10.0, y: 10.0 });
        let sel: Vec<bool> = c.get_menu().iter().map(|r| r.enabled && !r.heading).collect();
        let step = |from: i32, dir: i32| crate::controllers::grid_menu::step(&sel, from, dir);
        assert_eq!(c.get_menu_active(), -1, "no highlight on open");
        key(ui, Key::DownArrow, false);
        assert_eq!(c.get_menu_active(), step(-1, 1));
        key(ui, Key::End, false);
        assert_eq!(c.get_menu_active(), step(sel.len() as i32, -1));
        key(ui, Key::DownArrow, false);
        assert_eq!(c.get_menu_active(), step(-1, 1), "wraps to the first row");
        key(ui, Key::UpArrow, false);
        assert_eq!(c.get_menu_active(), step(sel.len() as i32, -1), "wraps to the last row");
        let copy = c.get_menu().iter().position(|r| r.sub && r.label.key == "context_menu_copy").expect("Copy ▸ listed") as i32;
        c.set_menu_active(copy);
        key(ui, Key::RightArrow, false);
        assert_eq!(c.get_submenu_parent(), copy, "Right opens the submenu");
        assert_eq!(c.get_submenu().row_data(0).map(|r| r.id.to_string()).as_deref(), Some("copy_value"));
        assert_eq!(c.get_submenu_active(), 0, "on its first row");
        key(ui, Key::LeftArrow, false);
        assert_eq!(c.get_submenu_parent(), -1, "Left closes it");
        assert_eq!(c.get_menu_active(), copy, "back on the parent row");
        key(ui, Key::Return, false);
        assert_eq!(c.get_submenu_parent(), copy, "Return on a parent opens its submenu");
        key(ui, Key::DownArrow, false);
        assert_eq!(c.get_submenu_active(), 1);
        key(ui, Key::UpArrow, false);
        assert_eq!(c.get_submenu_active(), 0);
        ui.set_status(Default::default());
        key(ui, Key::Return, false);
        assert_eq!(ui.get_status().key, "about_dialog_copied", "Return runs the highlighted submenu row");
    }

    // ---- toolbar ----
    // The sort field follows the header sort.
    assert_eq!(c.get_sort_text(), r#"{"name":-1}"#);
    // Quick search narrows the loaded rows (n1, n10…n19).
    input(ui, "Search…").set_accessible_value("^n1");
    assert_eq!(c.get_table_rows().row_count(), 11);
    input(ui, "Search…").set_accessible_value("(");
    assert!(c.get_search_invalid());
    assert_eq!(c.get_table_rows().row_count(), 50, "an invalid pattern shows every row");
    input(ui, "Search…").set_accessible_value("");
    // An invalid sort draft (no text field; presets / Run still read it) is reported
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
    // View presets (0.6.0 Views dropdown): save, listed, delete.
    c.invoke_save_view("Mine".into());
    c.invoke_views_open();
    assert_eq!(c.get_view_presets().iter().collect::<Vec<_>>(), ["Mine"]);
    c.invoke_view_delete(0);
    assert_eq!(c.get_view_presets().row_count(), 0);

    toolbar_popovers_behaviour(ui, tabs);

    // ---- editing (staged: View › Review cell edits before saving; the rest is `inline_edit_flow`) ----
    use crate::controllers::grid_bridge::{self as gb, View};
    prefs.set("stage-cell-edits", "true");
    tabs.grid_action(1, View::Table, GridAction::EditCell { row: 2, path: "name".into() });
    assert!(!c.get_edit_open(), "edited in the cell");
    assert_eq!(gb::inline_edit(1).map(|e| e.text), Some("n2".into()));
    tabs.grid_action(1, View::Table, GridAction::CommitEdit { row: 2, path: "name".into(), text: "renamed".into(), advance: false });
    assert!(gb::inline_edit(1).is_none());
    assert_eq!(c.get_pending_count(), 1);
    prefs.set("stage-cell-edits", "false");
    let cells: Vec<_> = c.get_table_rows().row_data(2).unwrap().iter().collect();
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
    assert!(c.get_peek().text.contains("\"n3\""));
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

    // views_count_follows_the_shown_collection: the Views count is the shown namespace's.
    c.invoke_save_view("Mine".into());
    assert_eq!(c.get_view_presets().row_count(), 1);
    // Another collection of the session evicts the view and drops its grid views.
    nav.select_collection("s1", "shop", "users");
    assert_ne!(tabs.shown_id(), Some(1));
    assert_eq!(crate::controllers::grid_bridge::doc_count(1), 0);
    assert_eq!(c.get_view_presets().row_count(), 0, "users has no saved view");
    nav.select_collection("s1", "shop", "orders");
    assert_eq!(c.get_view_presets().iter().collect::<Vec<_>>(), ["Mine"]);
}

/// 0.6.0 inline cell editing (ResultGrid / commitEditFlow / cellEditBlur) on a collection of its own:
/// immediate writes by default, Enter advances, failures keep the editor, the dialog for objects, the
/// blur question, eviction. No event loop: the write's answer is delivered by hand (`edit_written`).
fn inline_edit_flow(ui: &AppWindow, nav: &std::sync::Arc<Nav>, tabs: &std::sync::Arc<CollectionTabs>, docs_ctl: &std::sync::Arc<crate::controllers::docs::Docs>, prefs: &std::sync::Arc<crate::prefs::Prefs>) {
    use crate::controllers::collection_query::PageResult;
    use crate::controllers::grid_bridge::{self as gb, View};
    use lumio_domain::pending_edits::PendingEdit;
    use lumio_grid::GridAction;
    use serde_json::json;

    let c = ui.global::<CollUi>();
    let page = || {
        let docs: Vec<lumio_core::bson_json::RawDoc> = (0..3)
            .map(|i| serde_json::value::RawValue::from_string(format!(r#"{{"_id":{{"$numberInt":"{i}"}},"name":"n{i}","qty":{{"$numberInt":"{i}"}},"meta":{{"a":1}}}}"#)).unwrap())
            .collect();
        Ok(PageResult { docs, used_skip: 0, loaded: None })
    };
    // Cell writes go to the command log through the document screens' log hook (main.rs).
    let logged: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let l = logged.clone();
    docs_ctl.set_log(move |_, cmd, _| l.lock().unwrap().push(cmd));
    nav.select_collection("s1", "shop", "inline");
    let id = tabs.shown_id().expect("view");
    tabs.apply(ui, id, 1, Some(Ok(3)), page(), 1);
    assert_eq!(gb::doc_count(id), 3);
    let ns = || ("s1".to_string(), "shop".to_string(), "inline".to_string());
    let undo_len = || crate::controllers::undo::get().map_or(0, |u| u.entries().len());
    let cell = |row: usize, path: &str| gb::copy_value(id, row, path).unwrap_or_default();
    let edit = |row: usize, path: &str, before: serde_json::Value, after: serde_json::Value| PendingEdit { id_json: gb::copy_id(id, row).unwrap(), path: path.into(), before: Some(before), after };

    // renders_an_input_when_editing_matches_a_cell / double_click_starts_edit (EditCell)
    tabs.grid_action(id, View::Table, GridAction::EditCell { row: 0, path: "name".into() });
    assert!(!c.get_edit_open(), "a short value is edited in its cell");
    let open = gb::inline_edit(id).expect("inline editor");
    assert_eq!((open.row, open.path.as_str(), open.text.as_str()), (0, "name", "n0"));
    assert_eq!(c.get_table_edit().row_data(0).map(|e| e.1), Some(0), "the window has the editor model");

    // immediate_mode_writes_at_once_and_records_undo (stage-cell-edits off by default)
    let before = undo_len();
    tabs.grid_action(id, View::Table, GridAction::CommitEdit { row: 0, path: "name".into(), text: "first".into(), advance: true });
    assert_eq!(c.get_pending_count(), 0, "not staged");
    assert!(gb::inline_edit(id).is_some_and(|e| e.saving), "written at once");
    tabs.edit_written(id, ns(), edit(0, "name", json!("n0"), json!("first")), 0, true, Ok((1, 3)));
    // a_cell_write_reaches_the_command_log (0.6.0 commandLog.pushTimed(updateOneCmd))
    let line = logged.lock().unwrap().last().cloned().unwrap_or_default();
    assert!(line.contains(".updateOne({\"_id\":") && line.contains(r#"{"$set":{"name":"first"}}"#), "{line}");
    assert_eq!(undo_len(), before + 1, "the write is on the undo stack");
    assert_eq!(cell(0, "name"), "first", "the loaded document has the value (no reload)");
    // enter_commits_then_edits_the_next_row
    assert_eq!(gb::inline_edit(id).map(|e| (e.row, e.path)), Some((1, "name".into())));

    // A value that does not fit the stored type stays in the editor with the reason. (Escape goes
    // through the grid: it closes itself and reports CancelEdit.)
    let escape = (0, 0.0, 14, 0, 0, slint::SharedString::new(), 0.0, 0.0, 0.0);
    assert!(c.invoke_table_event(escape.clone()));
    assert!(gb::inline_edit(id).is_none());
    tabs.grid_action(id, View::Table, GridAction::EditCell { row: 1, path: "qty".into() });
    tabs.grid_action(id, View::Table, GridAction::CommitEdit { row: 1, path: "qty".into(), text: "x".into(), advance: true });
    assert_ne!(c.get_edit_error().key, "", "invalid number");
    assert!(gb::inline_edit(id).is_some_and(|e| e.row == 1 && !e.saving));

    // enter_does_not_advance_when_commit_fails
    tabs.grid_action(id, View::Table, GridAction::CommitEdit { row: 1, path: "qty".into(), text: "7".into(), advance: true });
    let refused = crate::msg::error_msg(&lumio_core::error::AppError::Query("csfle_plaintext_required:qty".into()));
    tabs.edit_written(id, ns(), edit(1, "qty", json!({"$numberInt": "1"}), json!({"$numberInt": "7"})), 1, true, Err(refused));
    let open = gb::inline_edit(id).expect("still open");
    assert_eq!((open.row, open.saving), (1, false), "stays on the row, can be retried");
    // backend_refusal_points_to_the_document_editor
    let e = c.get_edit_error();
    let text = crate::msg::text_now("en", &e.key, &[&e.arg]);
    assert!(text.contains("qty") && text.contains("document editor"), "{text}");
    assert_eq!(cell(1, "qty"), "1", "nothing changed locally");
    assert_eq!(undo_len(), before + 1, "no undo entry");

    // enter_on_the_last_row_does_not_restart
    assert!(c.invoke_table_event(escape));
    assert_eq!(c.get_edit_error().key, "", "cancel clears the reason");
    tabs.grid_action(id, View::Table, GridAction::EditCell { row: 2, path: "name".into() });
    tabs.grid_action(id, View::Table, GridAction::CommitEdit { row: 2, path: "name".into(), text: "last".into(), advance: true });
    tabs.edit_written(id, ns(), edit(2, "name", json!("n2"), json!("last")), 2, true, Ok((1, 3)));
    assert!(gb::inline_edit(id).is_none(), "no row after the last");
    assert_eq!(cell(2, "name"), "last");

    // modal_editor_for_modal_kind: objects / arrays (and long strings) open the dialog.
    tabs.grid_action(id, View::Table, GridAction::EditCell { row: 0, path: "meta".into() });
    assert!(c.get_edit_open() && c.get_edit_multiline());
    assert!(gb::inline_edit(id).is_none());
    c.set_edit_open(false);

    // Focus lost with a changed value asks first (0.6.0 cellEditBlur); Cancel discards.
    tabs.grid_action(id, View::Table, GridAction::EditCell { row: 1, path: "name".into() });
    tabs.grid_action(id, View::Table, GridAction::EditBlurred { row: 1, path: "name".into(), text: "typed".into() });
    assert!(c.get_edit_blur_pending());
    c.set_edit_blur_pending(false);
    c.invoke_edit_blur_discard();
    assert!(gb::inline_edit(id).is_none());
    // Save writes it.
    tabs.grid_action(id, View::Table, GridAction::EditCell { row: 1, path: "name".into() });
    tabs.grid_action(id, View::Table, GridAction::EditBlurred { row: 1, path: "name".into(), text: "typed".into() });
    c.set_edit_blur_pending(false);
    c.invoke_edit_blur_save();
    assert!(gb::inline_edit(id).is_some_and(|e| e.saving), "written at once");

    // staged_mode_stages (View › Review cell edits before saving)
    tabs.edit_written(id, ns(), edit(1, "name", json!("n1"), json!("typed")), 1, false, Ok((1, 3)));
    prefs.set("stage-cell-edits", "true");
    tabs.grid_action(id, View::Table, GridAction::EditCell { row: 0, path: "name".into() });
    tabs.grid_action(id, View::Table, GridAction::CommitEdit { row: 0, path: "name".into(), text: "staged".into(), advance: false });
    assert_eq!(c.get_pending_count(), 1, "staged, not written");
    assert!(gb::inline_edit(id).is_none(), "the editor closes");
    let cells: Vec<_> = c.get_table_rows().row_data(0).unwrap().iter().collect();
    assert!(cells.iter().any(|cell| cell.6 == "staged" && cell.3), "drawn with the pending mark");
    c.invoke_discard_pending();
    prefs.set("stage-cell-edits", "false");

    // a_write_whose_editor_went_away_does_not_block_later_edits (review fix 1): typed, then Refresh
    // while "Save changes?" is open; the new page closed the editor, so Save writes nothing.
    let mut gen = 1;
    let mut reload = || {
        gen += 1;
        tabs.command("refresh");
        tabs.apply(ui, id, gen, Some(Ok(3)), page(), 1);
    };
    tabs.grid_action(id, View::Table, GridAction::EditCell { row: 0, path: "name".into() });
    tabs.grid_action(id, View::Table, GridAction::EditBlurred { row: 0, path: "name".into(), text: "half".into() });
    reload();
    assert!(gb::inline_edit(id).is_none(), "the new page closed the editor");
    c.set_edit_blur_pending(false);
    c.invoke_edit_blur_save();
    tabs.grid_action(id, View::Table, GridAction::EditCell { row: 1, path: "name".into() });
    assert!(gb::inline_edit(id).is_some_and(|e| e.row == 1 && !e.saving), "nothing is stuck writing");
    // A write in flight when the page reloads: answered OK, later edits still open.
    tabs.grid_action(id, View::Table, GridAction::CommitEdit { row: 1, path: "name".into(), text: "w".into(), advance: true });
    reload();
    tabs.edit_written(id, ns(), edit(1, "name", json!("n1"), json!("w")), 1, true, Ok((1, 3)));
    assert!(gb::inline_edit(id).is_none(), "no editor to advance");
    tabs.grid_action(id, View::Table, GridAction::EditCell { row: 2, path: "name".into() });
    assert!(gb::inline_edit(id).is_some_and(|e| e.row == 2), "edits are accepted again");
    // ... answered with an error: the reason is a toast (no editor shows it).
    tabs.grid_action(id, View::Table, GridAction::CommitEdit { row: 2, path: "name".into(), text: "w".into(), advance: false });
    reload();
    tabs.edit_written(id, ns(), edit(2, "name", json!("n2"), json!("w")), 2, false, Err(crate::msg::msg("pending_missing_one", &[])));
    assert!(ui.get_toasts().iter().any(|t| t.msg.key == "pending_missing_one"));
    tabs.grid_action(id, View::Table, GridAction::EditCell { row: 0, path: "name".into() });
    assert!(gb::inline_edit(id).is_some(), "edits are accepted again");
    assert!(c.invoke_table_event((0, 0.0, 14, 0, 0, slint::SharedString::new(), 0.0, 0.0, 0.0)));

    // a_written_row_that_stops_matching_the_quick_search_stays (review fix 2, 0.6.0 patched in place)
    input(ui, "Search…").set_accessible_value("^n");
    assert_eq!(c.get_table_rows().row_count(), 3);
    let id1 = gb::copy_id(id, 1).unwrap();
    tabs.grid_action(id, View::Table, GridAction::EditCell { row: 1, path: "name".into() });
    gb::select_rows(id, &[1]);
    tabs.grid_action(id, View::Table, GridAction::CommitEdit { row: 1, path: "name".into(), text: "zzz".into(), advance: false });
    tabs.edit_written(id, ns(), edit(1, "name", json!("n1"), json!("zzz")), 1, false, Ok((1, 3)));
    assert_eq!(c.get_table_rows().row_count(), 3, "not re-filtered");
    assert_eq!(cell(1, "name"), "zzz");
    let selected: Vec<String> = gb::target_docs(id, View::Table).iter().filter_map(|&r| gb::copy_id(id, r)).collect();
    assert_eq!(selected, [id1], "the selection still means the edited document");
    input(ui, "Search…").set_accessible_value("");
    assert_eq!(c.get_table_rows().row_count(), 3);

    // switching_collection_cancels_an_open_inline_edit_without_writing (Review Focus 2)
    tabs.grid_action(id, View::Table, GridAction::EditCell { row: 0, path: "name".into() });
    tabs.grid_action(id, View::Table, GridAction::EditBlurred { row: 0, path: "name".into(), text: "half".into() });
    assert!(c.get_edit_blur_pending());
    let before = undo_len();
    nav.select_collection("s1", "shop", "other");
    let other = tabs.shown_id().expect("view of other");
    assert_ne!(other, id);
    assert!(!c.get_edit_blur_pending() && !c.get_edit_open(), "the question goes with the editor");
    c.invoke_edit_blur_save();
    tabs.grid_action(other, View::Table, GridAction::CommitEdit { row: 0, path: "name".into(), text: "half".into(), advance: false });
    assert!(gb::inline_edit(other).is_none());
    assert_eq!((c.get_pending_count(), undo_len()), (0, before), "nothing staged or written");
    // The edit dialog of an evicted view closes too (its Save would do nothing).
    nav.select_collection("s1", "shop", "inline");
    let back = tabs.shown_id().unwrap();
    tabs.apply(ui, back, 1, Some(Ok(1)), Ok(PageResult { docs: vec![serde_json::value::RawValue::from_string(r#"{"_id":1,"meta":{"a":1}}"#.into()).unwrap()], used_skip: 0, loaded: None }), 1);
    tabs.grid_action(back, View::Table, GridAction::EditCell { row: 0, path: "meta".into() });
    assert!(c.get_edit_open());
    nav.select_collection("s1", "shop", "other");
    assert!(!c.get_edit_open(), "evicted with its view");
    nav.select_collection("s1", "shop", "users");
    docs_ctl.set_log(|_, _, _| {});
}

/// 0.6.0 `pendingEdits.commit`: a staged commit removes only the edits it attempted, and one commit
/// per namespace runs at a time, even after switching collection and back. The answer is delivered by
/// hand (no event loop).
fn staged_commit_flow(ui: &AppWindow, nav: &std::sync::Arc<Nav>, tabs: &std::sync::Arc<CollectionTabs>, prefs: &std::sync::Arc<crate::prefs::Prefs>) {
    use crate::controllers::collection_query::PageResult;
    use crate::controllers::collection_tabs::Committed;
    use crate::controllers::grid_bridge::{self as gb, View};
    use lumio_domain::pending_edits::PendingEdit;
    use lumio_grid::GridAction;
    use serde_json::json;

    let c = ui.global::<CollUi>();
    let open = || {
        nav.select_collection("s1", "shop", "staged");
        let id = tabs.shown_id().expect("view");
        let docs = (0..3).map(|i| serde_json::value::RawValue::from_string(format!(r#"{{"_id":{{"$numberInt":"{i}"}},"name":"n{i}"}}"#)).unwrap()).collect();
        tabs.apply(ui, id, 1, Some(Ok(3)), Ok(PageResult { docs, used_skip: 0, loaded: None }), 1);
        id
    };
    let stage = |id: u64, row: usize, text: &str| {
        tabs.grid_action(id, View::Table, GridAction::EditCell { row, path: "name".into() });
        tabs.grid_action(id, View::Table, GridAction::CommitEdit { row, path: "name".into(), text: text.into(), advance: false });
    };
    let ns = || ("s1".to_string(), "shop".to_string(), "staged".to_string());
    prefs.set("stage-cell-edits", "true");
    let id = open();
    stage(id, 0, "a");
    let a = PendingEdit { id_json: gb::copy_id(id, 0).unwrap(), path: "name".into(), before: Some(json!("n0")), after: json!("a") };
    c.invoke_commit_pending();
    assert!(c.get_busy(), "committing");
    // edits_staged_during_a_commit_survive_it
    stage(id, 1, "b");
    assert_eq!(c.get_pending_count(), 2);
    // a_second_commit_is_refused_after_a_view_switch
    nav.select_collection("s1", "shop", "other");
    let back = open();
    assert_ne!(back, id, "a new view");
    assert!(!c.get_busy());
    c.invoke_commit_pending();
    assert!(!c.get_busy(), "refused: the namespace's commit is still running");
    tabs.pending_committed(ui, id, ns(), Committed { attempted: vec![a.clone()], written: vec![a], ..Committed::default() });
    assert_eq!(c.get_pending_count(), 1, "the edit staged meanwhile stays");
    assert!(c.get_table_rows().row_data(1).unwrap().iter().any(|cell| cell.6 == "b" && cell.3), "still drawn as pending");
    // Free again once it answered.
    tabs.apply(ui, back, 2, Some(Ok(3)), Ok(PageResult { docs: Vec::new(), used_skip: 0, loaded: None }), 1);
    c.invoke_commit_pending();
    assert!(c.get_busy(), "a new commit starts");
    tabs.pending_committed(ui, back, ns(), Committed::default());
    c.invoke_discard_pending();
    prefs.set("stage-cell-edits", "false");
    nav.select_collection("s1", "shop", "users");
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
    assert!(crate::controllers::grid_menu::rows_with_children(ui).iter().any(|r| r.id == "copy_csv" && r.label.key == "context_menu_copy_selected_csv"));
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
    let nav = Nav::new(b.clone(), sessions.clone());
    let palette = Palette::new(b.clone(), sessions.clone(), nav.clone());
    palette.wire(&ui);
    let settings = crate::controllers::settings::Settings::new(b.clone(), prefs.clone(), sessions.clone());
    settings.wire(&ui);
    let commands = crate::controllers::commands::Commands::new(b.clone(), sessions.clone(), tabs.clone(), settings, nav.clone());
    commands.wire(&ui);
    // No session at start-up: the title shows 0.6.0's breadcrumb "Not connected" before any context change.
    assert_eq!(ui.global::<ShellUi>().get_title_crumb(), "Not connected");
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
    nav.set_links(NavLinks { tabs: tabs.clone(), query: query.clone(), server: server.clone(), docs: docs.clone() });
    nav.wire(&ui);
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
    // The focused input leaves Up / Down / Enter to the palette.
    slint::platform::update_timers_and_animations();
    assert_eq!(sh.get_palette_active(), 0);
    key(&ui, slint::platform::Key::DownArrow, false);
    assert_eq!(sh.get_palette_active(), 1, "Down moves the selection");
    key(&ui, slint::platform::Key::UpArrow, false);
    assert_eq!(sh.get_palette_active(), 0, "Up moves it back");
    input(&ui, "Type a command, or jump to a database or collection…").set_accessible_value("abou");
    assert!(sh.get_palette_count() >= 1, "About is found (keywords can surface more rows)");
    let first = sh.get_palette_rows().iter().find(|r| !r.header).unwrap();
    let label: String = first.parts.iter().map(|p| p.text.to_string()).collect();
    assert_eq!(label, "About");
    assert!(first.parts.iter().any(|p| p.hit && p.text == "Abou"), "the match is highlighted");
    key(&ui, slint::platform::Key::Return, false);
    assert_eq!(sh.get_modal(), "about", "Enter runs About, which replaces the palette");
    sh.set_modal("".into());

    // Own title bar by default off macOS; the View menu / palette toggle flips it.
    assert_eq!(sh.get_native_frame(), cfg!(target_os = "macos"));
    sh.invoke_set_native_frame(false);
    title_bar_behaviour(&ui);
    fonts_are_bundled();
    sh.invoke_set_native_frame(true);
    assert!(sh.get_native_frame());
    assert!(find_all(&ui, "Minimize", AccessibleRole::Button).is_empty(), "no own window buttons with the system frame");
    sh.invoke_set_native_frame(false);
    assert!(ui.window().is_visible());

    // Welcome (no session yet): the Atlas fold.
    crate::controllers::server::ui_tests::atlas_fold_flow(&ui, &server);
    crate::controllers::server::ui_tests::host_tab_flow(&ui, &nav, &server);
    collection_tab_behaviour(&ui, &nav, &tabs, &prefs);
    inline_edit_flow(&ui, &nav, &tabs, &docs, &prefs);
    staged_commit_flow(&ui, &nav, &tabs, &prefs);
    data_view_cache_flow(&ui, &nav, &tabs, &docs);
    collection_views_flow(&ui, &nav, &tabs, &docs);
    crate::controllers::server::ui_tests::watch_and_compare_flow(&ui, &nav, &server);
    crate::controllers::server::ui_tests::tools_flow(&ui, &server);
    collection_links_flow(&ui, &bridge, &nav, &tabs, &docs, &sessions, &prefs);
    crate::controllers::query::ui_tests::query_tab_flow(&ui, &nav, &query, &prefs);
    crate::controllers::query::ui_tests::log_tab_flow(&ui, &nav, &server);
    crate::controllers::query::ui_tests::session_switch_flow(&ui, &nav, &query);
    workspace_restore_flow(&ui, &bridge, &nav, &tabs, &sessions, &prefs, &query, &palette);
    commands.set_links(server.clone(), docs.clone());
    commands.set_query(query.clone());
    palette.set_query(query.clone());
    shell_commands_flow(&ui, &nav, &commands, &server, &prefs);
    tab_bar_flow(&ui, &nav, &sessions);
    document_tab_save_flow(&ui, &nav, &commands);
    closing_a_session_releases_its_query_editors_and_watch_streams(&ui, &nav, &sessions, &server);
    sidebar_and_gridfs_flow(&ui, &nav, &tabs, &sessions);

    drop(ui);
    let _ = std::fs::remove_dir_all(&root);
}

/// Collection tab ↔ document screens, Watch, background tasks, column chooser, reset layout,
/// remembered reference choice and the workspace snapshot (no event loop: pages are delivered by hand).
fn collection_links_flow(ui: &AppWindow, b: &Bridge, nav: &std::sync::Arc<Nav>, tabs: &std::sync::Arc<CollectionTabs>, docs: &std::sync::Arc<crate::controllers::docs::Docs>, sessions: &std::sync::Arc<Sessions>, prefs: &std::sync::Arc<crate::prefs::Prefs>) {
    use crate::controllers::collection_query::PageResult;
    use crate::controllers::grid_bridge::{self as gb, View};
    use crate::controllers::grid_layout::{load_layout, LAYOUT_KEY};
    use crate::controllers::workspace::{Workspace, SNAPSHOT_KEY};
    use crate::{BulkUi, DocsUi, ExportUi, ToolsUi, WorkspaceUi};
    use lumio_grid::GridAction;

    let c = ui.global::<CollUi>();
    let d = ui.global::<DocsUi>();
    let n = ui.global::<NavUi>();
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
    nav.session_connected(&sid);
    nav.select_collection(&sid, "shop", "items");
    let id = tabs.shown_id().expect("the items view");
    tabs.apply(ui, id, 1, Some(Ok(10)), Ok(PageResult { docs: raw_docs(10), used_skip: 0, loaded: None }), 3);

    // ---- row menu → document form / duplicate / Watch -------------------------------------------
    tabs.grid_action(id, View::Table, GridAction::ContextMenu { row: 3, path: Some("name".into()), x: 5.0, y: 5.0 });
    let enabled = |key: &str| crate::controllers::grid_menu::rows_with_children(ui).iter().any(|r| r.id == key && r.enabled);
    for key in ["open", "watch_doc", "duplicate", "new_doc", "export_sel", "export_filter", "update_sel", "update_filter", "delete_filter"] {
        assert!(enabled(key), "row menu offers {key}");
    }
    let close_shown = || n.invoke_close_work(n.get_work_tabs().row_data(n.get_active_work() as usize).expect("shown work tab").id);
    c.invoke_menu_action("open".into());
    assert_eq!(n.get_work_kind(), "document", "Open document opens a document tab");
    close_shown();
    assert!(n.get_on_destination());
    tabs.grid_action(id, View::Table, GridAction::NewDocument);
    assert_eq!(n.get_work_kind(), "document", "Insert opens a new document");
    assert_eq!(d.get_screen(), "", "not a window-level screen");
    close_shown();

    tabs.grid_action(id, View::Table, GridAction::ContextMenu { row: 3, path: Some("name".into()), x: 5.0, y: 5.0 });
    c.invoke_menu_action("watch_doc".into());
    let shown = n.get_work_tabs().row_data(n.get_active_work() as usize).expect("watch tab shown");
    assert_eq!((shown.kind.as_str(), shown.title.key.as_str()), ("watch", "tab_bar_watch_title"));
    assert!(shown.title.arg.starts_with("items / "), "{}", shown.title.arg);
    n.invoke_close_work(shown.id);
    assert!(n.get_on_destination(), "closing the last work tab shows the destination");
    assert_eq!(tabs.shown_id(), Some(id), "the same view comes back");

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
    assert_eq!(n.get_collection_view(), "indexes", "the Indexes view of the collection page");
    assert_eq!(tabs.shown_target(), None, "the data view is not on screen");
    n.invoke_set_collection_view("data".into());
    assert_eq!(tabs.shown_id(), Some(id));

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

    // ---- Ctrl+Z reaching the grid unhandled is taken by the tab ------------------------------------
    let key = |t: &str, mods: i32| (0, 0.0, 9, mods, 0, slint::SharedString::from(t), 0.0, 0.0, 0.0);
    assert!(c.invoke_table_event(key("z", 1)), "Ctrl+Z is handled (undo)");
    assert!(!c.invoke_table_event(key("z", 3)), "Ctrl+Shift+Z is not undo");

    // ---- column chooser + reset layout ---------------------------------------------------------------
    tabs.grid_action(id, View::Table, GridAction::HeaderMenu { path: "name".into(), x: 0.0, y: 0.0 });
    c.invoke_menu_action("columns".into());
    let name_row = c.get_menu().iter().find(|r| r.label.arg == "name").expect("name listed");
    assert_eq!(name_row.check, 2, "a shown column is checked");
    let col = name_row.id.to_string();
    assert!(c.get_menu().iter().any(|r| r.label.arg == "_id" && !r.enabled), "_id cannot be hidden");
    c.invoke_menu_action(col.into());
    assert!(gb::table_layout(id).unwrap().hidden.contains(&"name".to_string()));
    assert_eq!(c.get_menu().iter().find(|r| r.label.arg == "name").map(|r| r.check), Some(1), "the reopened chooser shows it unchecked");
    assert_eq!(load_layout(prefs.get(LAYOUT_KEY).as_deref(), &format!("{sid}/shop/items")).unwrap().hidden, ["name"]);
    c.invoke_menu_action("reset_layout".into());
    assert!(load_layout(prefs.get(LAYOUT_KEY).as_deref(), &format!("{sid}/shop/items")).is_none(), "the remembered layout is forgotten");
    assert!(gb::table_layout(id).unwrap().hidden.is_empty());

    // ---- workspace: the snapshot names the saved connection; the offer and its two stages ------------
    let vault = crate::controllers::vault::Vault::new(b.clone());
    let ws = Workspace::new(b.clone(), prefs.clone(), tabs.clone(), sessions.clone(), vault, nav.clone());
    ws.wire(ui);
    prefs.set(SNAPSHOT_KEY, "");
    ws.init(); // nothing to offer: settles and starts saving
    let snap = lumio_domain::workspace_snapshot::parse_snapshot(prefs.get(SNAPSHOT_KEY).as_deref()).expect("snapshot written");
    assert_eq!(snap.tabs.len(), 1);
    assert_eq!((snap.tabs[0].conn_id, snap.tabs[0].coll.as_deref()), (5, Some("items")));
    assert_eq!(snap.tabs[0].filter_text, "{name: 'n3'}", "the typed filter is kept");
    // Nothing changed since: the snapshot is not built again (the marker stays).
    prefs.set(SNAPSHOT_KEY, "unchanged");
    ws.save_now();
    assert_eq!(prefs.get(SNAPSHOT_KEY).as_deref(), Some("unchanged"));

    let w = ui.global::<WorkspaceUi>();
    let prod: lumio_core::registry::SavedConnection = serde_json::from_value(serde_json::json!({ "id": 9, "label": "Main", "host": "h", "environment": "prod" })).unwrap();
    let old = lumio_domain::workspace_snapshot::parse_snapshot(Some(r#"{"version":1,"tabs":[{"kind":"collection","connId":9,"db":"a","coll":"b","filterText":"","scriptText":""},{"kind":"collection","connId":4,"db":"x","coll":"y","filterText":"","scriptText":""}],"activeTab":0}"#)).unwrap();
    let ws2 = Workspace::new(b.clone(), prefs.clone(), tabs.clone(), sessions.clone(), crate::controllers::vault::Vault::new(b.clone()), nav.clone());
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
    nav: &std::sync::Arc<Nav>,
    commands: &std::sync::Arc<crate::controllers::commands::Commands>,
    server: &std::sync::Arc<crate::controllers::server::ServerTabs>,
    prefs: &std::sync::Arc<crate::prefs::Prefs>,
) {
    use slint::platform::Key;

    let sh = ui.global::<ShellUi>();
    let n = ui.global::<NavUi>();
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

    // ---- Go to / work tabs: next / previous wrap, Ctrl+F4 closes the shown one ---------------------
    nav.select_collection("s1", "shop", "orders");
    let q1 = nav.open_query(Some("s1"), Some("shop"), "db.a.find()", None).expect("query tab");
    let q2 = nav.open_query(Some("s1"), Some("shop"), "db.b.find()", None).expect("query tab");
    assert_eq!((n.get_work_tabs().row_count(), n.get_active_work()), (2, 1));
    assert!(sh.invoke_run("goto.nextTab".into()));
    assert_eq!(n.get_active_work(), 0, "wraps to the first work tab");
    // Ctrl+Shift+Tab (Backtab) through the root key handler goes back.
    let backtab: slint::SharedString = char::from(Key::Backtab).to_string().into();
    assert!(sh.invoke_global_key(backtab, true, true, false, false));
    assert_eq!(n.get_active_work(), 1);
    assert!(!sh.invoke_global_key("q".into(), true, false, false, false), "unbound keys go on to the widget");
    // Go to › Data shows the destination again; Run needs a shown query tab.
    assert!(sh.invoke_run("goto.data".into()));
    assert!(n.get_on_destination() && n.get_work_kind() == "");
    commands.push_status();
    assert!(sh.get_goto_checked().row_data(2).unwrap_or_default(), "Go to › Data is checked");
    assert!(!sh.invoke_run("query.run".into()), "no query tab shown: Run is disabled");
    assert!(!sh.invoke_run("view.closeWorkTab".into()), "the destination cannot be closed");
    // Ctrl+F4 closes the shown work tab.
    nav.activate_work(q2);
    let f4: slint::SharedString = char::from(Key::F4).to_string().into();
    assert!(sh.invoke_global_key(f4, true, false, false, false));
    assert_eq!(n.get_work_tabs().row_count(), 1);
    assert_eq!(n.get_work_tabs().row_data(0).map(|t| t.id), Some(q1 as i32));
    nav.close_work(q1);

    // ---- View settings: same prefs keys and values as 0.6.0 -----------------------------------
    sh.invoke_set_collection_sort("asc".into());
    assert_eq!(sh.get_collection_sort(), "asc");
    assert_eq!(prefs.get("collection-sort").as_deref(), Some("asc"));
    sh.invoke_set_show_system_dbs(true);
    assert_eq!(prefs.get("show-system-databases").as_deref(), Some("true"));
    assert!(sh.invoke_run("view.toggleWrap".into()));
    assert!(sh.get_wrap_long_lines());
    assert_eq!(prefs.get("wrap-long-lines").as_deref(), Some("true"));
    // View › Review cell edits before saving (0.6.0 `stage-cell-edits`, default off = write at once).
    assert!(!sh.get_stage_cell_edits());
    sh.invoke_set_stage_cell_edits(true);
    assert!(sh.get_stage_cell_edits());
    assert_eq!(prefs.get("stage-cell-edits").as_deref(), Some("true"));
    sh.invoke_set_collection_sort("default".into());
    sh.invoke_set_show_system_dbs(false);
    sh.invoke_set_wrap(false);

    // ---- panel header: the collection data view's 0.6.0 entries, breadcrumb, hints ------
    nav.select_collection("s1", "shop", "orders");
    commands.push_status();
    let ids = |m: slint::ModelRc<crate::ToolbarItem>| m.iter().map(|i| i.id.to_string()).collect::<Vec<_>>();
    assert_eq!(ids(sh.get_toolbar_items()), ["file.refresh", "file.import", "file.export", "query.watch"]);
    assert_eq!(sh.get_toolbar_primary().id, "file.newDocument");
    assert_eq!(ids(sh.get_toolbar_more()), ["query.aggregate", "grid.focusFilter", "view.toggleWrap", "view.toggleSavedQueries", "view.resetLayout"]);
    // ⋯ › Find runs the Mod+F handler: the quick search takes focus.
    let seq = ui.global::<crate::CollUi>().get_search_focus_seq();
    assert!(sh.get_toolbar_more().iter().any(|i| i.id == "grid.focusFilter" && i.enabled));
    sh.invoke_run("grid.focusFilter".into());
    assert_eq!(ui.global::<crate::CollUi>().get_search_focus_seq(), seq.wrapping_add(1));
    assert_eq!(sh.get_toolbar_items().row_data(0).unwrap().hint, "F5");
    assert_eq!(sh.get_toolbar_crumb().iter().collect::<Vec<_>>(), ["shop", "orders"]);
    let q = nav.open_query(Some("s1"), Some("shop"), "db.a.find()", None).expect("query tab");
    commands.push_status();
    assert_eq!(sh.get_toolbar_items().row_count(), 0, "a query tab has no header actions");
    assert_eq!(sh.get_toolbar_primary().id, "");
    nav.close_work(q);

    // ---- sidebar width: clamped to 160–600 px, prefs `sidebar-width-px` -----------------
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
    // `toggle:stageEdits` flips the setting (0.6.0 VIEW_TOGGLES).
    ui.invoke_open_palette();
    input(ui, "Type a command, or jump to a database or collection…").set_accessible_value("review cell edits");
    let first = sh.get_palette_rows().iter().find(|r| !r.header).unwrap();
    assert_eq!(first.parts.iter().map(|p| p.text.to_string()).collect::<String>(), "Review cell edits before saving");
    sh.invoke_palette_run(0);
    assert!(!sh.get_stage_cell_edits(), "toggled back off");
    assert_eq!(prefs.get("stage-cell-edits").as_deref(), Some("false"));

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

/// 0.6.0 `collectionViews` / `pendingFilter` on a session of its own: one cached view per session,
/// eviction, version bump, the one-shot pending filter, a late page of an evicted view.
fn data_view_cache_flow(ui: &AppWindow, nav: &std::sync::Arc<Nav>, tabs: &std::sync::Arc<CollectionTabs>, docs: &std::sync::Arc<crate::controllers::docs::Docs>) {
    use crate::controllers::collection_query::PageResult;
    use crate::controllers::grid_bridge as gb;
    let c = ui.global::<CollUi>();
    let page = |n: usize| Ok(PageResult { docs: raw_docs(n), used_skip: 0, loaded: None });
    nav.session_opened("s2", false);
    nav.session_connected("s2");

    // show_reuses_the_session_view_across_host_and_back
    nav.select_collection("s2", "shop", "a");
    let a = tabs.shown_id().expect("view of a");
    tabs.apply(ui, a, 1, Some(Ok(3)), page(3), 1);
    assert_eq!(c.get_table_rows().row_count(), 3);
    nav.select_host("s2");
    assert_eq!(tabs.shown_target(), None);
    assert_eq!(c.get_table_rows().row_count(), 0, "no grid model while the data view is hidden");
    assert_eq!(gb::doc_count(a), 3, "the session's view stays cached");
    nav.select_collection("s2", "shop", "a");
    assert_eq!(tabs.shown_id(), Some(a));
    assert!(!c.get_busy(), "a cached view is not reloaded");
    assert_eq!(c.get_table_rows().row_count(), 3);

    // version_bump_resets_the_typed_filter
    // (Typed into the filter box: the field's binding plus its `edited`.)
    c.set_filter_text("{x: 1}".into());
    c.invoke_draft_changed("filter".into(), "{x: 1}".into());
    nav.bump_shown_collection();
    let a2 = tabs.shown_id().expect("fresh view");
    assert_ne!(a2, a, "a version bump is a new view");
    assert_eq!(c.get_filter_text(), "", "typed filter reset");
    assert!(c.get_busy(), "the fresh view loads");
    assert_eq!(gb::doc_count(a), 0, "the old version's grid views are gone");

    // show_another_collection_evicts_and_removes_grid_views
    tabs.apply(ui, a2, 1, Some(Ok(5)), page(5), 1);
    assert_eq!(gb::doc_count(a2), 5);
    nav.select_collection("s2", "shop", "b");
    let b = tabs.shown_id().expect("view of b");
    assert_eq!(gb::doc_count(a2), 0, "switching collection evicts the session's view");

    // a_page_of_the_previous_collection_arriving_late_is_dropped (Review Focus 5)
    tabs.apply(ui, b, 1, Some(Ok(2)), page(2), 1);
    tabs.apply(ui, a2, 2, Some(Ok(9)), page(9), 1);
    assert_eq!(tabs.shown_target(), Some(("s2".into(), "shop".into(), "b".into())));
    assert_eq!(gb::doc_count(b), 2);
    assert_eq!(gb::doc_count(a2), 0, "the evicted view stays gone");
    assert_eq!(c.get_table_rows().row_count(), 2);

    // pending_filter_is_applied_once
    tabs.set_pending_filter("s2", "shop", "c", "{k: 1}".into());
    nav.select_collection("s2", "shop", "c");
    assert_eq!(c.get_filter_text(), "{k: 1}", "a new view presets the pending filter");
    assert_eq!(c.get_chips().row_count(), 1, "and applies it");
    nav.select_collection("s2", "shop", "d");
    nav.select_collection("s2", "shop", "c");
    assert_eq!(c.get_filter_text(), "", "taken once");
    let cv = tabs.shown_id();
    tabs.set_pending_filter("s2", "shop", "c", "{k: 2}".into());
    nav.select_host("s2");
    nav.select_collection("s2", "shop", "c");
    assert_eq!(tabs.shown_id(), cv, "an existing view");
    assert_eq!(c.get_filter_text(), "{k: 2}", "types the pending filter");
    assert_eq!(c.get_chips().iter().next().map(|ch| ch.value.to_string()).as_deref(), Some("2"), "and applies it");

    // The sidebar's Indexes on another collection goes straight to the admin view: no Data view is built
    // on the way, the session's cached view (typed filter, page) and its rows stay.
    nav.select_collection("s2", "shop", "f");
    let fv = tabs.shown_id().expect("view of f");
    tabs.apply(ui, fv, 1, Some(Ok(4)), page(4), 1);
    assert_eq!(gb::doc_count(fv), 4);
    docs.request_admin("s2", "shop", "e", "indexes");
    let n = ui.global::<NavUi>();
    assert_eq!((n.get_dest_label().as_str(), n.get_collection_view().as_str()), ("shop.e", "indexes"));
    assert_eq!(tabs.shown_id(), None, "no Data view for e");
    assert_eq!(gb::doc_count(fv), 4, "the session's cached view is untouched");
    nav.select_collection("s2", "shop", "f");
    assert_eq!(tabs.shown_id(), Some(fv), "and still cached");
    assert!(!c.get_busy(), "not reloaded");
}

fn key(ui: &AppWindow, k: impl Into<slint::SharedString>, control: bool) {
    use slint::platform::{Key, WindowEvent};
    let k: slint::SharedString = k.into();
    if control {
        ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
    }
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: k.clone() });
    ui.window().dispatch_event(WindowEvent::KeyReleased { text: k });
    if control {
        ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
    }
}

/// The panel header's view switcher (ViewSwitcher.test.ts, CollectionTab.test.ts) and the panes it picks.
fn collection_views_flow(ui: &AppWindow, nav: &std::sync::Arc<Nav>, tabs: &std::sync::Arc<CollectionTabs>, docs: &std::sync::Arc<crate::controllers::docs::Docs>) {
    use crate::controllers::nav::CollectionView;
    let n = ui.global::<NavUi>();
    let selected = || ["Data", "Schema", "Indexes", "Info"].map(|l| find(ui, l, AccessibleRole::Tab).accessible_item_selected().unwrap_or_default());

    // view_switcher_selects_and_arrows
    nav.select_collection_view("s2", "shop", "f", CollectionView::Schema);
    find(ui, "Views", AccessibleRole::TabList);
    assert_eq!(selected(), [false, true, false, false], "a tablist with the active view selected");
    // (Change handlers left pending by earlier steps run from the event loop; run them before the click
    // focuses the switcher, or the root's `changed any-overlay` would take the focus back.)
    slint::platform::update_timers_and_animations();
    find(ui, "Indexes", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(n.get_collection_view(), "indexes", "clicking a view switches to it");
    key(ui, slint::platform::Key::RightArrow, false);
    assert_eq!(n.get_collection_view(), "info");
    key(ui, slint::platform::Key::LeftArrow, false);
    assert_eq!(n.get_collection_view(), "indexes");
    key(ui, slint::platform::Key::End, false);
    assert_eq!(n.get_collection_view(), "info");
    key(ui, slint::platform::Key::RightArrow, false);
    assert_eq!(n.get_collection_view(), "data", "wraps around");
    nav.show_collection_view(CollectionView::Schema);
    find(ui, "Schema", AccessibleRole::Tab).invoke_accessible_default_action();
    key(ui, slint::platform::Key::Home, false);
    assert_eq!(n.get_collection_view(), "data");

    // CollectionTab.test.ts: renders the view chosen in nav: Info has no Create index; Indexes shows it
    nav.show_collection_view(CollectionView::Info);
    let create = || ElementQuery::from_root(ui).match_descendants().match_accessible_label("+ Create index").match_accessible_role(AccessibleRole::Button).find_first();
    assert!(create().is_none());
    // (The testing backend reports an element inside a repeater several times: count places.)
    let mut places: Vec<(i32, i32)> = find_all(ui, "Indexes", AccessibleRole::Tab).iter().map(|e| (e.absolute_position().x as i32, e.absolute_position().y as i32)).collect();
    places.sort_unstable();
    places.dedup();
    assert_eq!(places.len(), 1, "no own sub-tab strip: only the header's");
    nav.show_collection_view(CollectionView::Indexes);
    assert!(create().is_some());
    assert_eq!(crate::bridge::lock(&docs.admin).as_ref().map(|_| ()), Some(()), "the Indexes pane loads");

    // selecting_another_collection_returns_to_data
    nav.select_collection("s2", "shop", "g");
    assert_eq!(n.get_collection_view(), "data");
    assert!(crate::bridge::lock(&docs.admin).is_none(), "the pane's state is dropped");
    assert_eq!(tabs.shown_target(), Some(("s2".into(), "shop".into(), "g".into())));

    // mod4_from_host_opens_schema
    nav.select_host("s2");
    assert_eq!(n.get_page(), "host");
    key(ui, "4", true);
    assert_eq!((n.get_page().as_str(), n.get_dest_label().as_str(), n.get_collection_view().as_str()), ("collection", "shop.g", "schema"));
    find(ui, "Re-sample", AccessibleRole::Button);
    nav.show_collection_view(CollectionView::Data);
}

/// 0.6.0 `activeDocumentForm`: Save (`query.save`, Ctrl+S) is enabled on a savable document tab and saves it.
fn document_tab_save_flow(ui: &AppWindow, nav: &std::sync::Arc<Nav>, commands: &std::sync::Arc<crate::controllers::commands::Commands>) {
    use crate::controllers::nav::DocMode;
    let f = ui.global::<crate::DocFormUi>();
    nav.select_collection("s1", "shop", "orders");
    assert!(!commands.enabled(ui, "query.save"), "nothing to save on the destination");
    let id = nav.open_document(Some("s1"), "shop", "orders", DocMode::Insert, None).expect("document tab");
    assert!(commands.enabled(ui, "query.save"), "a savable document tab enables Save");
    slint::platform::update_timers_and_animations();
    key(ui, "s", true);
    assert!(f.get_saving(), "Ctrl+S saves the form");
    assert!(!commands.enabled(ui, "query.save"), "not while saving");
    nav.close_work(id);
}

/// TabBar.test.ts: destination first, "+" opens Query 1, a work tab of another session focuses it,
/// a PROD session's dot is red.
fn tab_bar_flow(ui: &AppWindow, nav: &std::sync::Arc<Nav>, sessions: &std::sync::Arc<Sessions>) {
    let n = ui.global::<NavUi>();
    nav.select_collection("s1", "shop", "orders");
    assert_eq!(n.get_work_tabs().row_count(), 0);

    // tab_bar_destination_then_work_tabs
    let dest = find(ui, "shop.orders", AccessibleRole::Tab);
    assert!(dest.accessible_item_selected().unwrap_or_default(), "the destination tab is shown");
    assert!(find_all(ui, "Close tab", AccessibleRole::Button).is_empty(), "the destination is not closable");
    button(ui, "New aggregate query").invoke_accessible_default_action();
    let t = n.get_work_tabs().row_data(0).expect("query tab");
    assert_eq!((t.kind.as_str(), t.title.key.as_str(), t.title.arg.as_str()), ("query", "tab_bar_query_title", "1"));
    let (d, q) = (find(ui, "shop.orders", AccessibleRole::Tab), find(ui, "Query #1", AccessibleRole::Tab));
    assert!(d.absolute_position().x < q.absolute_position().x, "destination first, then the work tabs");
    assert_eq!(n.get_work_tabs().row_count(), 1);
    // (The testing backend reports an element inside the Flickable's repeater several times: count places.)
    let mut places: Vec<(i32, i32)> = find_all(ui, "Close tab", AccessibleRole::Button).iter().map(|e| (e.absolute_position().x as i32, e.absolute_position().y as i32)).collect();
    places.dedup();
    assert_eq!(places.len(), 1, "one closable work tab");
    n.invoke_close_work(t.id);

    // clicking_a_work_tab_of_another_session_focuses_it
    let q2 = nav.open_query(Some("s2"), Some("shop"), "db.x.find()", None).expect("query on s2");
    // (From the destination: focusing a session while a query tab is shown would re-bind that tab.)
    nav.show_destination();
    nav.select_collection("s1", "shop", "orders");
    assert_eq!(nav.active_session_id().as_deref(), Some("s1"));
    find(ui, "Query #1", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(nav.active_session_id().as_deref(), Some("s2"), "the tab's session is focused");
    assert_eq!(n.get_work_kind(), "query");
    nav.close_work(q2);

    // prod_work_tab_dot_is_red
    let req = crate::conn_form::ConnectRequest {
        conn_id: Some(9),
        label: "Prod".into(),
        uri: "mongodb://localhost:1".into(),
        read_only: false,
        ssh: None,
        environment: "prod".into(),
        color: "#3b82f6".into(),
        mcp_access: String::new(),
        proxy: None,
    };
    sessions.focus_or_open(req, |_, _| {});
    let sid = lumio_domain::session::saved_session_id(9);
    nav.session_connected(&sid);
    assert!(n.get_prod(), "the PROD focus draws the red edge");
    let q = nav.open_query(Some(&sid), Some("x"), "db.x.find()", None).expect("query on prod");
    assert_eq!(n.get_work_tabs().row_data(0).map(|t| t.dot), Some(ui.global::<crate::Theme>().get_error()));
    nav.close_work(q);
    sessions.close_session(&sid);
}

/// Review Focus 1: closing the session of the shown work tab releases its editors and streams.
fn closing_a_session_releases_its_query_editors_and_watch_streams(ui: &AppWindow, nav: &std::sync::Arc<Nav>, sessions: &std::sync::Arc<Sessions>, server: &std::sync::Arc<crate::controllers::server::ServerTabs>) {
    use crate::controllers::nav_ctl::watch_scope;
    use crate::controllers::query::editor;
    let n = ui.global::<NavUi>();
    let req = crate::conn_form::ConnectRequest {
        conn_id: Some(10),
        label: "Ten".into(),
        uri: "mongodb://localhost:1".into(),
        read_only: false,
        ssh: None,
        environment: String::new(),
        color: String::new(),
        mcp_access: String::new(),
        proxy: None,
    };
    sessions.focus_or_open(req, |_, _| {});
    let sid = lumio_domain::session::saved_session_id(10);
    nav.session_connected(&sid);
    let other = nav.open_query(Some("s1"), Some("shop"), "db.keep.find()", None).expect("query on s1");
    nav.open_watch(Some(&sid), Some("app".into()), Some("orders".into()), None, "changes");
    let scope = nav.snapshot().shown_work().and_then(watch_scope).expect("watch tab");
    let q = nav.open_query(Some(&sid), Some("app"), "db.orders.find()", None).expect("query on ten");
    assert_eq!(editor::text(q), "db.orders.find()");
    assert!(server.watch.is_open(&scope));
    sessions.close_session(&sid);
    assert_eq!(editor::text(q), "", "the query editor is released");
    assert!(!server.watch.is_live(&scope) && !server.watch.is_open(&scope), "the watch stream is released");
    assert_eq!(n.get_work_tabs().row_count(), 1, "only the other session's tab is left");
    assert_eq!(n.get_work_tabs().row_data(0).map(|t| t.id), Some(other as i32));
    assert_eq!(n.get_active_work(), 0, "the shown tab was removed: its surviving neighbour shows");
    assert_eq!(editor::text(other), "db.keep.find()");
    nav.close_work(other);
}

/// The sidebar drives the destination: a database row opens the database page and toggles, the
/// Overview row selects the host page, a GridFS `.files` collection shows the GridFS panel.
fn sidebar_and_gridfs_flow(ui: &AppWindow, nav: &std::sync::Arc<Nav>, tabs: &std::sync::Arc<CollectionTabs>, sessions: &std::sync::Arc<Sessions>) {
    let n = ui.global::<NavUi>();
    let sg = ui.global::<SessionsUi>();
    let req = crate::conn_form::ConnectRequest {
        conn_id: Some(11),
        label: "Media".into(),
        uri: "mongodb://localhost:1".into(),
        read_only: false,
        ssh: None,
        environment: String::new(),
        color: String::new(),
        mcp_access: String::new(),
        proxy: None,
    };
    sessions.focus_or_open(req, |_, _| {});
    let sid = lumio_domain::session::saved_session_id(11);
    sessions.set_test_tree(&sid, &[("media", &["fs.files", "fs.chunks", "photos"])]);
    nav.session_connected(&sid);
    let row = |kind: i32, text: &str| sg.get_rows().iter().position(|r| r.kind == kind && r.text == text).unwrap_or_else(|| panic!("row {kind} {text}"));

    // sidebar_db_click_opens_the_database_page_and_toggles
    let db = row(1, "media");
    sg.invoke_row_clicked(db as i32);
    assert_eq!((n.get_page().as_str(), n.get_dest_label().as_str()), ("database", "media"));
    assert_eq!(ui.global::<crate::DbUi>().get_db(), "media", "the database pane loads");
    let r = sg.get_rows().row_data(row(1, "media")).unwrap();
    assert!(r.expanded && r.active, "opened in the tree and selected");
    sg.invoke_row_clicked(row(1, "media") as i32);
    assert!(!sg.get_rows().row_data(row(1, "media")).unwrap().expanded, "a second click closes it");
    assert_eq!(n.get_page(), "database");

    // overview_row_selects_host
    let ov = sg.get_rows().iter().position(|r| r.kind == 5 && sg.get_rows().row_data(row(1, "media")).is_some_and(|d| d.session == r.session)).expect("Overview row");
    sg.invoke_row_clicked(ov as i32);
    assert_eq!((n.get_page().as_str(), n.get_dest_label().as_str()), ("host", "Media"));
    assert!(sg.get_rows().row_data(ov).unwrap().active);

    // gridfs_files_collection_shows_the_gridfs_panel
    sg.invoke_row_clicked(row(1, "media") as i32);
    sg.invoke_row_clicked(row(2, "fs.files") as i32);
    assert_eq!((n.get_page().as_str(), n.get_collection_view().as_str()), ("collection", "data"));
    assert!(n.get_gridfs(), "a bucket's .files collection shows the GridFS panel");
    assert_eq!(ui.global::<crate::GridfsUi>().get_bucket(), "media.fs");
    assert_eq!(tabs.shown_target(), None, "no document grid for it");
    find(ui, "Search filename…", AccessibleRole::TextInput);
    sg.invoke_row_clicked(row(2, "photos") as i32);
    assert!(!n.get_gridfs());
    assert_eq!(tabs.shown_target(), Some((sid.clone(), "media".into(), "photos".into())));
    sessions.close_session(&sid);
}

/// Workspace restore on the navigation model: one kept collection per connection is selected without
/// focus, filters are typed not run, query tabs ignore the snapshot db, the active entry shows; the
/// palette selects on the item's session; the dev hook drives `Nav`.
#[allow(clippy::too_many_arguments)]
fn workspace_restore_flow(
    ui: &AppWindow,
    b: &Bridge,
    nav: &std::sync::Arc<Nav>,
    tabs: &std::sync::Arc<CollectionTabs>,
    sessions: &std::sync::Arc<Sessions>,
    prefs: &std::sync::Arc<crate::prefs::Prefs>,
    query: &std::sync::Arc<crate::controllers::query::QueryTabs>,
    palette: &std::sync::Arc<Palette>,
) {
    use crate::controllers::nav::{Page, WorkKind};
    use crate::controllers::palette::{collection_id, database_id};
    use crate::controllers::query::editor;
    use crate::controllers::workspace::{collapsed, reopenable, Workspace};
    use lumio_domain::session::saved_session_id;
    use lumio_domain::workspace_snapshot::{PlannedConnection, RestorePlan, SnapshotKind, SnapshotTab};
    use std::sync::atomic::{AtomicBool, Ordering};

    let before = nav.active_session_id();
    let open = |id: u32| {
        let req = crate::conn_form::ConnectRequest {
            conn_id: Some(id),
            label: format!("C{id}"),
            uri: "mongodb://localhost:1".into(),
            read_only: false,
            ssh: None,
            environment: "dev".into(),
            color: String::new(),
            mcp_access: String::new(),
            proxy: None,
        };
        sessions.focus_or_open(req, |_, _| {});
        let sid = saved_session_id(id);
        nav.session_connected(&sid);
        sid
    };
    let t = |conn_id: i64, kind, db: Option<&str>, coll: Option<&str>, filter: &str, script: &str| SnapshotTab {
        kind,
        conn_id,
        db: db.map(Into::into),
        coll: coll.map(Into::into),
        filter_text: filter.into(),
        script_text: script.into(),
    };
    use SnapshotKind::{Collection, Query};
    let ws = Workspace::new(b.clone(), prefs.clone(), tabs.clone(), sessions.clone(), Vault::new(b.clone()), nav.clone());
    ws.set_query(query.clone());
    let (s21, s22, s23) = (open(21), open(22), open(23));
    let plan = |tabs: Vec<SnapshotTab>, active| collapsed(RestorePlan { tab_count: tabs.len(), tabs, active_tab: Some(active), dropped: 0, auto: Vec::new(), confirm: Vec::new() });

    // ---- restore_selects_the_kept_collection_and_shows_the_destination ------------------------------
    let p = plan(
        vec![
            t(21, Collection, Some("shop"), Some("a"), "{x: 1}", ""),
            t(21, Collection, Some("shop"), Some("b"), "{y: 2}", ""),
            t(21, Query, Some("other"), None, "", "db.b.find()"),
            t(22, Collection, Some("log"), Some("events"), "", ""),
            t(22, Query, None, None, "", "db.e.find()"),
        ],
        1,
    );
    assert_eq!(p.tabs.len(), 4, "the evicted collection is gone from the plan");
    for conn in [21, 22] {
        ws.open_tabs(conn, reopenable(&p, conn));
    }
    let snap = nav.snapshot();
    assert_eq!(snap.nav(&s21).and_then(|n| n.selection()), Some(("shop", Some("b"))));
    assert_eq!(snap.active(), Some(s22.as_str()), "restoring a connection does not focus it");
    assert_eq!(tabs.peek_filter_text(&s21, "shop", "b"), "{y: 2}", "typed, not run");
    assert_eq!(tabs.peek_filter_text(&s21, "shop", "a"), "", "the evicted collection left no seed");
    assert!(query.find_by_script(&s21, "db.b.find()").is_some(), "the restored query tab");
    let (open_q, _) = query.open_tabs();
    assert!(open_q.contains(&(s21.clone(), "shop".to_string(), "db.b.find()".to_string())), "the snapshot db has no effect: {open_q:?}");
    ws.focus_target(&p);
    let snap = nav.snapshot();
    assert_eq!((snap.active(), snap.on_destination(), snap.page()), (Some(s21.as_str()), true, Some(Page::Collection)));
    assert_eq!(tabs.shown_target(), Some((s21.clone(), "shop".into(), "b".into())));
    let q22 = snap.work().iter().find(|w| matches!(w.kind, WorkKind::Query { .. }) && w.session == s22).map(|w| w.id).expect("s22 query tab");
    assert_eq!(editor::text(q22), "db.e.find()", "focusing s21 did not re-bind s22's tab");
    // An active query entry shows its tab.
    let mut p2 = p.clone();
    p2.active_tab = Some(3);
    ws.focus_target(&p2);
    let snap = nav.snapshot();
    assert_eq!((snap.active(), snap.shown_work().map(|w| w.id)), (Some(s22.as_str()), Some(q22)));

    // ---- restore_reopens_database_pages ---------------------------------------------------------------
    let p = plan(vec![t(23, Collection, Some("shop"), None, "ignored", "")], 0);
    ws.open_tabs(23, reopenable(&p, 23));
    ws.focus_target(&p);
    let snap = nav.snapshot();
    assert_eq!((snap.active(), snap.page()), (Some(s23.as_str()), Some(Page::Database)));
    assert_eq!(snap.nav(&s23).and_then(|n| n.selection()), Some(("shop", None)));

    // ---- reports_a_failed_reconnect_and_skips_that_connections_tabs ------------------------------------
    let next = std::sync::Arc::new(AtomicBool::new(false));
    let n2 = next.clone();
    let gone = PlannedConnection { conn_id: 99, label: "Gone".into(), environment: lumio_domain::environment::Environment::Dev };
    ws.connect_one(gone, vec![t(99, Collection, Some("x"), Some("y"), "", "")], Box::new(move |_| n2.store(true, Ordering::SeqCst)));
    assert!(next.load(Ordering::SeqCst), "the next connection goes on");
    assert!(ui.get_toasts().iter().any(|t| t.msg.key == "workspace_restore_connect_failed"));
    assert!(nav.snapshot().nav(&saved_session_id(99)).is_none(), "its tabs are skipped");

    // ---- palette_collection_item_selects_on_its_session ------------------------------------------------
    palette.run_id(&collection_id(&s22, "log", "events"));
    let snap = nav.snapshot();
    assert_eq!((snap.active(), snap.page()), (Some(s22.as_str()), Some(Page::Collection)));
    assert_eq!(snap.nav(&s22).and_then(|n| n.selection()), Some(("log", Some("events"))));
    palette.run_id(&database_id(&s21, "shop"));
    let snap = nav.snapshot();
    assert_eq!((snap.active(), snap.page()), (Some(s21.as_str()), Some(Page::Database)));

    // ---- dev_open_coll_with_view_opens_schema (debug builds): `coll:<ns>/schema` selects into the Schema view ---------------------
    #[cfg(debug_assertions)]
    {
        use crate::controllers::dev_open::{apply, parse};
        let n = ui.global::<NavUi>();
        for step in parse("coll:shop.orders/schema").unwrap() {
            apply(nav, b, Some(&s21), &step);
        }
        assert_eq!((n.get_page().as_str(), n.get_collection_view().as_str(), n.get_dest_label().as_str()), ("collection", "schema", "shop.orders"));
        apply(nav, b, None, &parse("dialog:about").unwrap()[0]);
        assert_eq!(ui.global::<ShellUi>().get_modal(), "about");
        ui.global::<ShellUi>().set_modal("".into());
    }

    for s in [&s21, &s22, &s23] {
        sessions.close_session(s);
    }
    if let Some(a) = before {
        nav.focus_session(&a);
    }
}

//! Headless end-to-end test with Slint's testing backend (no window on screen). It drives the
//! `GridDemo` host window compiled by build.rs, which imports the grid through the
//! `@lumio-grid` library path — so it also proves the integration recipe: the glue's models and
//! event handler type-check against types Slint generated for *another* compilation unit.
//! One test function: the platform can only be initialised once per process.

use std::cell::RefCell;
use std::rc::Rc;

use lumio_domain::doc::Doc;
use lumio_grid::GridAction;
use serde_json::json;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use i_slint_backend_testing::ElementHandle;
use slint::{ComponentHandle, LogicalPosition, Model};

slint::include_modules!();

fn docs(n: usize) -> Rc<Vec<Doc>> {
    Rc::new(
        (0..n)
            .map(|i| {
                json!({"_id": {"$oid": format!("{i:024x}")}, "name": format!("user {i}"), "n": {"$numberInt": i.to_string()}, "addr": {"city": "Hanoi"}})
                    .as_object()
                    .unwrap()
                    .clone()
            })
            .collect(),
    )
}

fn press_key(ui: &GridDemo, text: &str) {
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.into() });
    ui.window().dispatch_event(WindowEvent::KeyReleased { text: text.into() });
}

fn click(ui: &GridDemo, x: f32, y: f32) {
    let position = LogicalPosition::new(x, y);
    ui.window().dispatch_event(WindowEvent::PointerMoved { position });
    ui.window().dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    ui.window().dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
}

#[test]
fn grid_end_to_end_headless() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = GridDemo::new().expect("create window");
    ui.window().set_size(slint::LogicalSize::new(900.0, 600.0));
    ui.show().expect("show");

    // ── table ───────────────────────────────────────────────────────────────────────────────
    let grid = lumio_grid::DataTableGrid::new();
    ui.set_table_header(grid.header_model());
    ui.set_table_rows(grid.rows_model());
    ui.set_table_selected(grid.selected_model());
    ui.set_table_state(grid.state_model());
    let g = grid.clone();
    ui.on_table_event(move |e| g.handle_event(e));
    let log = Rc::new(RefCell::new(Vec::<GridAction>::new()));
    let l = log.clone();
    grid.on_action(move |a| l.borrow_mut().push(a.clone()));
    grid.set_docs(docs(1000), None, None);
    slint::platform::update_timers_and_animations();

    assert_eq!(ui.get_table_rows().row_count(), 1000);
    assert_eq!(ui.get_table_header().row_count(), 4);
    // The component reported its real viewport (header 26px + toolbar + status bar removed).
    let vh = grid.core().rows.viewport_h;
    assert!(vh > 300.0 && vh < 600.0, "viewport height from the component: {vh}");

    // Click on the second data row, inside the "name" column. Layout: toolbar ≈ 30-40px, header
    // 26px, rows 24px. Find the y by probing rows until the click selects something.
    let name_x = grid.core().layout().xs[1] + 10.0;
    let mut selected_row = None;
    for y in (40..140).step_by(6) {
        click(&ui, name_x, y as f32);
        if let (Some(r), _) = grid.cursor() {
            selected_row = Some((r, y));
            break;
        }
    }
    let (row, y0) = selected_row.expect("a pointer press on a row reaches the glue");
    assert_eq!(grid.cursor().1.as_deref(), Some("name"), "hit test picked the name column");
    assert_eq!(grid.selected_rows(), vec![row]);
    // One row lower selects the next row.
    click(&ui, name_x, y0 as f32 + 24.0);
    assert_eq!(grid.cursor().0, Some(row + 1), "row height 24px");

    // ── inline editor (ResultGrid.test.ts "renders an input when editing matches a cell") ────
    ui.set_table_edit(grid.edit_model());
    grid.begin_inline_edit(row + 1, "name", &format!("user {}", row + 1));
    slint::platform::update_timers_and_animations();
    let editors: Vec<_> = ElementHandle::find_by_accessible_label(&ui, "Edit value").collect();
    assert_eq!(editors.len(), 1, "one TextInput on the edited cell");
    assert_eq!(editors[0].accessible_value().map(|v| v.to_string()), Some(format!("user {}", row + 1)));
    // Typed text reaches the glue; Enter commits and asks to advance; the grid ignores the keys.
    log.borrow_mut().clear();
    press_key(&ui, "!");
    assert_eq!(grid.inline_edit().unwrap().text, "!", "the start text was selected, typing replaced it");
    press_key(&ui, &char::from(Key::Return).to_string());
    assert_eq!(log.borrow().last(), Some(&GridAction::CommitEdit { row: row + 1, path: "name".into(), text: "!".into(), advance: true }));
    // Ctrl+Enter stays; Ctrl+C while editing copies nothing from the rows.
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: char::from(Key::Control).to_string().into() });
    press_key(&ui, &char::from(Key::Return).to_string());
    assert!(matches!(log.borrow().last(), Some(GridAction::CommitEdit { advance: false, .. })));
    press_key(&ui, "c");
    ui.window().dispatch_event(WindowEvent::KeyReleased { text: char::from(Key::Control).to_string().into() });
    assert!(!log.borrow().iter().any(|a| matches!(a, GridAction::Copy(_))));
    // An error shows under the cell; Escape cancels and the grid has the keys again.
    ui.set_table_edit_error("Bad value".into());
    slint::platform::update_timers_and_animations();
    assert_eq!(ElementHandle::find_by_accessible_label(&ui, "Bad value").count(), 1, "the refusal shows under the cell");
    press_key(&ui, &char::from(Key::Escape).to_string());
    assert_eq!(log.borrow().last(), Some(&GridAction::CancelEdit));
    assert!(grid.inline_edit().is_none());
    slint::platform::update_timers_and_animations();
    assert_eq!(ElementHandle::find_by_accessible_label(&ui, "Edit value").count(), 0, "the editor is gone");
    ui.set_table_edit_error("".into());
    assert_eq!(grid.cursor().0, Some(row + 1), "the edited row stays the cursor row, and the grid has the keys again");

    // Keyboard goes through the FocusScope.
    press_key(&ui, &char::from(Key::DownArrow).to_string());
    assert_eq!(grid.cursor().0, Some(row + 2));
    press_key(&ui, &char::from(Key::End).to_string());
    assert_eq!(grid.cursor().0, Some(999));
    slint::platform::update_timers_and_animations();
    // The scroll request was applied by the component and echoed back as a viewport event.
    let sy = grid.core().rows.scroll_y;
    assert!(sy > 20_000.0, "scrolled to the end: {sy}");
    press_key(&ui, &char::from(Key::F2).to_string());
    assert_eq!(log.borrow().last(), Some(&GridAction::EditCell { row: 999, path: "name".into() }));

    // Ctrl+C copies the selection as JSON.
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: char::from(Key::Control).to_string().into() });
    press_key(&ui, "c");
    ui.window().dispatch_event(WindowEvent::KeyReleased { text: char::from(Key::Control).to_string().into() });
    assert!(matches!(log.borrow().last(), Some(GridAction::Copy(t)) if t.contains("user 999")));

    // Header click → sort action (header is just above the first row); the indicator follows
    // the glue's sort keys (the probing clicks above may already have hit the header).
    log.borrow_mut().clear();
    click(&ui, name_x, (y0 - 20) as f32);
    let keys = grid.sort_keys();
    assert_eq!(log.borrow().last(), Some(&GridAction::Sort(keys.clone())), "header click sorts");
    let expected = keys.first().map_or(0, |k| k.dir.as_i32());
    assert_eq!(ui.get_table_header().row_data(1).unwrap().3, expected, "sort indicator");
    click(&ui, name_x, (y0 - 20) as f32);
    let expected2 = grid.sort_keys().first().map_or(0, |k| k.dir.as_i32());
    assert_ne!(expected, expected2, "second click cycles");

    // ── horizontal scroll on a wide page ─────────────────────────────────────────────────────
    let wide: Vec<Doc> = (0..30)
        .map(|i| serde_json::Value::Object((0..60).map(|c| (format!("f{c}"), json!(i))).collect()).as_object().unwrap().clone())
        .collect();
    grid.set_docs(Rc::new(wide), None, None);
    slint::platform::update_timers_and_animations();
    // Cursor column moves right with `l`; the glue requests a horizontal scroll (wheel scrolling
    // is animated and needs real time, see tests/perf.rs).
    ui.invoke_focus_table();
    for _ in 0..30 {
        press_key(&ui, "l");
    }
    slint::platform::update_timers_and_animations();
    let sx = grid.core().rows.scroll_x;
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(400.0, 300.0) });
    assert_eq!(ui.get_table_scroll_left(), grid.core().rows.scroll_x, "component and glue agree");
    eprintln!("after keys scroll_x = {sx}, content_w = {}", grid.core().layout().content_w);
    assert!(sx > 0.0, "keyboard column moves scroll the table: {sx}");
    let first_cell_col = ui.get_table_rows().row_data(0).unwrap().row_data(0).unwrap().0;
    assert!(first_cell_col > 0, "column window followed the scroll");

    // ── tree ────────────────────────────────────────────────────────────────────────────────
    tree_and_json(&ui);
}

fn tree_and_json(ui: &GridDemo) {
    let tree = lumio_grid::DataTreeGrid::new();
    ui.set_tree_rows(tree.rows_model());
    ui.set_tree_selected(tree.selected_model());
    ui.set_tree_state(tree.state_model());
    let t = tree.clone();
    ui.on_tree_event(move |e| t.handle_event(e));
    tree.set_docs(docs(50));
    ui.set_view(1);
    slint::platform::update_timers_and_animations();
    assert_eq!(ui.get_tree_rows().row_count(), 50);
    let vh = tree.core().rows.viewport_h;
    assert!(vh > 300.0 && vh < 600.0, "tree viewport from the component: {vh}");
    ui.invoke_focus_tree();
    press_key(ui, &char::from(Key::DownArrow).to_string());
    assert_eq!(tree.core().rows.cursor(), Some(0));
    press_key(ui, &char::from(Key::RightArrow).to_string());
    assert_eq!(ui.get_tree_rows().row_count(), 53, "doc 0 expanded: name, n, addr");
    let r = ui.get_tree_rows().row_data(1).unwrap();
    assert_eq!((r.0, r.2.as_str(), r.6.as_str()), (1, "name", "user 0"));

    let json = lumio_grid::DataJsonGrid::new();
    ui.set_json_rows(json.rows_model());
    ui.set_json_selected(json.selected_model());
    ui.set_json_state(json.state_model());
    let j = json.clone();
    ui.on_json_event(move |e| j.handle_event(e));
    json.set_docs(docs(20));
    ui.set_view(2);
    slint::platform::update_timers_and_animations();
    assert_eq!(ui.get_json_rows().row_count(), 20);
    let b = ui.get_json_rows().row_data(0).unwrap();
    assert!(b.1 > 5 && b.2.contains("\"user 0\""), "{b:?}");
}

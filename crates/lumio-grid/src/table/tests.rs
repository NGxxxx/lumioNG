use super::*;
use lumio_domain::extjson::BsonType;
use serde_json::json;
use slint::platform::Key;

fn doc(v: serde_json::Value) -> Doc {
    v.as_object().unwrap().clone()
}

fn docs(n: usize) -> Rc<Vec<Doc>> {
    Rc::new(
        (0..n)
            .map(|i| doc(json!({"_id": {"$oid": format!("{i:024x}")}, "name": format!("n{i}"), "age": {"$numberInt": i.to_string()}, "tags": ["a", "b"]})))
            .collect(),
    )
}

fn ev(kind: i32, row: i32, col: i32, x: f32, w: f32, mods: i32, text: &str) -> EventData {
    (col, 0.0, kind, mods, row, text.into(), w, x, 0.0)
}

fn key(k: Key) -> String {
    char::from(k).to_string()
}

fn grid(n: usize) -> (Rc<DataTableGrid>, Rc<RefCell<Vec<GridAction>>>) {
    let g = DataTableGrid::new();
    g.set_docs(docs(n), None, None);
    let log = Rc::new(RefCell::new(Vec::new()));
    let l = log.clone();
    g.on_action(move |a| l.borrow_mut().push(a.clone()));
    (g, log)
}

#[test]
fn columns_header_and_cells() {
    let (g, _) = grid(3);
    let c = g.core();
    assert_eq!(c.layout().paths, vec!["_id", "name", "age", "tags"]);
    let h = c.header();
    assert_eq!(h.len(), 4);
    assert_eq!(h[1].5, "name");
    let cells = c.cells(1).unwrap();
    assert_eq!(cells.len(), 4);
    assert_eq!(cells[1].6, "n1");
    assert_eq!(cells[1].2, crate::types::kind::STRING);
    assert_eq!(cells[2].2, crate::types::kind::NUMBER);
    assert!(cells[2].5, "numbers right-aligned");
    assert!(c.cells(3).is_none());
    drop(c);
    assert_eq!(g.rows_model().row_count(), 3);
    assert_eq!(g.state_model().row_count(), 1);
}

#[test]
fn header_click_cycles_sort_and_reports() {
    let (g, log) = grid(2);
    g.handle_event(ev(5, -1, 1, 0.0, 0.0, 0, ""));
    assert_eq!(g.sort_keys(), vec![SortKey::asc("name")]);
    g.handle_event(ev(5, -1, 2, 0.0, 0.0, 2, "")); // shift: add age
    assert_eq!(g.sort_keys(), vec![SortKey::asc("name"), SortKey::asc("age")]);
    let h = g.header_model().row_data(2).unwrap();
    assert_eq!((h.3, h.4), (1, 2), "age asc, rank 2");
    assert!(matches!(log.borrow().last(), Some(GridAction::Sort(k)) if k.len() == 2));
}

#[test]
fn click_selects_and_sets_cursor_column() {
    let (g, log) = grid(10);
    let x = g.core().layout().xs[1] + 5.0;
    g.handle_event(ev(2, 4, 0, x, 0.0, 0, ""));
    assert_eq!(g.cursor(), (Some(4), Some("name".into())));
    assert_eq!(g.selected_rows(), vec![4]);
    assert_eq!(g.selected_model().row_data(4), Some(true));
    g.handle_event(ev(2, 6, 0, x, 0.0, 2, "")); // shift
    assert_eq!(g.selected_rows(), vec![4, 5, 6]);
    assert!(log.borrow().contains(&GridAction::SelectionChanged));
    let st = g.state_model().row_data(0).unwrap();
    assert_eq!((st.1, st.2), (1, 6), "cursor col 1, cursor row 6");
}

#[test]
fn keyboard_navigation_copy_and_edit() {
    let (g, log) = grid(50);
    assert!(g.handle_event(ev(9, 0, 0, 0.0, 0.0, 0, &key(Key::DownArrow))));
    assert_eq!(g.cursor().0, Some(0));
    g.handle_event(ev(9, 0, 0, 0.0, 0.0, 0, "j"));
    g.handle_event(ev(9, 0, 0, 0.0, 0.0, 0, &key(Key::RightArrow)));
    assert_eq!(g.cursor(), (Some(1), Some("_id".into())));
    g.handle_event(ev(9, 0, 0, 0.0, 0.0, 0, "l"));
    assert_eq!(g.cursor().1.as_deref(), Some("name"));
    g.handle_event(ev(9, 0, 0, 0.0, 0.0, 0, &key(Key::F2)));
    assert_eq!(log.borrow().last(), Some(&GridAction::EditCell { row: 1, path: "name".into() }));
    g.handle_event(ev(9, 0, 0, 0.0, 0.0, 1, "c"));
    let Some(GridAction::Copy(text)) = log.borrow().last().cloned() else { panic!("copy") };
    assert!(text.starts_with('[') && text.contains("\"n1\""), "{text}");
    g.handle_event(ev(9, 0, 0, 0.0, 0.0, 1, "a"));
    assert_eq!(g.selected_rows().len(), 50);
    g.handle_event(ev(9, 0, 0, 0.0, 0.0, 0, &key(Key::Escape)));
    assert!(g.selected_rows().is_empty());
    assert!(!g.handle_event(ev(9, 0, 0, 0.0, 0.0, 0, "q")));
    g.handle_event(ev(9, 0, 0, 0.0, 0.0, 0, &key(Key::End)));
    assert_eq!(g.cursor().0, Some(49));
    let st = g.state_model().row_data(0).unwrap();
    assert!(st.7 > 0 && st.9 > 0.0, "scroll request to the end");
}

#[test]
fn resize_move_and_pin() {
    let (g, log) = grid(3);
    g.handle_event(ev(7, -1, 1, 0.0, 300.0, 0, ""));
    assert_eq!(g.core().layout().widths[1], 300.0);
    g.handle_event(ev(10, -1, 1, 0.0, 0.0, 0, ""));
    assert_eq!(log.borrow().last(), Some(&GridAction::LayoutChanged));
    // drag "tags" (col 3) to the far left
    g.handle_event(ev(8, -1, 3, 0.0, 0.0, 0, ""));
    assert_eq!(g.core().layout().paths, vec!["tags", "_id", "name", "age"]);
    g.set_pinned("age", true);
    let c = g.core();
    assert_eq!(c.layout().paths[0], "age");
    assert_eq!(c.layout().pinned, 1);
    let h = c.header();
    assert!(h.last().unwrap().2, "pinned header drawn last");
    let cells = c.cells(0).unwrap();
    assert!(cells.last().unwrap().4, "pinned cell drawn last");
    drop(c);
    let l = g.layout();
    assert_eq!(l.pinned, vec!["age"]);
    assert_eq!(l.widths["name"], 300.0);
    let g2 = DataTableGrid::new();
    g2.set_layout(&l);
    g2.set_docs(docs(1), None, None);
    assert_eq!(g2.core().layout().paths, g.core().layout().paths);
}

#[test]
fn column_window_limits_cells() {
    let g = DataTableGrid::new();
    let wide: Vec<Doc> =
        (0..3).map(|i| doc(serde_json::Value::Object((0..60).map(|c| (format!("f{c}"), json!(i))).collect()))).collect();
    g.set_docs(Rc::new(wide), None, None);
    g.handle_event((0, 400.0, 1, 0, 0, "".into(), 600.0, 0.0, 0.0));
    let n = g.core().cells(0).unwrap().len();
    assert!(n < 20, "only the visible window: {n}");
    // scroll right: window moves, cells change
    g.handle_event((0, 400.0, 1, 0, 0, "".into(), 600.0, 2000.0, 0.0));
    let first = g.core().cells(0).unwrap()[0].0;
    assert!(first > 10, "{first}");
}

#[test]
fn pending_overlay_marks_cells() {
    let (g, _) = grid(3);
    let id = id_json(&g.core().doc(1).unwrap()).unwrap();
    g.set_pending(&[PendingEdit { id_json: id, path: "name".into(), before: Some(json!("n1")), after: json!("edited") }]);
    let cells = g.core().cells(1).unwrap();
    assert_eq!(cells[1].6, "edited");
    assert!(cells[1].3, "pending flag");
    assert!(!cells[2].3);
    assert!(!g.core().cells(0).unwrap()[1].3);
}

#[test]
fn double_click_and_context_menu() {
    let (g, log) = grid(3);
    let x = g.core().layout().xs[2] + 1.0;
    g.handle_event(ev(3, 2, 0, x, 0.0, 0, ""));
    assert_eq!(log.borrow().last(), Some(&GridAction::EditCell { row: 2, path: "age".into() }));
    g.handle_event(ev(3, 2, 0, 1.0, 0.0, 0, ""));
    assert_eq!(log.borrow().last(), Some(&GridAction::OpenDocument { row: 2 }));
    g.handle_event(ev(4, 1, 0, x, 0.0, 0, "120,40"));
    assert_eq!(
        log.borrow().last(),
        Some(&GridAction::ContextMenu { row: 1, path: Some("age".into()), x: 120.0, y: 40.0 })
    );
    assert_eq!(g.copy_value(1, "tags").unwrap(), "[\n  \"a\",\n  \"b\"\n]");
    assert_eq!(g.copy_value(1, "nope").unwrap(), "");
    assert!(g.copy_id(0).unwrap().contains("$oid"));
}

fn raw_store(docs: &[Doc]) -> Rc<DocStore> {
    Rc::new(DocStore::from_raw(docs.iter().map(|d| serde_json::to_string(d).unwrap())))
}

#[test]
fn raw_store_draws_like_parsed_docs() {
    let mut mixed: Vec<Doc> = docs(40).to_vec();
    mixed[33].insert("late".into(), json!({"deep": {"x": 1}, "w": {"$date": {"$numberLong": "5"}}}));
    let schema = lumio_domain::schema::infer_schema(&mixed[..5]);
    let (a, b) = (DataTableGrid::new(), DataTableGrid::new());
    a.set_docs(Rc::new(mixed.clone()), Some(&schema), None);
    b.set_store(raw_store(&mixed), Some(&schema), None);
    let (ca, cb) = (a.core(), b.core());
    assert_eq!(ca.layout().paths, cb.layout().paths);
    assert!(cb.layout().paths.contains(&"late.deep.x".to_string()), "paths of every doc, not a sample");
    assert_eq!(ca.layout().widths, cb.layout().widths);
    assert_eq!(ca.header(), cb.header());
    for r in 0..40 {
        assert_eq!(ca.cells(r), cb.cells(r), "row {r}");
    }
    assert!(cb.store().cached() <= crate::store::CACHE_DOCS);
    assert_eq!(ca.copy_json(&[1, 33]), cb.copy_json(&[1, 33]));
    assert_eq!(ca.copy_value(33, "late.w"), cb.copy_value(33, "late.w"));
    assert_eq!(ca.copy_id(2), cb.copy_id(2));
    drop((ca, cb));
    let id = id_json(&mixed[3]).unwrap();
    let edit = PendingEdit { id_json: id, path: "name".into(), before: Some(json!("n3")), after: json!("x") };
    a.set_pending(std::slice::from_ref(&edit));
    b.set_pending(&[edit]);
    assert_eq!(a.core().cells(3), b.core().cells(3));
    assert_eq!(b.core().cells(3).unwrap()[1].6, "x");
    assert!(b.copy_json(&[3]).contains("\"x\""));
    assert_eq!(b.core().doc(4).unwrap().get("name"), Some(&json!("n4")));
}

#[test]
fn depth_limit_and_rownum_width() {
    let g = DataTableGrid::new();
    g.set_docs(Rc::new(vec![doc(json!({"a": {"b": {"c": 1}}}))]), None, Some(1));
    assert_eq!(g.core().layout().paths, vec!["a"]);
    assert_eq!(rownum_width(9), 40.0);
    assert!(rownum_width(25_000) > 40.0);
}

#[test]
fn cell_copy_button_and_mod_f() {
    let (g, log) = grid(2);
    // Copy button of the `_id` cell of row 1 (display column 0).
    g.handle_event(ev(11, 1, 0, 0.0, 0.0, 0, ""));
    assert_eq!(log.borrow().last(), Some(&GridAction::Copy(format!("{:024x}", 1))));
    assert!(!g.handle_event(ev(11, 9, 0, 0.0, 0.0, 0, "")), "no such row");
    g.handle_event(ev(9, 0, 0, 0.0, 0.0, 1, "f"));
    assert_eq!(log.borrow().last(), Some(&GridAction::FocusSearch));
}

#[test]
fn follow_button_on_reference_cells() {
    let g = DataTableGrid::new();
    let oid = |c: char| json!({"$oid": c.to_string().repeat(24)});
    g.set_docs(Rc::new(vec![doc(json!({"_id": oid('0'), "owner": oid('1'), "tags": [oid('2')], "name": "x"}))]), None, None);
    let log = Rc::new(RefCell::new(Vec::new()));
    let l = log.clone();
    g.on_action(move |a| l.borrow_mut().push(a.clone()));
    assert_eq!(g.core().layout().paths, vec!["_id", "owner", "tags", "name"]);
    // 0.6.0 `followableValue`: never `_id`; an ObjectId, or a one-element array of one.
    let follow: Vec<bool> = g.core().cells(0).unwrap().iter().map(|c| c.1).collect();
    assert_eq!(follow, [false, true, true, false]);
    // "→" on `owner` (event kind 12) at window position (10, 20).
    assert!(g.handle_event((1, 0.0, 12, 0, 0, "".into(), 0.0, 10.0, 20.0)));
    assert_eq!(log.borrow().last(), Some(&GridAction::FollowRef { row: 0, path: "owner".into(), x: 10.0, y: 20.0 }));
    assert_eq!(g.core().state().2, 0, "the row becomes the cursor row");
    assert!(!g.handle_event((1, 0.0, 12, 0, 5, "".into(), 0.0, 0.0, 0.0)), "no such row");
}

#[test]
fn header_badge_shows_type_and_presence_below_100() {
    let f = |ty, mixed, presence| ColumnField { path: "a".into(), ty, mixed, presence };
    assert_eq!(header_badge(&f(Some(BsonType::String), Some(false), Some(1.0))), "string");
    assert_eq!(header_badge(&f(Some(BsonType::Int), Some(true), Some(0.604))), "int* 60%");
    assert_eq!(header_badge(&f(None, None, None)), "");
    let docs = vec![doc(json!({"_id": 1, "a": "x"})), doc(json!({"_id": 2}))];
    let schema = lumio_domain::schema::infer_schema(&docs);
    let g = DataTableGrid::new();
    g.set_docs(Rc::new(docs), Some(&schema), None);
    let h = g.core().header();
    let a = h.iter().find(|h| h.5 == "a").unwrap();
    assert_eq!(a.0, "string 50%");
    let id = h.iter().find(|h| h.5 == "_id").unwrap();
    assert!(!id.0.is_empty() && !id.0.contains('%'), "{}", id.0);
}

// ── inline cell editor (ResultGrid.test.ts) ─────────────────────────────────────────────────────

#[test]
fn renders_an_input_when_editing_matches_a_cell() {
    let (g, log) = grid(3);
    assert_eq!(g.core().edit_state().1, -1, "no editor");
    g.begin_inline_edit(1, "name", "n1");
    let (col, row, saving, text) = g.core().edit_state();
    assert_eq!((col, row, saving, text.as_str()), (1, 1, false, "n1"));
    assert_eq!(g.cursor(), (Some(1), Some("name".into())), "the edited cell is the cursor cell");
    assert_eq!(g.edit_model().row_count(), 1);
    assert!(log.borrow().contains(&GridAction::SelectionChanged));
    g.end_inline_edit();
    assert_eq!(g.core().edit_state().1, -1);
    assert!(g.inline_edit().is_none());
}

#[test]
fn double_click_starts_edit() {
    let (g, log) = grid(3);
    let x = g.core().layout().xs[1] + 5.0;
    g.handle_event(ev(3, 2, 0, x, 0.0, 0, ""));
    assert_eq!(log.borrow().last(), Some(&GridAction::EditCell { row: 2, path: "name".into() }));
}

#[test]
fn ctrl_enter_commits_and_stays() {
    let (g, log) = grid(3);
    g.begin_inline_edit(0, "name", "n0");
    assert!(g.handle_event(ev(16, 0, 0, 0.0, 0.0, 0, "typed")));
    assert_eq!(g.inline_edit().unwrap().text, "typed", "edits are kept while typing");
    assert!(g.handle_event(ev(13, 0, 0, 0.0, 0.0, 1, "x")));
    assert_eq!(log.borrow().last(), Some(&GridAction::CommitEdit { row: 0, path: "name".into(), text: "x".into(), advance: false }));
    assert!(g.inline_edit().is_some(), "open until the host ends it");
    // Bare Enter asks to advance.
    g.handle_event(ev(13, 0, 0, 0.0, 0.0, 0, "y"));
    assert_eq!(log.borrow().last(), Some(&GridAction::CommitEdit { row: 0, path: "name".into(), text: "y".into(), advance: true }));
    // While the host writes, keys are ignored.
    g.set_inline_edit_saving(true);
    assert!(g.core().edit_state().2);
    log.borrow_mut().clear();
    g.handle_event(ev(13, 0, 0, 0.0, 0.0, 0, "z"));
    g.handle_event(ev(14, 0, 0, 0.0, 0.0, 0, ""));
    assert!(log.borrow().is_empty());
    assert!(g.inline_edit().is_some());
}

#[test]
fn escape_and_blur_follow_the_0_6_0_cell_edit_blur_flow() {
    let (g, log) = grid(3);
    g.begin_inline_edit(0, "name", "n0");
    g.handle_event(ev(14, 0, 0, 0.0, 0.0, 0, ""));
    assert_eq!(log.borrow().last(), Some(&GridAction::CancelEdit));
    assert!(g.inline_edit().is_none());
    // Focus lost without a change: cancelled silently.
    g.begin_inline_edit(0, "name", "n0");
    g.handle_event(ev(15, 0, 0, 0.0, 0.0, 0, "n0"));
    assert_eq!(log.borrow().last(), Some(&GridAction::CancelEdit));
    assert!(g.inline_edit().is_none());
    // Changed: the host asks; the editor stays.
    g.begin_inline_edit(0, "name", "n0");
    g.handle_event(ev(15, 0, 0, 0.0, 0.0, 0, "new"));
    assert_eq!(log.borrow().last(), Some(&GridAction::EditBlurred { row: 0, path: "name".into(), text: "new".into() }));
    assert!(g.inline_edit().is_some());
    // No editor: the events are not the grid's.
    g.end_inline_edit();
    assert!(!g.handle_event(ev(13, 0, 0, 0.0, 0.0, 0, "x")));
    assert!(!g.handle_event(ev(15, 0, 0, 0.0, 0.0, 0, "x")));
}

#[test]
fn ctrl_c_while_editing_does_not_copy_rows() {
    let (g, log) = grid(3);
    g.select_rows([0, 1]);
    g.begin_inline_edit(0, "name", "n0");
    log.borrow_mut().clear();
    assert!(!g.handle_event(ev(9, 0, 0, 0.0, 0.0, 1, "c")), "left to the input");
    assert!(!g.handle_event(ev(9, 0, 0, 0.0, 0.0, 0, &key(Key::DownArrow))));
    assert!(log.borrow().is_empty());
    g.end_inline_edit();
    g.handle_event(ev(9, 0, 0, 0.0, 0.0, 1, "c"));
    assert!(matches!(log.borrow().last(), Some(GridAction::Copy(_))));
}

#[test]
fn a_new_page_ends_the_edit_a_rewritten_page_keeps_it() {
    let (g, _) = grid(3);
    g.begin_inline_edit(2, "age", "2");
    let mut rewritten: Vec<Doc> = docs(3).to_vec();
    rewritten[2].insert("age".into(), json!({"$numberInt": "9"}));
    g.replace_store(Rc::new(DocStore::from_docs(Rc::new(rewritten))), None, None);
    assert_eq!(g.inline_edit().map(|e| e.row), Some(2), "kept");
    assert_eq!(g.cursor().0, Some(2), "cursor kept");
    assert_eq!(g.copy_value(2, "age").as_deref(), Some("9"));
    g.set_docs(docs(3), None, None);
    assert!(g.inline_edit().is_none(), "row indices of the old page");
}

#[test]
fn the_edited_column_stays_in_the_column_window() {
    let wide: Vec<Doc> = (0..3).map(|i| serde_json::Value::Object((0..60).map(|c| (format!("f{c}"), json!(i))).collect()).as_object().unwrap().clone()).collect();
    let g = DataTableGrid::new();
    g.set_docs(Rc::new(wide), None, None);
    g.handle_event(ev(1, 0, 0, 0.0, 0.0, 0, ""));
    g.begin_inline_edit(0, "f50", "0");
    let col = g.core().layout().index_of("f50").unwrap();
    assert!(g.core().window().contains(&col));
    assert_eq!(g.core().edit_state().0, col as i32);
}

#[test]
fn a_rewritten_page_with_another_row_count_drops_the_selection() {
    let (g, _) = grid(3);
    g.select_rows([2]);
    g.replace_store(Rc::new(DocStore::from_docs(Rc::new(docs(2).to_vec()))), None, None);
    assert!(g.selected_rows().is_empty() && g.cursor().0.is_none(), "no index may point at another document");
}

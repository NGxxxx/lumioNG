//! Interactive demo: 25,000 synthetic documents × 40 mixed-type fields in the Table, Tree and
//! JSON views. `cargo run -p lumio-grid --release --example grid_demo [docs] [fields]`
//!
//! Try: scroll (both axes), drag a header edge (resize) or a header (reorder), click a header
//! (sort indicator; shift+click adds a key), right-click a header (pins/unpins it here), click /
//! shift / ctrl rows, arrows/j/k/h/l, Ctrl+A, Ctrl+C (JSON printed to stdout), double-click or F2
//! (edit request → staged as a pending edit here, highlighted), Tree/JSON buttons.
use std::rc::Rc;
use std::time::Instant;

use lumio_domain::docid::id_json;
use lumio_domain::pending_edits::{stage_edit, PendingEdit};
use lumio_domain::schema::get_by_path;
use lumio_grid::{DataJsonGrid, DataTableGrid, DataTreeGrid, DocStore, GridAction};
use serde_json::json;
use slint::{ComponentHandle, Model};

#[path = "../tests/support/synthetic.rs"]
mod synthetic;

slint::include_modules!();

fn main() -> Result<(), slint::PlatformError> {
    let mut args = std::env::args().skip(1);
    let n: usize = args.next().and_then(|a| a.parse().ok()).unwrap_or(25_000);
    let fields: usize = args.next().and_then(|a| a.parse().ok()).unwrap_or(40);

    let t = Instant::now();
    // Like the app: the core's page arrives as Canonical ExtJSON text, kept compact in a DocStore
    // shared by the three views.
    let raw = synthetic::synthetic_raw_docs(n, fields);
    let gen_ms = t.elapsed().as_millis();
    let docs = Rc::new(DocStore::from_raw(&raw));
    drop(raw);

    let ui = GridDemo::new()?;

    let table = DataTableGrid::new();
    ui.set_table_header(table.header_model());
    ui.set_table_rows(table.rows_model());
    ui.set_table_selected(table.selected_model());
    ui.set_table_state(table.state_model());
    let g = table.clone();
    ui.on_table_event(move |e| g.handle_event(e));

    let tree = DataTreeGrid::new();
    ui.set_tree_rows(tree.rows_model());
    ui.set_tree_selected(tree.selected_model());
    ui.set_tree_state(tree.state_model());
    let g = tree.clone();
    ui.on_tree_event(move |e| g.handle_event(e));

    let jsonv = DataJsonGrid::new();
    ui.set_json_rows(jsonv.rows_model());
    ui.set_json_selected(jsonv.selected_model());
    ui.set_json_state(jsonv.state_model());
    let g = jsonv.clone();
    ui.on_json_event(move |e| g.handle_event(e));

    // Pending edits staged by the demo's "editor" (a double-click appends " ✎").
    let pending = Rc::new(std::cell::RefCell::new(Vec::<PendingEdit>::new()));
    let (weak, g, p) = (ui.as_weak(), Rc::downgrade(&table), pending.clone());
    table.on_action(move |a| {
        let (Some(ui), Some(grid)) = (weak.upgrade(), g.upgrade()) else { return };
        let status = match a {
            GridAction::Copy(text) => {
                println!("{text}");
                format!("copied {} bytes (printed to stdout)", text.len())
            }
            GridAction::EditCell { row, path } => {
                let Some(doc) = grid.core().doc(*row).map(|d| (*d).clone()) else { return };
                let before = get_by_path(&doc, path).cloned();
                let shown = before.as_ref().map_or(String::new(), lumio_domain::extjson::clipboard_text_of);
                if let Some(id) = id_json(&doc) {
                    let edit = PendingEdit { id_json: id, path: path.clone(), before, after: json!(format!("{shown} ✎")) };
                    let next = stage_edit(&p.borrow(), edit);
                    *p.borrow_mut() = next;
                    grid.set_pending(&p.borrow());
                }
                format!("edit request row {row} {path} — staged ({} pending)", p.borrow().len())
            }
            GridAction::HeaderMenu { path, .. } => {
                let pinned = grid.layout().pinned.contains(path);
                grid.set_pinned(path, !pinned);
                format!("{} {path}", if pinned { "unpinned" } else { "pinned" })
            }
            GridAction::Sort(keys) => format!("sort → {}", lumio_domain::grid::build_sort(keys).unwrap_or_default()),
            GridAction::SelectionChanged => {
                let (row, col) = grid.cursor();
                format!("{} selected · cursor {:?} {}", grid.selected_rows().len(), row, col.unwrap_or_default())
            }
            other => format!("{other:?}"),
        };
        ui.set_status(status.into());
    });
    let weak = ui.as_weak();
    tree.on_action(move |a| {
        if let GridAction::Copy(t) = a {
            println!("{t}");
        }
        if let Some(ui) = weak.upgrade() {
            ui.set_status(format!("tree: {a:?}").chars().take(200).collect::<String>().into());
        }
    });
    let weak = ui.as_weak();
    jsonv.on_action(move |a| {
        if let GridAction::Copy(t) = a {
            println!("{t}");
        }
        if let Some(ui) = weak.upgrade() {
            ui.set_status(format!("json: {a:?}").chars().take(200).collect::<String>().into());
        }
    });

    let t = Instant::now();
    table.set_store(docs.clone(), None, None);
    let build_ms = t.elapsed().as_millis();
    ui.set_status(format!("{n} docs × {fields} fields · generated in {gen_ms} ms · table model built in {build_ms} ms").into());

    // Tree / JSON get their data on first switch.
    let (tr, js, d) = (tree.clone(), jsonv.clone(), docs.clone());
    let weak = ui.as_weak();
    ui.on_view_changed(move |v| {
        if v == 1 && tr.core().nodes().is_empty() {
            tr.set_store(d.clone());
        }
        if v == 2 && js.rows_model().row_count() == 0 {
            js.set_store(d.clone());
        }
        if let Some(ui) = weak.upgrade() {
            match v {
                0 => ui.invoke_focus_table(),
                1 => ui.invoke_focus_tree(),
                _ => {}
            }
        }
    });
    ui.invoke_focus_table();
    ui.run()
}

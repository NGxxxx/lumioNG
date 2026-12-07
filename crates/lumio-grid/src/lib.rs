//! LumioNG data grid: Slint components (`ui/data_grid.slint`: `DataTable`, `DataTree`,
//! `DataJson`, `GridPalette`) plus Rust glue that drives them.
//!
//! # Why the glue never names a Slint-generated type
//! Slint generates Rust types per compilation unit: if this crate compiled the components, the
//! app could not put them in its own window, and if the app compiles them, this crate cannot name
//! the app's generated types. So the contract between the two is built from **built-in types
//! only**: lazy models of tuples (anonymous Slint structs map to tuples, fields sorted by name —
//! see [`types`]) owned by the glue, and one `event` callback per component whose argument is
//! such a tuple. The host routes four or five values; nothing in the glue depends on the host.
//!
//! # Integration recipe (lumio-app or any host crate)
//! 1. `Cargo.toml`: `lumio-grid = { path = "../lumio-grid" }` under `[dependencies]`.
//!    (`links = "lumio-grid"` in this crate makes Cargo hand the host's build script
//!    `DEP_LUMIO_GRID_UI_DIR`.)
//! 2. `build.rs`:
//!    ```ignore
//!    let grid_ui = std::env::var("DEP_LUMIO_GRID_UI_DIR").expect("lumio-grid dependency");
//!    let config = slint_build::CompilerConfiguration::new()
//!        .with_library_paths(std::collections::HashMap::from([("lumio-grid".into(), grid_ui.into())]));
//!    slint_build::compile_with_config("ui/app.slint", config).unwrap();
//!    ```
//! 3. `.slint`: import and re-expose with two-way bindings (no types to repeat):
//!    ```slint,ignore
//!    import { DataTable, GridPalette } from "@lumio-grid/data_grid.slint";
//!    export component CollectionView {
//!        in property table-header <=> table.header;
//!        in property table-rows <=> table.rows;
//!        in property table-selected <=> table.selected;
//!        in property table-state <=> table.state;
//!        callback table-event <=> table.event;
//!        table := DataTable { colors: { bg: Theme.bg, fg: Theme.fg, /* … */ }; }
//!    }
//!    ```
//!    Inside a repeated tab, put the four `ModelRc`s in the tab's struct and forward the event
//!    with the tab id instead.
//! 4. Rust:
//!    ```ignore
//!    let grid = lumio_grid::DataTableGrid::new();
//!    ui.set_table_header(grid.header_model());
//!    ui.set_table_rows(grid.rows_model());
//!    ui.set_table_selected(grid.selected_model());
//!    ui.set_table_state(grid.state_model());
//!    let g = grid.clone();
//!    ui.on_table_event(move |e| g.handle_event(e));
//!    grid.on_action(|a| { /* GridAction: Sort, EditCell, Copy, ContextMenu, … */ });
//!    // The core's page (`Vec<RawDoc>`, Canonical ExtJSON text) → one compact store shared by
//!    // the three views; drop the page afterwards. See [`store`].
//!    let store = std::rc::Rc::new(lumio_grid::DocStore::from_raw(page.iter().map(|d| d.get())));
//!    grid.set_store(store.clone(), schema.as_ref(), max_depth);
//!    ```
//!    `DataTreeGrid` / `DataJsonGrid` follow the same pattern (rows, selected, state, event,
//!    `set_store(store.clone())`). `set_docs(Rc<Vec<Doc>>, …)` still exists for already parsed
//!    documents (tests, small results); it costs ~15× the memory of a raw store.
//!
//! Documents for an action (`EditCell { row, .. }`, copy, peek) come from
//! `grid.core().doc(row)` (staged edits applied) or `store.get(row)`: parsed on demand.
//!
//! `demo/grid_demo.slint` + `build.rs` of this crate are exactly that recipe (they import the
//! library through a library path) and back `examples/grid_demo.rs` and the headless tests.

pub mod common;
pub mod json;
pub mod keys;
pub mod layout;
pub mod store;
pub mod table;
pub mod tree;
pub mod types;

pub use common::GridAction;
pub use json::DataJsonGrid;
pub use store::{DocRef, DocStore};
pub use table::{DataTableGrid, TableLayout};
pub use tree::DataTreeGrid;

/// Folder holding `data_grid.slint` (for hosts that compile `.slint` at run time, e.g. previews).
pub const UI_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/ui");

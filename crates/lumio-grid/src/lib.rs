//! LumioNG data grid: Slint components (`ui/data_grid.slint`: `DataTable`, `DataTree`,
//! `DataJson`, `GridPalette`) plus Rust glue that drives them.
//!
//! # Why the glue never names a Slint-generated type
//! Slint generates Rust types per compilation unit, and the host compiles these components into
//! its own window. So the contract uses **built-in types only**: lazy models of tuples (anonymous
//! Slint structs map to tuples, fields sorted by name — see [`types`]) owned by the glue, and one
//! `event` callback per component whose argument is such a tuple.
//!
//! # Host recipe
//! 1. Depend on `lumio-grid`; its `links` key hands the host's build script
//!    `DEP_LUMIO_GRID_UI_DIR`, to be registered as the `lumio-grid` Slint library path.
//! 2. In `.slint`: `import { DataTable, GridPalette } from "@lumio-grid/data_grid.slint";` and
//!    forward `header`/`rows`/`selected`/`state` and `event` with two-way bindings.
//! 3. In Rust: create a [`DataTableGrid`], hand its four models to the component, route `event`
//!    to [`DataTableGrid::handle_event`], react to [`GridAction`]s, and feed pages with
//!    `set_store(Rc::new(DocStore::from_raw(..)), schema, max_depth)` (see [`store`]; one store
//!    is shared by the three views). `set_docs` takes parsed documents at ~15× the memory.
//!    [`DataTreeGrid`] / [`DataJsonGrid`] follow the same pattern.
//!
//! Documents for an action come from `grid.core().doc(row)` (staged edits applied) or
//! `store.get(row)`. `demo/grid_demo.slint` + `build.rs` implement this recipe and back
//! `examples/grid_demo.rs` and the headless tests.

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
pub use table::{DataTableGrid, InlineEdit, TableLayout};
pub use tree::DataTreeGrid;

/// Folder holding `data_grid.slint` (for hosts that compile `.slint` at run time, e.g. previews).
pub const UI_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/ui");

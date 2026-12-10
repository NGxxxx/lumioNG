//! Controllers: the native counterparts of the 0.6.0 Svelte stores. Each owns its state, wires its
//! window callbacks, and does async work through `crate::bridge::Bridge`.
pub mod activity;
pub mod appearance;
pub mod collection_chips;
pub mod collection_edit;
pub mod collection_query;
pub mod collection_tabs;
pub mod collection_toolbar;
pub mod commands;
pub mod grid_bridge;
pub mod grid_layout;
pub mod grid_menu;
pub mod nav;
pub mod nav_ctl;
pub mod connections;
pub mod csfle_settings;
#[cfg(debug_assertions)]
pub mod dev_open;
#[cfg(debug_assertions)]
pub mod dev_probe;
pub mod docs;
pub mod palette;
pub mod peek;
pub mod ref_memory;
pub mod query;
pub mod recent;
pub mod server;
pub mod sessions;
pub mod settings;
pub mod shell;
pub mod sidebar_menu;
pub mod suggest;
pub mod toasts;
pub mod undo;
pub mod vault;
pub mod workspace;

/// Wall-clock milliseconds since the Unix epoch (0 when the clock is before it).
pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

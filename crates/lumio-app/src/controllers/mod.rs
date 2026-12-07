//! Controllers: the native counterparts of the 0.6.0 Svelte stores. Each owns its state, wires its
//! window callbacks, and does async work through `crate::bridge::Bridge`.
pub mod appearance;
pub mod collection_tabs;
pub mod connections;
pub mod palette;
pub mod server;
pub mod sessions;
pub mod shell;
pub mod toasts;
pub mod vault;

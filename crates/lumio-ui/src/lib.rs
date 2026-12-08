//! LumioNG's Slint UI: `ui/app.slint` (and everything it imports) compiled to Rust by `build.rs`.
//!
//! A crate of its own so rustc builds the large generated module separately from the controllers in
//! `lumio-app` (peak build memory), and the app's test binary links this rlib instead of recompiling
//! the UI. Every exported component, global and struct is public here; `lumio-app` re-exports them at
//! its crate root (`use lumio_ui::*;`), so its code keeps naming `crate::AppWindow`, `crate::CollUi`, ….
//! No Rust logic lives here.

// Dependencies only for their `.slint` libraries (`links` → build.rs); no Rust item is used. Named
// here so cargo's `unused_dependencies` lint does not flag them.
use lumio_editor as _;
use lumio_grid as _;

slint::include_modules!();

// Prevents an extra console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! LumioNG (Slint): menu bar, sidebar with every open session and its namespace tree, tabs (Welcome +
//! one per collection), status bar, toasts, About; session manager (saved connections + form), test /
//! diagnosis and vault dialogs; theme / UI size / language from prefs.json.
//!
//! Threading: Slint owns the main thread, async work runs on the tokio runtime (see `bridge`).

mod bridge;
mod conn_form;
mod controllers;
mod health;
mod i18n;
mod local_time;
mod msg;
mod palette;
mod prefs;
mod shortcuts;
#[cfg(test)]
mod ui_tests;
mod window_state;

use lumio_core::paths::APP_IDENTIFIER;
use lumio_core::{Core, Paths, Sink};
use slint::ComponentHandle;

use bridge::Bridge;
use controllers::{appearance, collection_tabs::CollectionTabs, connections::Connections, palette::Palette, sessions::Sessions, shell, toasts, vault::Vault};

slint::include_modules!();

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let paths = Paths::for_identifier(APP_IDENTIFIER)?;
    let core = Core::new(paths, Sink::new(|e: lumio_core::CoreEvent| eprintln!("event {}: {}", e.name, e.payload)));
    core.init_logging();
    let prefs = prefs::Prefs::load(&runtime, &core);

    let ui = AppWindow::new()?;
    appearance::init(&ui, &prefs);
    shell::init(&ui, &prefs);
    toasts::init(&ui);
    let window_state = shell::saved_window_state(&prefs, core.path().app_config_dir().ok().as_deref());
    shell::restore_window(&ui, window_state);

    let b = Bridge::new(runtime.handle().clone(), core, ui.as_weak());
    let tabs = CollectionTabs::new(b.clone());
    tabs.wire(&ui);
    let vault = Vault::new(b.clone());
    vault.wire(&ui);
    let sessions = Sessions::new(b.clone(), tabs);
    sessions.wire(&ui);
    Palette::new(b.clone(), sessions.clone()).wire(&ui);
    controllers::server::ServerTabs::new(b.clone(), sessions.clone(), prefs.clone()).wire(&ui);
    Connections::new(b, sessions, vault.clone()).wire(&ui);
    // A locked master-password vault: ask for it before any saved connection is opened.
    vault.init();

    ui.run()?;
    shell::save_window(&ui, &prefs, window_state);
    prefs.flush();
    Ok(())
}

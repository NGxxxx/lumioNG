// Prevents an extra console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! LumioNG (Slint): menu bar, sidebar with every open session and its namespace tree, one tab strip
//! (destination tab + work tabs, `controllers::nav_ctl`), status bar, toasts, About; session manager
//! (saved connections + form), test / diagnosis and vault dialogs; theme / UI size / language from
//! prefs.json.
//!
//! Threading: Slint owns the main thread, async work runs on the tokio runtime (see `bridge`).

mod bridge;
mod command_labels;
mod conn_form;
mod controllers;
mod health;
mod i18n;
mod local_time;
mod msg;
mod prefs;
#[cfg(test)]
mod ui_tests;
mod window_state;

use lumio_core::paths::APP_IDENTIFIER;
use lumio_core::{Core, Paths, Sink};
use slint::ComponentHandle;

use bridge::Bridge;
use controllers::nav_ctl::{Nav, NavLinks};
use controllers::{appearance, collection_tabs::CollectionTabs, connections::Connections, palette::Palette, sessions::Sessions, shell, toasts, vault::Vault};

// The generated UI lives in lumio-ui (a separate rustc crate: build memory); its items stay `crate::X`.
use lumio_ui::*;

/// glibc raises its mmap threshold after a large block is freed, so later megabyte buffers (pages of
/// big documents) come from the heap and stay resident after they are freed. A fixed threshold keeps
/// them mmapped and returned: about 100 MB less after `big_docs` (r456).
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn fix_mmap_threshold() {
    const M_MMAP_THRESHOLD: i32 = -3;
    unsafe extern "C" {
        fn mallopt(param: i32, value: i32) -> i32;
    }
    // SAFETY: glibc's mallopt, called once before any other thread starts.
    unsafe {
        mallopt(M_MMAP_THRESHOLD, 128 * 1024);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    fix_mmap_threshold();
    shell::use_slint_menu_bar_on_windows();
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let paths = Paths::for_identifier(APP_IDENTIFIER)?;
    // Core events (decrypt banner) reach the UI thread through the server tools' relay.
    let core = Core::new(paths, Sink::new(controllers::server::tools::on_core_event));
    core.init_logging();
    let prefs = prefs::Prefs::load(&runtime, &core);

    let ui = AppWindow::new()?;
    appearance::init(&ui, &prefs);
    shell::init(&ui, &prefs);
    toasts::init(&ui);
    let window_state = shell::saved_window_state(&prefs, core.path().app_config_dir().ok().as_deref());
    shell::restore_window(&ui, window_state);

    let b = Bridge::new(runtime.handle().clone(), core, ui.as_weak());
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
    // View / Tools settings, the command registry (menus, global shortcuts, palette, quit confirm).
    let settings = controllers::settings::Settings::new(b.clone(), prefs.clone(), sessions.clone());
    settings.wire(&ui);
    let commands = controllers::commands::Commands::new(b.clone(), sessions.clone(), tabs.clone(), settings, nav.clone());
    commands.wire(&ui);
    commands.start_status();
    palette.set_links(commands.clone(), prefs.clone());
    let p = prefs.clone();
    sessions.set_on_open_collection(move |conn, db, coll| {
        if let Some(next) = controllers::recent::touch(p.get(controllers::recent::KEY).as_deref(), conn.map(i64::from), db, coll) {
            p.set(controllers::recent::KEY, &next);
        }
    });
    let server = controllers::server::ServerTabs::new(b.clone(), sessions.clone(), prefs.clone());
    server.wire(&ui);
    // Document & collection admin screens (document form, bulk, import / export, admin).
    let docs = controllers::docs::Docs::new(b.clone(), sessions.clone());
    docs.wire(&ui);
    docs.set_prefs(prefs.clone());
    // Document-form writes: entries on the app-wide undo stack, lines in the command log.
    docs.set_on_undo(controllers::undo::record);
    let doc_log = server.cmdlog.clone();
    docs.set_log(move |s, cmd, ms| doc_log.record(s, cmd, ms));
    let cmdlog = server.cmdlog.clone();
    commands.set_links(server.clone(), docs.clone());
    // Watch: "Open document" opens the document form; "Open in Query tab" is wired below.
    let watch = server.watch.clone();
    let watch_docs = docs.clone();
    watch.set_on_open_document(move |s, d, c, doc| watch_docs.request_document(s, d, c, controllers::nav::DocMode::Edit, Some(doc)));
    // Data view ↔ document screens / Watch / background tasks.
    tabs.set_links(docs.clone(), server.clone());
    let workspace = controllers::workspace::Workspace::new(b.clone(), prefs.clone(), tabs.clone(), sessions.clone(), vault.clone(), nav.clone());
    workspace.wire(&ui);
    // Encryption tab of the connection form (per-connection CSFLE settings).
    controllers::csfle_settings::CsfleSettings::new(b.clone()).wire(&ui);
    // Query tabs.
    let query = controllers::query::QueryTabs::new(b.clone(), sessions.clone(), prefs.clone());
    query.wire(&ui);
    query.set_links(docs.clone(), tabs.clone());
    // Validator "Open violators" opens a Query tab; the diagram's "Open filter" shows the collection filtered.
    let violators_nav = nav.clone();
    docs.set_on_open_query(move |s, d, stmt| {
        violators_nav.open_query(Some(s), Some(d), stmt, None);
    });
    let filter_nav = nav.clone();
    docs.set_on_open_filter(move |s, d, c, f| filter_nav.open_filter(s, d, c, f));
    // Query runs go to the command log; query tabs are part of the workspace snapshot.
    query.set_log(move |s, cmd, ms| cmdlog.record(s, cmd, ms));
    commands.set_query(query.clone());
    palette.set_query(query.clone());
    let watch_nav = nav.clone();
    watch.set_on_open_query(move |s, d, stmt| {
        watch_nav.open_query(Some(s), Some(d), stmt, None);
    });
    workspace.set_query(query.clone());
    // One strip: the destination tab and the work tabs; drops / renames follow.
    nav.set_links(NavLinks { tabs: tabs.clone(), query, server: server.clone(), docs: docs.clone() });
    nav.wire(&ui);
    let ddl_nav = nav.clone();
    docs.set_on_ddl(move |e| ddl_nav.ddl(e));
    #[cfg(debug_assertions)]
    controllers::dev_open::install(&nav, &sessions);
    #[cfg(debug_assertions)]
    controllers::dev_probe::install(&ui);
    Connections::new(b, sessions, vault.clone()).wire(&ui);
    // A locked master-password vault: ask for it before any saved connection is opened.
    vault.init();
    // Offer the tabs of the previous session (prefs `workspace-snapshot`).
    workspace.init();

    ui.run()?;
    // Reset to default / Import settings restart the app without a workspace snapshot.
    let restart = shell::restart_requested();
    if !restart {
        workspace.save_now();
    }
    shell::save_window(&ui, &prefs, window_state);
    prefs.flush();
    if restart {
        shell::relaunch();
    }
    Ok(())
}

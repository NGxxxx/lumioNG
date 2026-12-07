//! Headless behaviour tests of the window with Slint's testing backend (nothing is shown on screen).
//! One `#[test]` only: the platform can be initialised once per process. Widgets are found by their
//! accessible label (the English `@tr` text) and driven like a screen reader would.
//!
//! No event loop runs, so async completions (`Bridge::run`) never come back: the tests cover the
//! synchronous paths (validation, paste-to-fill, list filtering, selection, duplicate).

use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery};
use lumio_core::registry::SavedConnection;
use lumio_core::{Core, Paths, Sink};
use slint::{ComponentHandle, Model};

use crate::bridge::Bridge;
use crate::controllers::{collection_tabs::CollectionTabs, connections::Connections, palette::Palette, sessions::Sessions, shell, toasts, vault::Vault};
use crate::{AppWindow, ConnUi, SessionsUi, ShellUi};

fn saved(id: u32, label: &str, host: &str, last: Option<i64>) -> SavedConnection {
    serde_json::from_value(serde_json::json!({ "id": id, "label": label, "host": host, "port": 27017, "lastConnectedAt": last, "environment": "prod" })).unwrap()
}

fn find(ui: &AppWindow, label: &str, role: AccessibleRole) -> ElementHandle {
    ElementQuery::from_root(ui)
        .match_descendants()
        .match_accessible_label(label)
        .match_accessible_role(role)
        .find_first()
        .unwrap_or_else(|| {
            let found: Vec<_> = ElementHandle::find_by_accessible_label(ui, label).map(|e| (e.accessible_role(), e.type_name())).collect();
            panic!("no {role:?} labelled `{label}`; with that label: {found:?}")
        })
}

fn input(ui: &AppWindow, label: &str) -> ElementHandle {
    find(ui, label, AccessibleRole::TextInput)
}

fn button(ui: &AppWindow, label: &str) -> ElementHandle {
    find(ui, label, AccessibleRole::Button)
}

#[test]
fn connection_ui_behaviour_headless() {
    i_slint_backend_testing::init_no_event_loop();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let root = std::env::temp_dir().join(format!("lumio-app-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let core = Core::new(Paths::rooted_at(&root), Sink::new(|_| {}));

    let ui = AppWindow::new().unwrap();
    ui.window().set_size(slint::LogicalSize::new(1280.0, 800.0));
    ui.show().unwrap();
    toasts::init(&ui);
    let prefs = crate::prefs::Prefs::load(&rt, &core);
    shell::init(&ui, &prefs);
    let b = Bridge::new(rt.handle().clone(), core, ui.as_weak());
    let tabs = CollectionTabs::new(b.clone());
    tabs.wire(&ui);
    let vault = Vault::new(b.clone());
    vault.wire(&ui);
    let sessions = Sessions::new(b.clone(), tabs);
    sessions.wire(&ui);
    Palette::new(b.clone(), sessions.clone()).wire(&ui);
    let server = crate::controllers::server::ServerTabs::new(b.clone(), sessions.clone(), prefs.clone());
    server.wire(&ui);
    let conns = Connections::new(b, sessions, vault);
    conns.wire(&ui);
    let g = ui.global::<ConnUi>();
    assert_eq!(ui.global::<SessionsUi>().get_session_count(), 0);

    // ---- saved list: recency order, Welcome recent list, filter ------------------------------
    conns.set_list(&ui, vec![saved(1, "Old box", "old.example.com", Some(1)), saved(2, "Orders", "db.orders.io", Some(2)), saved(3, "Never", "n.local", None)]);
    let labels = |m: slint::ModelRc<crate::SavedRow>| m.iter().map(|r| r.label.to_string()).collect::<Vec<_>>();
    assert_eq!(labels(g.get_rows()), ["Orders", "Old box", "Never"], "most recent first, never-connected last");
    assert_eq!(labels(g.get_recent()), ["Orders", "Old box", "Never"]);
    assert_eq!(g.get_recent().row_data(2).unwrap().last.key, "session_manager_last_never");

    g.set_manager_open(true);
    let filter = input(&ui, "Filter sessions");
    filter.set_accessible_value("ORDERS");
    assert_eq!(labels(g.get_rows()), ["Orders"], "label or host, case-insensitive");
    filter.set_accessible_value("example");
    assert_eq!(labels(g.get_rows()), ["Old box"]);
    filter.set_accessible_value("zzz");
    assert_eq!(g.get_rows().row_count(), 0);
    assert!(!g.get_list_empty());
    filter.set_accessible_value("");
    assert_eq!(g.get_rows().row_count(), 3);

    // ---- selecting a row loads it into the form ----------------------------------------------
    find(&ui, "Orders", AccessibleRole::ListItem).invoke_accessible_default_action();
    assert_eq!(g.get_selected_id(), 2);
    assert_eq!(g.get_editing_id(), 2);
    assert_eq!(g.get_form().host, "db.orders.io");
    assert_eq!(g.get_form().environment, "prod");
    assert_eq!(input(&ui, "Hostname / IP:").accessible_value().unwrap(), "db.orders.io", "the field shows the loaded value");

    // Duplicate: same settings, new unsaved entry, translated "(copy)" label.
    button(&ui, "Duplicate").invoke_accessible_default_action();
    assert_eq!(g.get_editing_id(), -1);
    assert_eq!(g.get_selected_id(), -1);
    assert_eq!(g.get_form().label, "Orders (copy)");
    assert_eq!(g.get_form().host, "db.orders.io");

    // ---- validation messages (typed into the real widgets, Save clicked) ----------------------
    button(&ui, "+ New").invoke_accessible_default_action();
    assert_eq!(g.get_form().host, "localhost", "New clears the form");
    button(&ui, "Save").invoke_accessible_default_action();
    assert_eq!(g.get_form_error().key, "conn_val_name_empty");

    input(&ui, "Session name").set_accessible_value("Local");
    assert_eq!(g.get_form().label, "Local", "typing updates the bound form");
    input(&ui, "Port:").set_accessible_value("70000");
    button(&ui, "Save").invoke_accessible_default_action();
    assert_eq!(g.get_form_error().key, "conn_val_port_range");

    input(&ui, "Port:").set_accessible_value("27017");
    let mut f = g.get_form();
    f.auth_method = "password".into();
    g.set_form(f);
    button(&ui, "Save").invoke_accessible_default_action();
    assert_eq!(g.get_form_error().key, "conn_val_user_required");
    input(&ui, "User:").set_accessible_value("alice");

    // Test with an invalid form opens the dialog with the validation message, no Diagnose.
    // Test is disabled without a host (legacy); with an empty host it does nothing.
    input(&ui, "Hostname / IP:").set_accessible_value("");
    button(&ui, "Test").invoke_accessible_default_action();
    assert!(!g.get_test_open());
    input(&ui, "Hostname / IP:").set_accessible_value("db1");
    input(&ui, "Port:").set_accessible_value("0");
    button(&ui, "Test").invoke_accessible_default_action();
    assert!(g.get_test_open());
    assert!(!g.get_test_ok());
    assert_eq!(g.get_test_message().key, "conn_val_port_range");
    assert!(!g.get_can_diagnose());
    button(&ui, "OK").invoke_accessible_default_action();
    assert!(!g.get_test_open());

    // ---- paste a connection string into the URI field -----------------------------------------
    input(&ui, "Connection string").set_accessible_value("mongodb+srv://bob:secret@cluster0.abcd.mongodb.net/?authSource=admin");
    let f = g.get_form();
    assert_eq!(f.scheme, "mongodb+srv");
    assert_eq!(f.host, "cluster0.abcd.mongodb.net");
    assert_eq!(f.user, "bob");
    assert_eq!(f.password, "secret");
    assert_eq!(f.label, "Local", "a typed label is kept");
    assert!(g.get_filled() >= 3, "{}", g.get_filled());
    button(&ui, "Undo").invoke_accessible_default_action();
    assert_eq!(g.get_form().host, "db1", "undo restores the fields from before the paste");
    assert_eq!(g.get_form().port, "0");

    input(&ui, "Connection string").set_accessible_value("http://not-a-mongo-uri/xx");
    // Not applied on a plain edit of a non-URI; Enter / focus loss apply it.
    g.invoke_apply_uri("http://not-a-mongo-uri/xx".into());
    assert!(g.get_uri_error());

    // ---- Welcome: an invalid pasted string is refused without connecting -----------------------
    g.set_manager_open(false);
    g.invoke_welcome_connect_uri("nope".into());
    assert_eq!(g.get_welcome_error().key, "welcome_paste_invalid");
    assert_eq!(g.get_welcome_busy(), -1);

    // ---- shell: one window-level modal at a time, palette, shortcut sheet, "?" ----------------
    let sh = ui.global::<ShellUi>();
    assert_eq!(sh.get_modal(), "");
    // `changed` handlers (the root key handler takes focus back when the last overlay closes) run
    // from the event loop; there is none here, so run them by hand.
    sh.set_modal("about".into());
    slint::platform::update_timers_and_animations();
    sh.set_modal("".into());
    slint::platform::update_timers_and_animations();
    ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: "?".into() });
    ui.window().dispatch_event(slint::platform::WindowEvent::KeyReleased { text: "?".into() });
    assert_eq!(sh.get_modal(), "shortcuts", "? opens the shortcut sheet when no field has focus");
    assert!(sh.get_shortcut_rows().row_count() > 60);
    button(&ui, "Close").invoke_accessible_default_action();
    assert_eq!(sh.get_modal(), "");

    ui.invoke_open_palette();
    assert_eq!(sh.get_modal(), "palette");
    assert!(sh.get_palette_count() >= 5, "all commands listed with an empty query");
    input(&ui, "Type a command, or jump to a database or collection…").set_accessible_value("abou");
    assert_eq!(sh.get_palette_count(), 1);
    let first = sh.get_palette_rows().iter().find(|r| !r.header).unwrap();
    let label: String = first.parts.iter().map(|p| p.text.to_string()).collect();
    assert_eq!(label, "About");
    assert!(first.parts.iter().any(|p| p.hit && p.text == "Abou"), "the match is highlighted");
    sh.invoke_palette_run(0);
    assert_eq!(sh.get_modal(), "about", "running About replaces the palette");
    sh.set_modal("".into());

    // System frame toggle (View menu / palette) flips the window decoration flag.
    assert!(sh.get_native_frame());
    sh.invoke_set_native_frame(false);
    assert!(!sh.get_native_frame());
    assert!(ui.window().is_visible());

    crate::controllers::server::ui_tests::host_tab_flow(&ui, &server);

    drop(ui);
    let _ = std::fs::remove_dir_all(&root);
}

//! Headless behaviour of the server tabs, run from `crate::ui_tests` (one Slint platform per process).
//! No MongoDB and no event loop: async loads never come back, so this covers the synchronous paths
//! (tab strip, sections, destructive confirm, hand-over to the collection tabs).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery};
use slint::{ComponentHandle, Model};

use super::confirm::Ask;
use super::{Kind, ServerTabs};
use crate::msg::{msg, raw};
use crate::{AppWindow, AuditUi, CmdLogUi, CompareUi, GridfsUi, HostUi, ServerUi, ToolsUi, UsersUi, WatchUi};

fn find(ui: &AppWindow, label: &str, role: AccessibleRole) -> ElementHandle {
    ElementQuery::from_root(ui)
        .match_descendants()
        .match_accessible_label(label)
        .match_accessible_role(role)
        .find_first()
        .unwrap_or_else(|| panic!("no {role:?} labelled `{label}`"))
}

pub fn host_tab_flow(ui: &AppWindow, server: &Arc<ServerTabs>) {
    let g = ui.global::<ServerUi>();
    assert_eq!(g.get_tabs().row_count(), 0);
    assert_eq!(g.get_active(), -1);

    // ---- open the Host tab of a session: it covers the collection content ----------------------
    server.open(Kind::Host, "conn:7");
    assert_eq!(g.get_tabs().row_count(), 1);
    assert_eq!(g.get_active(), 0);
    assert_eq!(g.get_kind(), "host");
    let h = ui.global::<HostUi>();
    assert_eq!(h.get_section(), "overview");
    assert_eq!(h.get_interval(), 2000, "2 s by default outside PROD");
    find(ui, "Ops/s", AccessibleRole::Groupbox);
    // Opening it again only shows it.
    server.open(Kind::Host, "conn:7");
    assert_eq!(g.get_tabs().row_count(), 1);

    // ---- sections -------------------------------------------------------------------------------
    find(ui, "Current Operations", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(h.get_section(), "ops");
    assert!(h.get_ops_loading(), "the list loads on first show");
    find(ui, "Topology", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(h.get_section(), "topology");
    assert!(h.get_topo_loading());
    find(ui, "Overview", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(h.get_section(), "overview");

    // ---- users & roles: lists load on first show, the create form validates ----------------------
    find(ui, "Users", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(h.get_section(), "users");
    let u = ui.global::<UsersUi>();
    assert!(u.get_users_loading() && u.get_roles_loading());
    u.invoke_create_user();
    assert_eq!(u.get_form_mode(), "create-user");
    assert!(g.get_overlay_open());
    assert_eq!(u.get_form_db(), "admin");
    find(ui, "Create", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(u.get_form_error().key, "err_username_empty");
    find(ui, "Username", AccessibleRole::TextInput).set_accessible_value("alice");
    find(ui, "Roles (JSON array)", AccessibleRole::TextInput).set_accessible_value("{}");
    find(ui, "Create", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(u.get_form_error().key, "err_roles_not_array");
    find(ui, "Cancel", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(u.get_form_mode(), "");
    find(ui, "Roles", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(h.get_section(), "roles");
    find(ui, "Overview", AccessibleRole::Tab).invoke_accessible_default_action();

    // Refresh interval: Pause then 10 s.
    find(ui, "Pause", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(h.get_interval(), 0);
    find(ui, "10s", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(h.get_interval(), 10000);

    // ---- destructive confirm: a typed opid unlocks the action ------------------------------------
    let ran = Arc::new(AtomicBool::new(false));
    let r = ran.clone();
    let ask = Ask {
        title: msg("destructive_title_killOp", &[]),
        message: msg("destructive_irreversible", &[]),
        detail: "opid 42 · query · app.orders".into(),
        action: msg("destructive_action_killOp", &[]),
        expect: "42".into(),
        prod: true,
    };
    server.confirm.ask(ui, ask, move |_| r.store(true, Ordering::SeqCst));
    assert!(g.get_confirm_open());
    assert!(g.get_overlay_open(), "part of the window's modal stack");
    let field = find(ui, "Type 42 to confirm", AccessibleRole::TextInput);
    find(ui, "Kill operation", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(!ran.load(Ordering::SeqCst), "disabled until the opid is typed");
    field.set_accessible_value("4");
    find(ui, "Kill operation", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(!ran.load(Ordering::SeqCst));
    field.set_accessible_value("42");
    find(ui, "Kill operation", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(ran.load(Ordering::SeqCst));
    assert!(!g.get_confirm_open());

    // Cancel never runs the action.
    let ran = Arc::new(AtomicBool::new(false));
    let r = ran.clone();
    let ask = Ask { title: raw("t"), message: raw("m"), detail: String::new(), action: raw("Go"), expect: String::new(), prod: false };
    server.confirm.ask(ui, ask, move |_| r.store(true, Ordering::SeqCst));
    find(ui, "Cancel", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(!g.get_confirm_open() && !ran.load(Ordering::SeqCst));

    // ---- the collection strip takes over, the server tab comes back on click ----------------------
    // (The collection strip's tabs have no accessible action: call what its click calls.)
    g.invoke_deactivate();
    assert_eq!(g.get_active(), -1);
    assert_eq!(g.get_kind(), "");
    find(ui, "Overview · ", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(g.get_active(), 0);

    // ---- close ----------------------------------------------------------------------------------
    find(ui, "Close tab", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(g.get_tabs().row_count(), 0);
    assert_eq!(g.get_active(), -1);

    // ---- GridFS bucket tab --------------------------------------------------------------------------
    server.open(Kind::Gridfs { db: "media".into(), bucket: "fs".into() }, "conn:7");
    assert_eq!(g.get_kind(), "gridfs");
    let fs = ui.global::<GridfsUi>();
    assert_eq!(fs.get_bucket(), "media.fs");
    assert!(fs.get_loading(), "the first page loads on open");
    assert_eq!((fs.get_page(), fs.get_pages()), (1, 1));
    find(ui, "Search filename…", AccessibleRole::TextInput);
    find(ui, "GridFS ·  · media.fs", AccessibleRole::Tab);
    find(ui, "Close tab", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(g.get_tabs().row_count(), 0);
}

pub fn tools_flow(ui: &AppWindow, server: &Arc<ServerTabs>) {
    let g = ui.global::<ServerUi>();
    assert_eq!(g.get_tabs().row_count(), 0);

    // ---- Command log: app-wide tab, filled by the screens --------------------------------------------
    g.invoke_command("cmdlog".into());
    assert_eq!(g.get_kind(), "cmdlog");
    find(ui, "Executed commands will appear here.", AccessibleRole::Text);
    server.cmdlog.record("conn:7", "db.getSiblingDB(\"admin\").dropUser(\"bob\")".into(), 12);
    server.cmdlog.push(ui);
    let l = ui.global::<CmdLogUi>();
    assert_eq!(l.get_rows().row_count(), 1);
    l.invoke_select(0);
    assert_eq!(l.get_full_title(), "#1");
    assert!(l.get_full_text().contains("dropUser"));
    find(ui, "Clear", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(l.get_rows().row_count(), 0);
    // "Save to file" is off by default (prefs `command-log-to-file`) and remembered when toggled.
    assert!(!l.get_to_file());
    let to_file = find(ui, "Save to file", AccessibleRole::Checkbox);
    to_file.invoke_accessible_default_action();
    assert!(l.get_to_file());
    server.cmdlog.record("conn:7", "db.orders.find()".into(), 3);
    server.cmdlog.push(ui);
    assert_eq!(l.get_rows().row_count(), 1, "recorded in memory at once; the file write runs in the background");
    to_file.invoke_accessible_default_action();
    assert!(!l.get_to_file());
    // Deleting the files asks first.
    find(ui, "Delete log files", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(g.get_confirm_open());
    assert_eq!(g.get_confirm_title().key, "command_log_clear_files_title");
    g.invoke_cancel_confirm();
    assert!(!g.get_confirm_open());
    find(ui, "Copy folder path", AccessibleRole::Button);
    find(ui, "Clear", AccessibleRole::Button).invoke_accessible_default_action();

    // ---- Audit log: loads on first show; period and integrity check ------------------------------
    g.invoke_command("audit".into());
    assert_eq!(g.get_kind(), "audit");
    let a = ui.global::<AuditUi>();
    assert!(a.get_loading(), "the default period loads on first show");
    assert_eq!(a.get_range(), 1, "last 7 days by default");
    find(ui, "Last 30 days", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(a.get_range(), 2);
    find(ui, "PROD", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(a.get_env(), 1);
    find(ui, "Check integrity", AccessibleRole::Button);
    find(ui, "Export…", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(g.get_path_open() && g.get_path_value().ends_with(".jsonl"));
    find(ui, "Cancel", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(g.get_tabs().row_count(), 2);

    // ---- Atlas ------------------------------------------------------------------------------------
    g.invoke_command("atlas".into());
    assert_eq!(g.get_kind(), "atlas");
    find(ui, "Client ID", AccessibleRole::TextInput);
    assert_eq!(g.get_tabs().row_count(), 3);
    for i in (0..3).rev() {
        g.invoke_close(i);
    }
    assert_eq!(g.get_tabs().row_count(), 0);

    // ---- MCP dialog: token from the OS, port validated on save -------------------------------------
    let t = ui.global::<ToolsUi>();
    g.invoke_command("mcp".into());
    assert!(t.get_mcp_open() && g.get_overlay_open());
    assert!(lumio_domain::mcp::is_valid_token(&t.get_mcp_token()));
    assert_eq!(t.get_mcp_port(), "7737");
    let before = t.get_mcp_token();
    find(ui, "Regenerate", AccessibleRole::Button).invoke_accessible_default_action();
    assert_ne!(t.get_mcp_token(), before);
    find(ui, "Port", AccessibleRole::TextInput).set_accessible_value("80");
    find(ui, "Save", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(t.get_mcp_error().key, "mcp_port_invalid");
    // (Several "Close" buttons exist in the tree: call what the dialog's Close calls.)
    t.invoke_mcp_close();
    assert!(!t.get_mcp_open());

    // ---- Jobs indicator ----------------------------------------------------------------------------
    let job = server.jobs.register("orders.bin".into(), None);
    assert_eq!((t.get_jobs().row_count(), t.get_jobs_running()), (1, 1));
    find(ui, "⟳ 1 task", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(t.get_jobs_open());
    server.jobs.finish(job, "done", true);
    assert_eq!(t.get_jobs_running(), 0);
    find(ui, "Dismiss", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(t.get_jobs().row_count(), 0);
    assert!(!t.get_jobs_open(), "the list closes when empty");
    assert_eq!(t.get_decrypt_reason(), "", "no decrypt banner without a fallback event");
}

pub fn watch_and_compare_flow(ui: &AppWindow, server: &Arc<ServerTabs>) {
    let g = ui.global::<ServerUi>();
    assert_eq!(g.get_tabs().row_count(), 0);

    // ---- Watch a collection: the change stream starts as soon as the tab shows ------------------
    server.open_watch("conn:7", "app", "orders", "changes");
    assert_eq!(g.get_kind(), "watch");
    let w = ui.global::<WatchUi>();
    assert_eq!(w.get_scope(), "app.orders");
    assert_eq!(w.get_status(), "starting");
    find(ui, "Operations shown", AccessibleRole::Groupbox);
    // Pause, then Record again.
    find(ui, "Pause", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(w.get_status(), "paused");
    find(ui, "Record", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(w.get_status(), "starting");
    // Operation chips: click hides, solo shows only one.
    find(ui, "Insert", AccessibleRole::Checkbox).invoke_accessible_default_action();
    assert!(!w.get_op_on().row_data(0).unwrap());
    w.invoke_solo_op(3);
    let on: Vec<bool> = w.get_op_on().iter().collect();
    assert_eq!(on, [false, false, false, true, false]);
    // Export asks for a typed path; Cancel closes it.
    w.invoke_export();
    assert!(g.get_path_open() && g.get_overlay_open());
    assert!(g.get_path_value().ends_with("orders-changes.json"), "{}", g.get_path_value());
    find(ui, "Cancel", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(!g.get_path_open());

    // ---- Queries mode: nothing turns the profiler on until asked ---------------------------------
    find(ui, "Queries", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(w.get_mode(), "queries");
    assert_eq!(w.get_q_status(), "idle");
    find(ui, "Turn on profiler and start", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(w.get_q_status(), "starting");
    find(ui, "Pause", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(w.get_q_status(), "paused");

    // A deployment-wide watch has no profiler (it is per database).
    server.open_watch("conn:7", "", "", "queries");
    assert_eq!(g.get_tabs().row_count(), 2);
    assert_eq!(w.get_scope(), "");
    assert_eq!((w.get_q_status().as_str(), w.get_q_unavailable().as_str()), ("unavailable", "deployment"));
    find(ui, "Pick a database to watch queries", AccessibleRole::Groupbox);
    // Its change stream starts once its mode is shown.
    assert_eq!(w.get_status(), "paused");
    find(ui, "Data changes", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(w.get_status(), "starting");
    g.invoke_close(1);
    g.invoke_close(0);
    assert_eq!(g.get_tabs().row_count(), 0);

    // ---- Compare: sides are checked before anything runs ------------------------------------------
    server.open_compare("conn:7", "app", "orders");
    assert_eq!(g.get_kind(), "compare");
    let c = ui.global::<CompareUi>();
    assert_eq!(c.get_key(), "_id");
    find(ui, "Compare", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(c.get_error().key, "compare_err_pick_sides");
    assert!(!c.get_comparing());
    find(ui, "Dry run", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(c.get_sync_error().key, "compare_err_pick_sides");
    assert!(!c.get_can_apply(), "a real sync needs a dry run first");
    find(ui, "Key field", AccessibleRole::TextInput).set_accessible_value("sku");
    find(ui, "⇄ Reverse direction", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(c.get_reversed());
    assert_eq!(c.get_key(), "sku", "typed fields survive a redraw");
    // A second Compare tab is a separate tab.
    server.open_compare("conn:7", "app", "users");
    assert_eq!(g.get_tabs().row_count(), 2);
    assert_eq!(c.get_key(), "_id");
    g.invoke_select(0);
    assert_eq!(c.get_key(), "sku");
    g.invoke_close(1);
    g.invoke_close(0);
    assert_eq!(g.get_tabs().row_count(), 0);
}

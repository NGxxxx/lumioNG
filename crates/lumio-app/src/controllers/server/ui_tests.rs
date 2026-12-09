//! Headless behaviour of the server screens, run from `crate::ui_tests` (one Slint platform per process).
//! No MongoDB and no event loop: async loads never come back, so this covers the synchronous paths
//! (host page sections, destructive confirm, Watch / Compare work tabs, tools).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery};
use slint::{ComponentHandle, Model};

use super::confirm::Ask;
use super::users::{roles_json, validate, Call, Fields, Form};
use super::users_json;
use lumio_domain::users::UserRoleRef;
use super::ServerTabs;
use crate::controllers::nav_ctl::Nav;
use crate::msg::{msg, raw};
use crate::{AppWindow, AtlasUi, AuditUi, CmdLogUi, CompareUi, HostUi, NavUi, ServerUi, ShellUi, ToolsUi, UsersJsonUi, UsersUi, WatchUi};

fn find(ui: &AppWindow, label: &str, role: AccessibleRole) -> ElementHandle {
    ElementQuery::from_root(ui)
        .match_descendants()
        .match_accessible_label(label)
        .match_accessible_role(role)
        .find_first()
        .unwrap_or_else(|| panic!("no {role:?} labelled `{label}`"))
}

pub fn host_tab_flow(ui: &AppWindow, nav: &Arc<Nav>, server: &Arc<ServerTabs>) {
    let g = ui.global::<ServerUi>();
    let n = ui.global::<NavUi>();
    assert_eq!(n.get_work_tabs().row_count(), 0);
    assert_eq!(n.get_page(), "");

    // ---- a connected session shows its host page on the destination tab -------------------------
    nav.session_opened("conn:7", false);
    assert_eq!(n.get_page(), "", "no page until connected");
    nav.session_connected("conn:7");
    assert_eq!(n.get_page(), "host");
    assert!(n.get_on_destination());
    let h = ui.global::<HostUi>();
    assert_eq!(h.get_section(), "overview");
    assert_eq!(h.get_interval(), 2000, "2 s by default outside PROD");
    find(ui, "Ops/s", AccessibleRole::Groupbox);
    // Selecting it again only shows it.
    nav.select_host("conn:7");
    assert_eq!(n.get_page(), "host");
    assert!(ElementQuery::from_root(ui).match_descendants().match_accessible_label("Close tab").find_first().is_none(), "the destination is not closable");

    // ---- sections -------------------------------------------------------------------------------
    find(ui, "Current Operations", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(h.get_section(), "ops");
    assert_eq!(n.get_host_section(), "currentOps", "Nav keeps the section per session");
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
    // The JSON fields are code editors (0.6.0 CodeEditor), read back on submit.
    find(ui, "Roles (JSON array)", AccessibleRole::Groupbox);
    assert_eq!(users_json::text(0), "[]");
    users_json::type_text(0, "{}");
    find(ui, "Create", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(u.get_form_error().key, "err_roles_not_array");
    find(ui, "Cancel", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(u.get_form_mode(), "");
    assert_eq!(users_json::text(0), "", "closing the form drops the editors");

    // Roles: privileges in slot 0, inherited roles in slot 1, validated in that order.
    u.invoke_create_role();
    assert_eq!(u.get_form_mode(), "create-role");
    assert_eq!((users_json::text(0), users_json::text(1)), ("[]".to_string(), "[]".to_string()));
    find(ui, "Role name", AccessibleRole::TextInput).set_accessible_value("auditor");
    users_json::type_text(1, "1");
    find(ui, "Create", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(u.get_form_error().key, "err_roles_not_array");
    users_json::type_text(0, "x");
    find(ui, "Create", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(u.get_form_error().key, "err_privileges_invalid_json");
    find(ui, "Cancel", AccessibleRole::Button).invoke_accessible_default_action();

    // Edit roles: the user's roles round-trip through the editor unchanged.
    let refs = [UserRoleRef { role: "readWrite".into(), db: "shop".into() }, UserRoleRef { role: "read".into(), db: "logs\"x".into() }];
    let edit = Form::EditRoles { db: "admin".into(), user: "bob".into() };
    server.host.users.open_form(edit.clone(), Fields { json1: roles_json(&refs), ..Default::default() });
    assert_eq!(u.get_form_mode(), "edit-roles");
    assert_eq!(users_json::text(0), roles_json(&refs));
    // `submit` reads the same `users_json::text`; the service call itself needs a server, so the
    // validated call is checked here instead.
    let fields = Fields { json1: users_json::text(0), ..Default::default() };
    assert_eq!(validate(&edit, &fields), Ok(Call::UpdateRoles { db: "admin".into(), user: "bob".into(), roles: roles_json(&refs) }));
    // Escape in a JSON field goes on to the modal (its FocusScope closes the form); typing stays in the field.
    let jui = ui.global::<UsersJsonUi>();
    assert!(!jui.invoke_key(0, "\u{1b}".into(), false, false, false, false), "the editor passes Escape on");
    assert!(jui.invoke_key(0, "]".into(), false, false, false, false), "other keys are the editor's");
    find(ui, "Cancel", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(u.get_form_mode(), "");
    assert_eq!(users_json::text(0), "");
    // Change password has no JSON field: no editor is created.
    server.host.users.open_form(Form::Password { db: "admin".into(), user: "bob".into() }, Fields::default());
    assert!(!users_json::is_open(0) && !users_json::is_open(1));
    find(ui, "Cancel", AccessibleRole::Button).invoke_accessible_default_action();
    // A user form has the roles field only.
    u.invoke_create_user();
    assert!(users_json::is_open(0) && !users_json::is_open(1));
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

    // ---- another page hides the host page; Overview brings it back ---------------------------------
    nav.select_database("conn:7", "app");
    assert_eq!(n.get_page(), "database");
    assert!(ElementQuery::from_root(ui).match_descendants().match_accessible_label("Ops/s").find_first().is_none(), "not built while hidden");
    nav.select_host("conn:7");
    assert_eq!((n.get_page().as_str(), h.get_section().as_str()), ("host", "overview"));
    find(ui, "Ops/s", AccessibleRole::Groupbox);
}

/// The Welcome pane (no session open): Atlas is a folding section.
pub fn atlas_fold_flow(ui: &AppWindow, server: &Arc<ServerTabs>) {
    let _ = server;
    let atlas = ui.global::<AtlasUi>();
    let client_id = || ElementQuery::from_root(ui).match_descendants().match_accessible_label("Client ID").find_first();
    assert!(!atlas.get_open() && client_id().is_none());
    find(ui, "Browse Atlas clusters…", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(atlas.get_open());
    find(ui, "Client ID", AccessibleRole::TextInput);
    find(ui, "Browse Atlas clusters…", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(!atlas.get_open() && client_id().is_none());
    assert_eq!(ui.global::<NavUi>().get_work_tabs().row_count(), 0);
}

pub fn tools_flow(ui: &AppWindow, server: &Arc<ServerTabs>) {
    let g = ui.global::<ServerUi>();
    let n = ui.global::<NavUi>();
    let work = n.get_work_tabs().row_count();

    let sh = ui.global::<ShellUi>();

    // ---- Command log: docked under the content, filled by the screens ---------------------------------
    // shell.test.ts `the_command_log_starts_closed` / `log_height_clamps_to_60_500`.
    assert!(!sh.get_log_open());
    assert_eq!(sh.get_log_height(), 140.0);
    assert_eq!((sh.invoke_clamp_log_height(10.0), sh.invoke_clamp_log_height(9999.0)), (60.0, 500.0));
    assert!(!ui.get_log_visible());
    assert!(sh.invoke_run("view.toggleLog".into()));
    assert!(sh.get_log_open());
    assert!(ui.get_log_visible());
    assert_eq!((n.get_work_tabs().row_count(), n.get_work_kind().as_str()), (work, ""), "a dock, not a work tab");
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
    // The dock's ▾ and the command toggle close it.
    find(ui, "Toggle command log", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(!sh.get_log_open());
    assert!(ElementQuery::from_root(ui).match_descendants().match_accessible_label("Save to file").find_first().is_none(), "nothing is built while hidden");
    assert!(sh.invoke_run("view.toggleLog".into()) && sh.get_log_open());
    assert!(sh.invoke_run("view.toggleLog".into()) && !sh.get_log_open());

    // ---- status bar (StatusBar.test.ts): the Log button counts entries logged off screen ------------
    let unseen = |ui: &AppWindow| find(ui, "Command log", AccessibleRole::Button).accessible_description().unwrap_or_default().to_string();
    assert_eq!((l.get_unseen(), unseen(ui).as_str()), (0, ""), "no_unseen_dot_when_nothing_is_new");
    for _ in 0..2 {
        server.cmdlog.record("conn:7", "db.orders.find()".into(), 1);
        server.cmdlog.after_record(ui);
    }
    assert_eq!((l.get_unseen(), unseen(ui).as_str()), (2, "2"));
    // log_toggle_shows_the_unseen_count_and_toggles: the click opens the dock, which marks it all seen.
    find(ui, "Command log", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(sh.get_log_open());
    find(ui, "Toggle command log", AccessibleRole::Button);
    assert_eq!(l.get_unseen(), 0);
    server.cmdlog.record("conn:7", "db.orders.find()".into(), 1);
    server.cmdlog.after_record(ui);
    assert_eq!(l.get_unseen(), 0, "entries arriving while it is on screen are seen");
    find(ui, "Command log", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(!sh.get_log_open());

    // ---- Audit log: a dialog; loads on open, period and integrity check ----------------------------------
    assert!(sh.invoke_run("tools.auditLog".into()));
    assert_eq!(sh.get_modal(), "audit");
    assert_eq!(n.get_work_tabs().row_count(), work, "not a work tab");
    let a = ui.global::<AuditUi>();
    let last_30 = find(ui, "Last 30 days", AccessibleRole::Tab); // builds the dialog (its `init` loads)
    assert!(a.get_loading(), "the default period loads on open");
    assert_eq!(a.get_range(), 1, "last 7 days by default");
    last_30.invoke_accessible_default_action();
    assert_eq!(a.get_range(), 2);
    find(ui, "PROD", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(a.get_env(), 1);
    find(ui, "Check integrity", AccessibleRole::Button);
    find(ui, "Export…", AccessibleRole::Button).invoke_accessible_default_action();
    assert!(g.get_path_open() && g.get_path_value().ends_with(".jsonl"));
    find(ui, "Cancel", AccessibleRole::Button).invoke_accessible_default_action();
    // Dismissing (Escape / backdrop / Close) releases what it loaded.
    a.invoke_closed();
    sh.set_modal("".into());
    assert_eq!(a.get_rows().row_count(), 0);
    assert!(!a.get_loading());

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

pub fn watch_and_compare_flow(ui: &AppWindow, nav: &Arc<Nav>, _server: &Arc<ServerTabs>) {
    let g = ui.global::<ServerUi>();
    let n = ui.global::<NavUi>();
    assert_eq!(n.get_work_tabs().row_count(), 0);
    let id_at = |i: usize| n.get_work_tabs().row_data(i).expect("work tab").id;

    // ---- Watch a collection: a work tab; the change stream starts as soon as it shows ---------------
    nav.open_watch(Some("conn:7"), Some("app".into()), Some("orders".into()), None, "changes");
    assert_eq!(n.get_work_kind(), "watch");
    find(ui, "Watch: orders", AccessibleRole::Tab);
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
    // The same target on the same session is focused, not duplicated.
    nav.open_watch(Some("conn:7"), Some("app".into()), Some("orders".into()), None, "changes");
    assert_eq!(n.get_work_tabs().row_count(), 1);

    // ---- Queries mode: nothing turns the profiler on until asked ---------------------------------
    find(ui, "Queries", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(w.get_mode(), "queries");
    assert_eq!(w.get_q_status(), "idle");
    find(ui, "Turn on profiler and start", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(w.get_q_status(), "starting");
    find(ui, "Pause", AccessibleRole::Button).invoke_accessible_default_action();
    assert_eq!(w.get_q_status(), "paused");

    // A deployment-wide watch has no profiler (it is per database).
    nav.open_watch(Some("conn:7"), None, None, None, "queries");
    assert_eq!(n.get_work_tabs().row_count(), 2);
    assert_eq!(w.get_scope(), "");
    assert_eq!((w.get_q_status().as_str(), w.get_q_unavailable().as_str()), ("unavailable", "deployment"));
    find(ui, "Pick a database to watch queries", AccessibleRole::Groupbox);
    find(ui, "Watch: Whole deployment", AccessibleRole::Tab);
    // Its change stream starts once its mode is shown.
    assert_eq!(w.get_status(), "paused");
    find(ui, "Data changes", AccessibleRole::Tab).invoke_accessible_default_action();
    assert_eq!(w.get_status(), "starting");
    n.invoke_close_work(id_at(1));
    n.invoke_close_work(id_at(0));
    assert_eq!(n.get_work_tabs().row_count(), 0);
    assert!(n.get_on_destination(), "the last work tab closed: the destination shows");

    // ---- Compare: sides are checked before anything runs ------------------------------------------
    nav.open_compare(Some("conn:7"), "app", "orders");
    assert_eq!(n.get_work_kind(), "compare");
    find(ui, "Compare orders", AccessibleRole::Tab);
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
    nav.open_compare(Some("conn:7"), "app", "users");
    assert_eq!(n.get_work_tabs().row_count(), 2);
    assert_eq!(c.get_key(), "_id");
    n.invoke_activate_work(id_at(0));
    assert_eq!(c.get_key(), "sku");
    n.invoke_close_work(id_at(1));
    n.invoke_close_work(id_at(0));
    assert_eq!(n.get_work_tabs().row_count(), 0);
}

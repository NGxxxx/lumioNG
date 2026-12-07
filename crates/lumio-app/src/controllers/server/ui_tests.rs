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
use crate::{AppWindow, GridfsUi, HostUi, ServerUi, UsersUi};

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

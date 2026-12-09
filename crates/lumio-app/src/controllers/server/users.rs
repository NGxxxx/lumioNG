//! Users and Roles sections of the Host tab (port of `usersRoles.svelte.ts`, `UserList.svelte`,
//! `RoleList.svelte`): list, create, edit roles / privileges, change password, drop (confirmed).
//! One state per session; the window shows the session of the Host tab on screen.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use lumio_core::services::users as svc;
use lumio_core::state::AppState;
use lumio_domain::namespaces::validate_database_name;
use lumio_domain::users::{parse_privileges_input, parse_role_list, parse_roles_input, parse_user_list, validate_role_name, validate_username, RoleInfo, UserInfo};
use slint::{ComponentHandle, ModelRc, VecModel};

use super::confirm::{Ask, Confirm};
use super::host::row;
use super::users_json;
use crate::bridge::{lock, Bridge};
use crate::controllers::sessions::Sessions;
use crate::msg::{error_msg, msg, raw};
use crate::{AppWindow, Msg, UsersUi};

const DEFAULT_ROLES_DB: &str = "admin";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Form {
    CreateUser,
    EditRoles { db: String, user: String },
    Password { db: String, user: String },
    CreateRole,
    EditRole { db: String, role: String },
}

impl Form {
    fn mode(&self) -> &'static str {
        match self {
            Form::CreateUser => "create-user",
            Form::EditRoles { .. } => "edit-roles",
            Form::Password { .. } => "password",
            Form::CreateRole => "create-role",
            Form::EditRole { .. } => "edit-role",
        }
    }
}

/// What the form's fields hold when submitted.
#[derive(Debug, Clone, Default)]
pub struct Fields {
    pub db: String,
    pub name: String,
    pub password: String,
    pub json1: String,
    pub json2: String,
}

/// The service call a submitted form makes (validated), or the message key of the first problem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    CreateUser { db: String, user: String, password: String, roles: String },
    UpdateRoles { db: String, user: String, roles: String },
    Password { db: String, user: String, password: String },
    CreateRole { db: String, role: String, privileges: String, roles: String },
    UpdateRole { db: String, role: String, privileges: String, roles: String },
}

/// Validates a submitted form (database, name, then the JSON fields).
pub fn validate(form: &Form, f: &Fields) -> Result<Call, &'static str> {
    Ok(match form {
        Form::CreateUser => {
            if let Some(e) = validate_database_name(&f.db) {
                return Err(e);
            }
            if let Some(e) = validate_username(&f.name) {
                return Err(e);
            }
            let roles = parse_roles_input(&f.json1)?;
            Call::CreateUser { db: f.db.clone(), user: f.name.clone(), password: f.password.clone(), roles }
        }
        Form::EditRoles { db, user } => Call::UpdateRoles { db: db.clone(), user: user.clone(), roles: parse_roles_input(&f.json1)? },
        Form::Password { db, user } => Call::Password { db: db.clone(), user: user.clone(), password: f.password.clone() },
        Form::CreateRole => {
            if let Some(e) = validate_database_name(&f.db) {
                return Err(e);
            }
            if let Some(e) = validate_role_name(&f.name) {
                return Err(e);
            }
            let privileges = parse_privileges_input(&f.json1)?;
            let roles = parse_roles_input(&f.json2)?;
            Call::CreateRole { db: f.db.clone(), role: f.name.clone(), privileges, roles }
        }
        Form::EditRole { db, role } => {
            let privileges = parse_privileges_input(&f.json1)?;
            let roles = parse_roles_input(&f.json2)?;
            Call::UpdateRole { db: db.clone(), role: role.clone(), privileges, roles }
        }
    })
}

/// `[{role, db}]` as the edit form shows it (key order of 0.6.0's `JSON.stringify`).
pub fn roles_json(refs: &[lumio_domain::users::UserRoleRef]) -> String {
    let q = |s: &str| serde_json::Value::from(s).to_string();
    let items: Vec<String> = refs.iter().map(|r| format!(r#"{{"role":{},"db":{}}}"#, q(&r.role), q(&r.db))).collect();
    format!("[{}]", items.join(","))
}

#[derive(Default)]
struct Tab {
    users: Vec<UserInfo>,
    users_loading: bool,
    users_error: Option<Msg>,
    users_gen: u64,
    roles: Vec<RoleInfo>,
    roles_loading: bool,
    roles_error: Option<Msg>,
    roles_db: String,
    roles_gen: u64,
    loaded: bool,
}

#[derive(Default)]
struct State {
    tabs: HashMap<String, Tab>,
    shown: Option<String>,
    form: Option<(String, Form)>,
    form_busy: bool,
}

pub struct Users {
    b: Bridge,
    sessions: Arc<Sessions>,
    confirm: Arc<Confirm>,
    st: Mutex<State>,
    log: Mutex<Option<super::watch::LogHook>>,
}

/// The mongosh form of a validated form's call, for the command log (passwords masked).
pub fn call_cmd(c: &Call) -> String {
    use lumio_domain::mongosh as m;
    match c {
        Call::CreateUser { db, user, roles, .. } => m::create_user_cmd(db, user, roles),
        Call::UpdateRoles { db, user, roles } => m::update_user_roles_cmd(db, user, roles),
        Call::Password { db, user, .. } => m::change_user_password_cmd(db, user),
        Call::CreateRole { db, role, privileges, roles } => m::create_role_cmd(db, role, privileges, roles),
        Call::UpdateRole { db, role, privileges, roles } => m::update_role_cmd(db, role, privileges, roles),
    }
}

impl Users {
    pub fn new(b: Bridge, sessions: Arc<Sessions>, confirm: Arc<Confirm>) -> Arc<Users> {
        Arc::new(Users { b, sessions, confirm, st: Mutex::new(State::default()), log: Mutex::new(None) })
    }

    /// Records each command run (ruling 29).
    pub fn set_log(&self, f: impl Fn(&str, String, u64) + Send + Sync + 'static) {
        *lock(&self.log) = Some(Box::new(f));
    }

    fn log(&self, session: &str, cmd: String, t0: std::time::Instant) {
        if let Some(f) = lock(&self.log).as_ref() {
            f(session, cmd, t0.elapsed().as_millis() as u64);
        }
    }

    pub fn wire(self: &Arc<Self>, ui: &AppWindow) {
        let g = ui.global::<UsersUi>();
        let me = self.clone();
        g.on_load_roles(move |db| me.with_shown(|s| me.load_roles(s, db.to_string())));
        let me = self.clone();
        g.on_user_action(move |r, k| me.user_action(r.max(0) as usize, k));
        let me = self.clone();
        g.on_role_action(move |r, k| me.role_action(r.max(0) as usize, k));
        let me = self.clone();
        g.on_create_user(move || me.open_form(Form::CreateUser, Fields { db: "admin".into(), json1: "[]".into(), ..Default::default() }));
        let me = self.clone();
        g.on_create_role(move || {
            let db = me.with_tab(|t| t.roles_db.clone()).unwrap_or_else(|| DEFAULT_ROLES_DB.into());
            me.open_form(Form::CreateRole, Fields { db, json1: "[]".into(), json2: "[]".into(), ..Default::default() })
        });
        let me = self.clone();
        g.on_submit_form(move || me.submit());
        let me = self.clone();
        g.on_cancel_form(move || {
            lock(&me.st).form = None;
            me.b.with_ui(|ui| {
                ui.global::<UsersUi>().set_form_mode("".into());
                users_json::close(ui);
            });
        });
        users_json::wire(ui);
    }

    fn with_shown(&self, f: impl FnOnce(String)) {
        let shown = lock(&self.st).shown.clone();
        if let Some(s) = shown {
            f(s);
        }
    }

    fn with_tab<R>(&self, f: impl FnOnce(&Tab) -> R) -> Option<R> {
        let st = lock(&self.st);
        let id = st.shown.as_deref()?;
        st.tabs.get(id).map(f)
    }

    /// The Users / Roles section of `session` is on screen (`None`: not shown). Loads once.
    pub fn show(self: &Arc<Self>, session: Option<String>) {
        let load = {
            let mut st = lock(&self.st);
            st.shown = session.clone();
            match session {
                Some(id) => {
                    let t = st.tabs.entry(id.clone()).or_insert_with(|| Tab { roles_db: DEFAULT_ROLES_DB.into(), ..Default::default() });
                    let first = !t.loaded;
                    t.loaded = true;
                    first.then_some((id, t.roles_db.clone()))
                }
                None => None,
            }
        };
        if let Some((id, db)) = load {
            self.load_users(id.clone());
            self.load_roles(id, db);
        }
    }

    pub fn close(&self, session: &str) {
        let mut st = lock(&self.st);
        st.tabs.remove(session);
        if st.shown.as_deref() == Some(session) {
            st.shown = None;
        }
    }

    fn load_users(self: &Arc<Self>, id: String) {
        let generation = {
            let mut st = lock(&self.st);
            let Some(t) = st.tabs.get_mut(&id) else { return };
            t.users_loading = true;
            t.users_gen += 1;
            t.users_gen
        };
        self.b.with_ui(|ui| self.push(ui));
        let (core, me, sid) = (self.b.core.clone(), self.clone(), id.clone());
        self.b.run_busy(
            "common_running",
            async move {
                let text = svc::list_users(sid, core.state::<AppState>()).await.map_err(|e| error_msg(&e))?;
                parse_user_list(&text).map_err(|e| raw(e.to_string()))
            },
            move |ui, res| {
                {
                    let mut st = lock(&me.st);
                    let Some(t) = st.tabs.get_mut(&id) else { return };
                    if t.users_gen != generation {
                        return; // superseded by a newer load
                    }
                    t.users_loading = false;
                    match res {
                        Ok(u) => {
                            t.users = u;
                            t.users_error = None;
                        }
                        Err(m) => t.users_error = Some(m),
                    }
                }
                me.push(ui);
            },
        );
    }

    fn load_roles(self: &Arc<Self>, id: String, db: String) {
        let generation = {
            let mut st = lock(&self.st);
            let Some(t) = st.tabs.get_mut(&id) else { return };
            t.roles_loading = true;
            t.roles_gen += 1;
            t.roles_gen
        };
        self.b.with_ui(|ui| self.push(ui));
        let (core, me, sid, qdb) = (self.b.core.clone(), self.clone(), id.clone(), db.clone());
        self.b.run_busy(
            "common_running",
            async move {
                let text = svc::list_roles(sid, qdb, core.state::<AppState>()).await.map_err(|e| error_msg(&e))?;
                parse_role_list(&text).map_err(|e| raw(e.to_string()))
            },
            move |ui, res| {
                {
                    let mut st = lock(&me.st);
                    let Some(t) = st.tabs.get_mut(&id) else { return };
                    if t.roles_gen != generation {
                        return;
                    }
                    t.roles_loading = false;
                    match res {
                        Ok(r) => {
                            t.roles = r;
                            t.roles_db = db;
                            t.roles_error = None;
                        }
                        Err(m) => t.roles_error = Some(m),
                    }
                }
                me.push(ui);
            },
        );
    }

    fn read_only(&self, id: &str) -> bool {
        self.sessions.session_info(id).is_none_or(|s| s.read_only)
    }

    fn user_action(self: &Arc<Self>, r: usize, k: i32) {
        let Some(id) = lock(&self.st).shown.clone() else { return };
        let Some(u) = self.with_tab(|t| t.users.get(r).cloned()).flatten() else { return };
        if self.read_only(&id) {
            return;
        }
        match k {
            0 => self.open_form(Form::Password { db: u.db.clone(), user: u.user.clone() }, Fields::default()),
            1 => self.open_form(Form::EditRoles { db: u.db.clone(), user: u.user.clone() }, Fields { json1: roles_json(&u.roles), ..Default::default() }),
            _ => {
                let ask = Ask {
                    title: msg("user_list_drop_title", &[]),
                    message: msg("user_list_drop_body", &[&u.user]),
                    detail: String::new(),
                    action: msg("user_list_drop", &[]),
                    expect: String::new(),
                    prod: false,
                };
                let me = self.clone();
                self.b.with_ui(|ui| {
                    self.confirm.ask(ui, ask, move |_| {
                        let (core, sid, me2, rid) = (me.b.core.clone(), id.clone(), me.clone(), id.clone());
                        let (cmd, t0) = (lumio_domain::mongosh::drop_user_cmd(&u.db, &u.user), std::time::Instant::now());
                        me.b.run_busy("common_running", async move { svc::drop_user(sid, u.db, u.user, core.state::<AppState>()).await }, move |ui, res| {
                            if res.is_ok() {
                                me2.log(&rid, cmd, t0);
                            }
                            if let Err(e) = res {
                                if let Some(t) = lock(&me2.st).tabs.get_mut(&rid) {
                                    t.users_error = Some(error_msg(&e));
                                }
                                me2.push(ui);
                            } else {
                                me2.load_users(rid);
                            }
                        });
                    })
                });
            }
        }
    }

    fn role_action(self: &Arc<Self>, r: usize, k: i32) {
        let Some(id) = lock(&self.st).shown.clone() else { return };
        let Some(role) = self.with_tab(|t| t.roles.get(r).cloned()).flatten() else { return };
        if self.read_only(&id) {
            return;
        }
        if k == 0 {
            let privileges = serde_json::Value::Array(role.privileges.clone()).to_string();
            self.open_form(Form::EditRole { db: role.db.clone(), role: role.role.clone() }, Fields { json1: privileges, json2: roles_json(&role.roles), ..Default::default() });
            return;
        }
        if role.is_builtin {
            return;
        }
        let ask = Ask {
            title: msg("role_list_drop_title", &[]),
            message: msg("role_list_drop_body", &[&role.role]),
            detail: String::new(),
            action: msg("role_list_drop", &[]),
            expect: String::new(),
            prod: false,
        };
        let me = self.clone();
        self.b.with_ui(|ui| {
            self.confirm.ask(ui, ask, move |_| {
                let (core, sid, me2, rid, db) = (me.b.core.clone(), id.clone(), me.clone(), id.clone(), role.db.clone());
                let (cmd, t0) = (lumio_domain::mongosh::drop_role_cmd(&role.db, &role.role), std::time::Instant::now());
                me.b.run_busy("common_running", async move { svc::drop_role(sid, role.db, role.role, core.state::<AppState>()).await }, move |ui, res| {
                    if res.is_ok() {
                        me2.log(&rid, cmd, t0);
                    }
                    if let Err(e) = res {
                        if let Some(t) = lock(&me2.st).tabs.get_mut(&rid) {
                            t.roles_error = Some(error_msg(&e));
                        }
                        me2.push(ui);
                    } else {
                        me2.load_roles(rid, db);
                    }
                });
            })
        });
    }

    pub(crate) fn open_form(&self, form: Form, f: Fields) {
        let target = match &form {
            Form::EditRoles { user, .. } | Form::Password { user, .. } => user.clone(),
            Form::EditRole { role, .. } => role.clone(),
            _ => String::new(),
        };
        let mode = form.mode();
        // The JSON fields the form shows: roles (users), privileges + inherited roles (roles).
        let fields = match &form {
            Form::Password { .. } => [None, None],
            Form::CreateUser | Form::EditRoles { .. } => [Some(f.json1.as_str()), None],
            Form::CreateRole | Form::EditRole { .. } => [Some(f.json1.as_str()), Some(f.json2.as_str())],
        };
        {
            let mut st = lock(&self.st);
            let Some(id) = st.shown.clone() else { return };
            st.form = Some((id, form));
            st.form_busy = false;
        }
        self.b.with_ui(|ui| {
            let g = ui.global::<UsersUi>();
            g.set_form_target(target.into());
            g.set_form_db(f.db.into());
            g.set_form_name(f.name.into());
            g.set_form_password(f.password.into());
            users_json::open(ui, fields);
            g.set_form_error(Msg::default());
            g.set_form_busy(false);
            g.set_form_mode(mode.into());
        });
    }

    fn submit(self: &Arc<Self>) {
        let Some((id, form)) = lock(&self.st).form.clone() else { return };
        let Some(ui) = self.b.ui.upgrade() else { return };
        let g = ui.global::<UsersUi>();
        let fields = Fields {
            db: g.get_form_db().to_string(),
            name: g.get_form_name().to_string(),
            password: g.get_form_password().to_string(),
            json1: users_json::text(0),
            json2: users_json::text(1),
        };
        let call = match validate(&form, &fields) {
            Ok(c) => c,
            Err(key) => {
                g.set_form_error(msg(key, &[]));
                return;
            }
        };
        g.set_form_error(Msg::default());
        g.set_form_busy(true);
        lock(&self.st).form_busy = true;
        let (core, me) = (self.b.core.clone(), self.clone());
        let sid = id.clone();
        let (cmd, t0) = (call_cmd(&call), std::time::Instant::now());
        self.b.run_busy(
            "common_running",
            async move {
                let state = core.state::<AppState>();
                // Which list to reload afterwards: Some(None) users, Some(Some(db)) roles of db.
                match call {
                    Call::CreateUser { db, user, password, roles } => svc::create_user(sid, db, user, password, roles, state).await.map(|_| Some(None)),
                    Call::UpdateRoles { db, user, roles } => svc::update_user_roles(sid, db, user, roles, state).await.map(|_| Some(None)),
                    Call::Password { db, user, password } => svc::change_user_password(sid, db, user, password, state).await.map(|_| None),
                    Call::CreateRole { db, role, privileges, roles } => svc::create_role(sid, db.clone(), role, privileges, roles, state).await.map(|_| Some(Some(db))),
                    Call::UpdateRole { db, role, privileges, roles } => svc::update_role(sid, db.clone(), role, privileges, roles, state).await.map(|_| Some(Some(db))),
                }
            },
            move |ui, res| {
                lock(&me.st).form_busy = false;
                let g = ui.global::<UsersUi>();
                g.set_form_busy(false);
                match res {
                    Ok(reload) => {
                        me.log(&id, cmd, t0);
                        lock(&me.st).form = None;
                        g.set_form_mode("".into());
                        users_json::close(ui);
                        match reload {
                            Some(None) => me.load_users(id),
                            Some(Some(db)) => me.load_roles(id, db),
                            None => {}
                        }
                    }
                    Err(e) => g.set_form_error(error_msg(&e)),
                }
            },
        );
    }

    /// Pushes the shown session's lists. UI thread only.
    pub fn push(&self, ui: &AppWindow) {
        let st = lock(&self.st);
        let Some(id) = st.shown.as_deref() else { return };
        let Some(t) = st.tabs.get(id) else { return };
        let read_only = self.read_only(id);
        let g = ui.global::<UsersUi>();
        g.set_read_only(read_only);
        let users: Vec<_> = t
            .users
            .iter()
            .map(|u| row(vec![u.user.clone(), u.db.clone(), u.roles.iter().map(|r| format!("{}@{}", r.role, r.db)).collect::<Vec<_>>().join(", ")], false, false, !read_only))
            .collect();
        g.set_users(ModelRc::new(VecModel::from(users)));
        g.set_users_loading(t.users_loading);
        g.set_users_error(t.users_error.clone().unwrap_or_default());
        let roles: Vec<_> = t
            .roles
            .iter()
            .map(|r| {
                let mut x = row(
                    vec![r.role.clone(), r.db.clone(), if r.is_builtin { "✓".into() } else { "—".into() }, r.privileges.len().to_string()],
                    false,
                    false,
                    !read_only,
                );
                x.locked = r.is_builtin;
                x
            })
            .collect();
        g.set_roles(ModelRc::new(VecModel::from(roles)));
        g.set_roles_loading(t.roles_loading);
        g.set_roles_error(t.roles_error.clone().unwrap_or_default());
        if !t.roles_loading {
            g.set_roles_db(t.roles_db.as_str().into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(db: &str, name: &str, j1: &str, j2: &str) -> Fields {
        Fields { db: db.into(), name: name.into(), password: "pw".into(), json1: j1.into(), json2: j2.into() }
    }

    #[test]
    fn create_user_checks_database_name_and_roles_json() {
        assert_eq!(validate(&Form::CreateUser, &f("", "a", "[]", "")), Err("err_db_name_empty"));
        assert_eq!(validate(&Form::CreateUser, &f("admin", " ", "[]", "")), Err("err_username_empty"));
        assert_eq!(validate(&Form::CreateUser, &f("admin", "a", "{", "")), Err("err_roles_invalid_json"));
        assert_eq!(validate(&Form::CreateUser, &f("admin", "a", "{}", "")), Err("err_roles_not_array"));
        let ok = validate(&Form::CreateUser, &f("admin", "a", r#"[{"role":"read","db":"x"}]"#, "")).unwrap();
        assert_eq!(ok, Call::CreateUser { db: "admin".into(), user: "a".into(), password: "pw".into(), roles: r#"[{"role":"read","db":"x"}]"#.into() });
    }

    #[test]
    fn roles_check_privileges_then_inherited_roles() {
        assert_eq!(validate(&Form::CreateRole, &f("admin", "", "[]", "[]")), Err("err_role_name_empty"));
        assert_eq!(validate(&Form::CreateRole, &f("admin", "r", "x", "[]")), Err("err_privileges_invalid_json"));
        assert_eq!(validate(&Form::CreateRole, &f("admin", "r", "[]", "1")), Err("err_roles_not_array"));
        let edit = Form::EditRole { db: "shop".into(), role: "r".into() };
        assert!(matches!(validate(&edit, &f("", "", "", "")), Ok(Call::UpdateRole { .. })), "empty fields mean []");
    }

    #[test]
    fn edit_forms_show_role_refs_as_compact_json() {
        let refs = vec![lumio_domain::users::UserRoleRef { role: "read".into(), db: "logs".into() }];
        assert_eq!(roles_json(&refs), r#"[{"role":"read","db":"logs"}]"#);
        assert_eq!(roles_json(&[]), "[]");
    }
}

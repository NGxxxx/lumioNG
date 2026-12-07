//! Parse and validate MongoDB user and role documents (usersInfo/rolesInfo responses).
//! Port of `users.ts`. List parsers return `Err` where the TS code threw (invalid JSON).
use serde_json::Value;

use crate::js::trim;
use crate::js_compat::{js_string, stringify};
use crate::json_util::parse_obj;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRoleRef {
    pub role: String,
    pub db: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserInfo {
    pub user: String,
    pub db: String,
    pub roles: Vec<UserRoleRef>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RoleInfo {
    pub role: String,
    pub db: String,
    pub is_builtin: bool,
    /// Pass-through BSON, not modeled further.
    pub privileges: Vec<Value>,
    /// Inherited roles.
    pub roles: Vec<UserRoleRef>,
}

/// `String(v ?? "")`.
fn string_or_empty(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(v) => js_string(v),
    }
}

fn role_refs(v: Option<&Value>) -> Vec<UserRoleRef> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|r| r.is_object() || r.is_array())
        .map(|r| UserRoleRef { role: string_or_empty(r.get("role")), db: string_or_empty(r.get("db")) })
        .collect()
}

fn list<'a>(d: &'a serde_json::Map<String, Value>, k: &str) -> impl Iterator<Item = &'a Value> {
    d.get(k).and_then(Value::as_array).into_iter().flatten()
}

/// Curate a `usersInfo` response into a list of users.
pub fn parse_user_list(json: &str) -> Result<Vec<UserInfo>, serde_json::Error> {
    let d = parse_obj(json)?;
    Ok(list(&d, "users")
        .map(|u| UserInfo { user: string_or_empty(u.get("user")), db: string_or_empty(u.get("db")), roles: role_refs(u.get("roles")) })
        .collect())
}

/// Curate a `rolesInfo` response into a list of roles.
pub fn parse_role_list(json: &str) -> Result<Vec<RoleInfo>, serde_json::Error> {
    let d = parse_obj(json)?;
    Ok(list(&d, "roles")
        .map(|r| RoleInfo {
            role: string_or_empty(r.get("role")),
            db: string_or_empty(r.get("db")),
            is_builtin: r.get("isBuiltin") == Some(&Value::Bool(true)),
            privileges: r.get("privileges").and_then(Value::as_array).cloned().unwrap_or_default(),
            roles: role_refs(r.get("roles")),
        })
        .collect())
}

/// Message key or `None`.
pub fn validate_username(name: &str) -> Option<&'static str> {
    trim(name).is_empty().then_some("err_username_empty")
}

/// Message key or `None`.
pub fn validate_role_name(name: &str) -> Option<&'static str> {
    trim(name).is_empty().then_some("err_role_name_empty")
}

fn parse_json_array_input(text: &str, invalid: &'static str, not_array: &'static str) -> Result<String, &'static str> {
    let t = trim(text);
    let v: Value = serde_json::from_str(if t.is_empty() { "[]" } else { t }).map_err(|_| invalid)?;
    if !v.is_array() {
        return Err(not_array);
    }
    Ok(stringify(&v))
}

/// Validate a `{role, db}[]` field (a user's roles, or a role's inherited roles); `Ok` is compact JSON.
pub fn parse_roles_input(text: &str) -> Result<String, &'static str> {
    parse_json_array_input(text, "err_roles_invalid_json", "err_roles_not_array")
}

/// Validate a privileges-array field for createRole/updateRole; `Ok` is compact JSON.
pub fn parse_privileges_input(text: &str) -> Result<String, &'static str> {
    parse_json_array_input(text, "err_privileges_invalid_json", "err_privileges_not_array")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn users_json() -> String {
        json!({ "users": [
            { "user": "alice", "db": "admin", "roles": [{ "role": "readWrite", "db": "shop" }, { "role": "read", "db": "logs" }] },
            { "user": "bob", "db": "shop", "roles": [] }
        ], "ok": 1 })
        .to_string()
    }
    fn roles_json() -> String {
        json!({ "roles": [
            { "role": "read", "db": "admin", "isBuiltin": true, "privileges": [], "roles": [] },
            { "role": "reportViewer", "db": "admin", "isBuiltin": false,
              "privileges": [{ "resource": { "db": "shop", "collection": "orders" }, "actions": ["find"] }],
              "roles": [{ "role": "read", "db": "shop" }] }
        ], "ok": 1 })
        .to_string()
    }
    fn r(role: &str, db: &str) -> UserRoleRef {
        UserRoleRef { role: role.into(), db: db.into() }
    }

    #[test]
    fn users_with_roles() {
        let users = parse_user_list(&users_json()).unwrap();
        assert_eq!(users.len(), 2);
        assert_eq!(users[0], UserInfo { user: "alice".into(), db: "admin".into(), roles: vec![r("readWrite", "shop"), r("read", "logs")] });
        assert!(users[1].roles.is_empty());
        assert!(parse_user_list(&json!({ "ok": 1 }).to_string()).unwrap().is_empty());
    }

    #[test]
    fn roles_builtin_privileges_inherited() {
        let roles = parse_role_list(&roles_json()).unwrap();
        assert_eq!(roles.len(), 2);
        assert!(roles[0].is_builtin);
        assert!(!roles[1].is_builtin);
        assert_eq!(roles[1].privileges, vec![json!({ "resource": { "db": "shop", "collection": "orders" }, "actions": ["find"] })]);
        assert_eq!(roles[1].roles, vec![r("read", "shop")]);
        assert!(parse_role_list(&json!({ "ok": 1 }).to_string()).unwrap().is_empty());
    }

    #[test]
    fn name_validation() {
        assert_eq!(validate_username("alice"), None);
        assert_eq!(validate_username(""), Some("err_username_empty"));
        assert_eq!(validate_username("   "), Some("err_username_empty"));
        assert_eq!(validate_role_name("reportViewer"), None);
        assert_eq!(validate_role_name(""), Some("err_role_name_empty"));
    }

    #[test]
    fn roles_input() {
        assert_eq!(parse_roles_input("[{\"role\":\"read\",\"db\":\"shop\"}]"), Ok("[{\"role\":\"read\",\"db\":\"shop\"}]".into()));
        assert_eq!(parse_roles_input("   "), Ok("[]".into()));
        assert_eq!(parse_roles_input("{bad"), Err("err_roles_invalid_json"));
        assert_eq!(parse_roles_input("{\"role\":\"read\"}"), Err("err_roles_not_array"));
    }

    #[test]
    fn privileges_input() {
        assert!(parse_privileges_input("[{\"resource\":{\"db\":\"shop\",\"collection\":\"\"},\"actions\":[\"find\"]}]").is_ok());
        assert_eq!(parse_privileges_input(""), Ok("[]".into()));
        assert_eq!(parse_privileges_input("[1,"), Err("err_privileges_invalid_json"));
        assert_eq!(parse_privileges_input("{\"a\":1}"), Err("err_privileges_not_array"));
    }
}

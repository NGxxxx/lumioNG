//! `$project` / `$addFields` / `$set` form codec. Port of `project.ts`.

use serde_json::{Map, Value};

use crate::js_compat::stringify;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectMode {
    Include,
    Exclude,
    Rename,
    Expr,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectEntry {
    pub field: String,
    pub mode: ProjectMode,
    /// Rename: the source path (no `$`). Expr: the JSON text of the expression.
    pub value: Option<String>,
}

pub type ProjectModel = Vec<ProjectEntry>;

/// `allow_flags`: only `$project` has include/exclude; in `$addFields`/`$set` 1/0 is an expression.
pub fn parse_project(body: &Value, allow_flags: bool) -> Option<ProjectModel> {
    let o = body.as_object()?;
    if o.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(o.len());
    for (field, v) in o {
        let field = field.clone();
        let n = v.as_f64();
        if allow_flags && n == Some(1.0) {
            out.push(ProjectEntry { field, mode: ProjectMode::Include, value: None });
        } else if allow_flags && n == Some(0.0) {
            out.push(ProjectEntry { field, mode: ProjectMode::Exclude, value: None });
        } else if let Some(rest) = v.as_str().and_then(|s| s.strip_prefix('$')) {
            out.push(ProjectEntry { field, mode: ProjectMode::Rename, value: Some(rest.to_string()) });
        } else {
            // a nested plain object that is not an operator expression ({a: {b: 1}}) is a sub-projection
            if let Some(inner) = v.as_object() {
                if !inner.keys().next().is_some_and(|k| k.starts_with('$')) {
                    return None;
                }
            }
            // JS also re-checked JSON round-trip exactness; every serde_json value round-trips.
            out.push(ProjectEntry { field, mode: ProjectMode::Expr, value: Some(stringify(v)) });
        }
    }
    Some(out)
}

pub fn build_project(m: &[ProjectEntry]) -> Value {
    let mut out = Map::new();
    for p in m {
        let v = match p.mode {
            ProjectMode::Include => Value::from(1),
            ProjectMode::Exclude => Value::from(0),
            ProjectMode::Rename => Value::from(format!("${}", p.value.as_deref().unwrap_or(""))),
            ProjectMode::Expr => {
                let text = p.value.as_deref().unwrap_or("");
                // half-typed expression: keep as a string literal
                serde_json::from_str(text).unwrap_or_else(|_| Value::from(text))
            }
        };
        out.insert(p.field.clone(), v);
    }
    Value::Object(out)
}

pub fn summarize_project(m: &[ProjectEntry]) -> String {
    let of = |mode| m.iter().filter(move |p| p.mode == mode);
    let mut parts = Vec::new();
    let join = |it: Vec<String>| it.join(", ");
    let keep: Vec<String> = of(ProjectMode::Include).map(|p| p.field.clone()).collect();
    if !keep.is_empty() {
        parts.push(format!("keep {}", join(keep)));
    }
    let drop: Vec<String> = of(ProjectMode::Exclude).map(|p| p.field.clone()).collect();
    if !drop.is_empty() {
        parts.push(format!("drop {}", join(drop)));
    }
    let ren: Vec<String> =
        of(ProjectMode::Rename).map(|p| format!("{}→{}", p.value.as_deref().unwrap_or(""), p.field)).collect();
    if !ren.is_empty() {
        parts.push(format!("rename {}", join(ren)));
    }
    let exp: Vec<String> = of(ProjectMode::Expr).map(|p| p.field.clone()).collect();
    if !exp.is_empty() {
        parts.push(format!("compute {}", join(exp)));
    }
    parts.join(" · ")
}

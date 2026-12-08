//! The structured stage forms of the builder (ports of `builder/GroupForm`, `SortForm`, `ProjectForm`
//! and the `$lookup` / `$unwind` / `$unset` parts of `SimpleForms`) as pure edits on a
//! [`StageForm`], plus their flat row model for the window (`FormRow`).

use lumio_domain::stage_forms::group::{Accumulator, GroupOp};
use lumio_domain::stage_forms::project::{ProjectEntry, ProjectMode};
use lumio_domain::stage_forms::simple::SortKey;
use lumio_domain::stage_forms::StageForm;

/// `$group` calculation operators in the form's order (0.6.0 `OPS`).
pub const GROUP_OPS: [GroupOp; 9] =
    [GroupOp::Count, GroupOp::Sum, GroupOp::Avg, GroupOp::Min, GroupOp::Max, GroupOp::First, GroupOp::Last, GroupOp::Push, GroupOp::AddToSet];
const PROJECT_MODES: [ProjectMode; 4] = [ProjectMode::Include, ProjectMode::Exclude, ProjectMode::Rename, ProjectMode::Expr];
const SET_MODES: [ProjectMode; 2] = [ProjectMode::Rename, ProjectMode::Expr];
/// `$lookup` fields in form order.
pub const LOOKUP_KEYS: [&str; 4] = ["from", "localField", "foreignField", "as"];

/// One row of a structured form. `kind`: `by` (group-by field), `acc` (calculation), `sort`,
/// `proj` (project / addFields / set), `kv` (lookup / unwind field named by `a`), `unset`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub kind: &'static str,
    pub a: String,
    pub b: String,
    pub c: String,
    /// ComboBox index: group operator, sort direction (0 ↑, 1 ↓), project mode.
    pub idx: i32,
    pub removable: bool,
}

fn row(kind: &'static str, a: &str, b: &str, c: &str, idx: i32, removable: bool) -> Row {
    Row { kind, a: a.into(), b: b.into(), c: c.into(), idx, removable }
}

/// The form's kind name for the window ("" = not a structured form).
pub fn kind_of(form: &StageForm) -> &'static str {
    match form {
        StageForm::Group(_) => "group",
        StageForm::Sort(_) => "sort",
        StageForm::Project(_) => "project",
        StageForm::AddFields(_) => "addFields",
        StageForm::Lookup(_) => "lookup",
        StageForm::Unwind(_) => "unwind",
        StageForm::Unset(_) => "unset",
        _ => "",
    }
}

fn modes(form: &StageForm) -> &'static [ProjectMode] {
    if matches!(form, StageForm::Project(_)) {
        &PROJECT_MODES
    } else {
        &SET_MODES
    }
}

/// `(check, rows)`: check = group "All documents" / unwind "keep empty".
pub fn rows(form: &StageForm) -> (bool, Vec<Row>) {
    match form {
        StageForm::Group(g) => {
            let by = g.by.clone().unwrap_or_default();
            let mut out: Vec<Row> = by.iter().map(|p| row("by", p, "", "", 0, by.len() > 1)).collect();
            for a in &g.accumulators {
                let idx = GROUP_OPS.iter().position(|o| *o == a.op).unwrap_or(0) as i32;
                out.push(row("acc", a.field.as_deref().unwrap_or(""), "", &a.name, idx, true));
            }
            (g.by.is_none(), out)
        }
        StageForm::Sort(s) => (false, s.iter().map(|k| row("sort", &k.field, "", "", i32::from(k.dir == -1), s.len() > 1)).collect()),
        StageForm::Project(p) | StageForm::AddFields(p) => {
            let m = modes(form);
            (
                false,
                p.iter()
                    .map(|e| row("proj", &e.field, "", e.value.as_deref().unwrap_or(""), m.iter().position(|x| *x == e.mode).unwrap_or(0) as i32, true))
                    .collect(),
            )
        }
        StageForm::Lookup(l) => {
            let vals = [&l.from, &l.local_field, &l.foreign_field, &l.as_];
            (false, LOOKUP_KEYS.iter().zip(vals).map(|(k, v)| row("kv", k, v, "", 0, false)).collect())
        }
        StageForm::Unwind(u) => (u.preserve, vec![row("kv", "path", &u.path, "", 0, false)]),
        StageForm::Unset(f) => (false, f.iter().map(|p| row("unset", p, "", "", 0, f.len() > 1)).collect()),
        _ => (false, Vec::new()),
    }
}

/// 0.6.0 `nameFor`: the default name of a calculation.
fn name_for(op: GroupOp, field: &str) -> String {
    if op == GroupOp::Count {
        "count".into()
    } else {
        format!("{}_{}", op.as_str(), field.rsplit('.').next().unwrap_or(""))
    }
}

/// Edits row `i` (as listed by [`rows`]): `field` = `a` | `c` (text) | `idx` (ComboBox index) |
/// `check` (`"true"` / `"false"`, `i` ignored). Returns whether anything changed.
pub fn edit(form: &mut StageForm, i: usize, field: &str, value: &str) -> bool {
    let before = form.clone();
    let v = value.trim();
    let idx = value.parse::<usize>().unwrap_or(0);
    let m = modes(form);
    match form {
        StageForm::Group(g) => {
            if field == "check" {
                g.by = if value == "true" { None } else { Some(vec![String::new()]) };
            } else {
                let nby = g.by.as_ref().map_or(0, Vec::len);
                if i < nby {
                    if let (Some(by), "a") = (g.by.as_mut(), field) {
                        by[i] = v.to_string();
                    }
                } else if let Some(a) = g.accumulators.get_mut(i - nby) {
                    match field {
                        "a" => a.field = Some(v.to_string()),
                        "c" => a.name = v.to_string(),
                        // 0.6.0 `setAcc`: switching to count drops the field.
                        "idx" => {
                            a.op = GROUP_OPS.get(idx).copied().unwrap_or(GroupOp::Sum);
                            a.field = if a.op == GroupOp::Count { None } else { Some(a.field.clone().unwrap_or_default()) };
                        }
                        _ => {}
                    }
                }
            }
        }
        StageForm::Sort(s) => {
            if let Some(k) = s.get_mut(i) {
                match field {
                    "a" => k.field = v.to_string(),
                    "idx" => k.dir = if idx == 1 { -1 } else { 1 },
                    _ => {}
                }
            }
        }
        StageForm::Project(p) | StageForm::AddFields(p) => {
            if let Some(e) = p.get_mut(i) {
                match field {
                    "a" => e.field = v.to_string(),
                    "c" => e.value = Some(if e.mode == ProjectMode::Expr { value.to_string() } else { v.to_string() }),
                    "idx" => {
                        e.mode = m.get(idx).copied().unwrap_or(ProjectMode::Expr);
                        e.value = matches!(e.mode, ProjectMode::Rename | ProjectMode::Expr).then(|| e.value.clone().unwrap_or_default());
                    }
                    _ => {}
                }
            }
        }
        StageForm::Lookup(l) => {
            if field == "a" || field == "c" {
                let slot = match LOOKUP_KEYS.get(i) {
                    Some(&"from") => &mut l.from,
                    Some(&"localField") => &mut l.local_field,
                    Some(&"foreignField") => &mut l.foreign_field,
                    Some(&"as") => &mut l.as_,
                    _ => return false,
                };
                *slot = v.to_string();
            }
        }
        StageForm::Unwind(u) => match field {
            "check" => u.preserve = value == "true",
            "a" | "c" => u.path = v.to_string(),
            _ => {}
        },
        StageForm::Unset(f) => {
            if let (Some(x), "a") = (f.get_mut(i), field) {
                *x = v.to_string();
            }
        }
        _ => {}
    }
    *form != before
}

/// "+ field" / "+ calculation" / "+ sort field": `what` = `by` | `acc` | `sort` | `proj` | `unset`.
pub fn add(form: &mut StageForm, what: &str) -> bool {
    match (form, what) {
        (StageForm::Group(g), "by") => g.by.get_or_insert_with(Vec::new).push(String::new()),
        (StageForm::Group(g), "acc") => g.accumulators.push(Accumulator { name: name_for(GroupOp::Sum, ""), op: GroupOp::Sum, field: Some(String::new()) }),
        (StageForm::Sort(s), "sort") => s.push(SortKey { field: String::new(), dir: 1 }),
        (StageForm::Project(p), "proj") => p.push(ProjectEntry { field: String::new(), mode: ProjectMode::Include, value: None }),
        (StageForm::AddFields(p), "proj") => p.push(ProjectEntry { field: String::new(), mode: ProjectMode::Expr, value: Some(String::new()) }),
        (StageForm::Unset(f), "unset") => f.push(String::new()),
        _ => return false,
    }
    true
}

/// Removes row `i` (as listed by [`rows`]).
pub fn remove(form: &mut StageForm, i: usize) -> bool {
    match form {
        StageForm::Group(g) => {
            let nby = g.by.as_ref().map_or(0, Vec::len);
            match g.by.as_mut() {
                Some(by) if i < nby && by.len() > 1 => {
                    by.remove(i);
                }
                _ if i >= nby && i - nby < g.accumulators.len() => {
                    g.accumulators.remove(i - nby);
                }
                _ => return false,
            }
        }
        StageForm::Sort(s) if s.len() > 1 && i < s.len() => {
            s.remove(i);
        }
        StageForm::Project(p) | StageForm::AddFields(p) if i < p.len() => {
            p.remove(i);
        }
        StageForm::Unset(f) if f.len() > 1 && i < f.len() => {
            f.remove(i);
        }
        _ => return false,
    }
    true
}

/// A fresh form for a stage whose body has none yet is never built here: forms only exist for
/// bodies that parse ([`lumio_domain::stage_forms::parse_stage_form`]). Defaults used by tests.
#[cfg(test)]
pub fn empty_group() -> StageForm {
    StageForm::Group(lumio_domain::stage_forms::group::GroupModel { by: None, accumulators: Vec::new() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumio_domain::stage_forms::{build_stage_form, parse_stage_form};
    use serde_json::json;

    fn form(name: &str, body: serde_json::Value) -> StageForm {
        parse_stage_form(name, &body).unwrap()
    }

    // GroupForm.svelte: by fields, "all documents", calculations (count drops its field).
    #[test]
    fn group_form_edits() {
        let mut f = form("$group", json!({ "_id": "$city", "n": { "$sum": 1 } }));
        let (all, r) = rows(&f);
        assert!(!all);
        assert_eq!(r.iter().map(|r| (r.kind, r.a.as_str(), r.c.as_str(), r.idx)).collect::<Vec<_>>(), [("by", "city", "", 0), ("acc", "", "n", 0)]);
        assert!(add(&mut f, "acc"));
        assert_eq!(rows(&f).1[2].c, "sum_");
        assert!(edit(&mut f, 2, "a", "price"));
        assert!(edit(&mut f, 2, "c", "total"));
        assert_eq!(build_stage_form(&f), json!({ "_id": "$city", "n": { "$sum": 1 }, "total": { "$sum": "$price" } }));
        assert!(edit(&mut f, 2, "idx", "2"), "avg");
        assert_eq!(build_stage_form(&f)["total"], json!({ "$avg": "$price" }));
        assert!(edit(&mut f, 2, "idx", "0"), "count drops the field");
        assert_eq!(build_stage_form(&f)["total"], json!({ "$sum": 1 }));
        assert!(add(&mut f, "by"));
        assert!(edit(&mut f, 1, "a", "state"));
        assert_eq!(build_stage_form(&f)["_id"], json!({ "city": "$city", "state": "$state" }));
        assert!(remove(&mut f, 1));
        assert!(!remove(&mut f, 0), "the last group-by field stays");
        assert!(edit(&mut f, 0, "check", "true"));
        assert_eq!(build_stage_form(&f)["_id"], json!(null));
        assert!(edit(&mut f, 0, "check", "false"));
        // An empty group-by field does not build a parseable body (the builder keeps it as a draft).
        assert_eq!(parse_stage_form("$group", &build_stage_form(&f)), None);
        assert!(!edit(&mut empty_group(), 0, "a", "x"), "no rows: nothing to edit");
    }

    // SortForm.svelte
    #[test]
    fn sort_form_edits() {
        let mut f = form("$sort", json!({ "a": 1 }));
        assert!(add(&mut f, "sort"));
        assert!(edit(&mut f, 1, "a", "b"));
        assert!(edit(&mut f, 1, "idx", "1"));
        assert_eq!(build_stage_form(&f), json!({ "a": 1, "b": -1 }));
        assert_eq!(rows(&f).1[1].idx, 1);
        assert!(remove(&mut f, 0));
        assert!(!remove(&mut f, 0), "one sort field stays");
    }

    // ProjectForm.svelte: keep / drop / rename / compute; $set has rename / compute only.
    #[test]
    fn project_form_edits() {
        let mut f = form("$project", json!({ "a": 1 }));
        assert!(add(&mut f, "proj"));
        assert!(edit(&mut f, 1, "a", "b"));
        assert!(edit(&mut f, 1, "idx", "2"), "rename");
        assert!(edit(&mut f, 1, "c", "src"));
        assert_eq!(build_stage_form(&f), json!({ "a": 1, "b": "$src" }));
        assert!(edit(&mut f, 1, "idx", "3"), "compute");
        assert!(edit(&mut f, 1, "c", "{ \"$add\": [\"$x\", 1] }"));
        assert_eq!(build_stage_form(&f)["b"], json!({ "$add": ["$x", 1] }));
        let mut s = form("$set", json!({ "t": "$u" }));
        assert_eq!(rows(&s).1[0].idx, 0, "rename is the first $set mode");
        assert!(add(&mut s, "proj"));
        assert_eq!(rows(&s).1[1].idx, 1, "new $set fields compute");
        assert!(remove(&mut s, 0));
    }

    // SimpleForms.svelte: $lookup fields, $unwind path + keep empty, $unset list.
    #[test]
    fn lookup_unwind_unset_forms() {
        let mut l = form("$lookup", json!({ "from": "o", "localField": "a", "foreignField": "_id", "as": "x" }));
        assert_eq!(rows(&l).1.iter().map(|r| r.a.as_str()).collect::<Vec<_>>(), LOOKUP_KEYS);
        assert!(edit(&mut l, 0, "c", "users"));
        assert!(edit(&mut l, 3, "c", "user"));
        assert_eq!(build_stage_form(&l), json!({ "from": "users", "localField": "a", "foreignField": "_id", "as": "user" }));
        let mut u = form("$unwind", json!("$tags"));
        assert!(edit(&mut u, 0, "check", "true"));
        assert_eq!(build_stage_form(&u), json!({ "path": "$tags", "preserveNullAndEmptyArrays": true }));
        assert!(edit(&mut u, 0, "c", "items"));
        assert_eq!(rows(&u), (true, vec![row("kv", "path", "items", "", 0, false)]));
        let mut x = form("$unset", json!("a"));
        assert!(add(&mut x, "unset"));
        assert!(edit(&mut x, 1, "a", "b"));
        assert_eq!(build_stage_form(&x), json!(["a", "b"]));
        assert!(!add(&mut x, "acc"), "not an $unset row kind");
    }
}

//! Pipeline Builder stage forms: per-stage codecs between a stage body and an editable form model,
//! plus builder assistance. Port of `stageForms/`.
//!
//! Law of every codec: `parse` returns `None` for any body the form cannot represent EXACTLY, and
//! `build(parse(body)) == body` (key order included, see [`deep_equal_ordered`]). A `None` means
//! "show the JSON editor instead".
//!
//! File map: `count/limitSkip/sample/fieldRef/sort/unwind/lookup.ts` → `simple.rs`;
//! `catalog/nextSteps/templates/warnings.ts` → `assist.rs`.
//! NOT YET PORTED: the `$match` codec (`match.ts`) — it is built on `filterChips`/`chipText`,
//! which are ported on another branch; until merged, `$match` has no form (JSON editor).

pub mod assist;
pub mod deep_equal_ordered;
pub mod group;
pub mod project;
pub mod simple;

use serde_json::Value;

pub use assist::{expand_template, next_steps, stage_warnings, Stage, StageWarning, Step, TemplateId, STAGE_CATEGORIES};
pub use deep_equal_ordered::deep_equal_ordered;
pub use group::{Accumulator, GroupModel, GroupOp};
pub use project::{ProjectEntry, ProjectMode, ProjectModel};
pub use simple::{LookupModel, SortKey, SortModel, UnwindModel};

/// `"$a.b"` → `"a.b"`; `None` unless a plain field path (single leading `$`, non-empty).
pub fn field_path(v: &Value) -> Option<String> {
    let s = v.as_str()?;
    let rest = s.strip_prefix('$')?;
    (!rest.is_empty() && !rest.starts_with('$')).then(|| rest.to_string())
}

/// A parsed stage form.
#[derive(Debug, Clone, PartialEq)]
pub enum StageForm {
    Group(GroupModel),
    Sort(SortModel),
    /// `$project` (include/exclude allowed).
    Project(ProjectModel),
    /// `$addFields` / `$set`.
    AddFields(ProjectModel),
    /// `$limit` / `$skip`.
    LimitSkip(f64),
    Unwind(UnwindModel),
    Lookup(LookupModel),
    Count(String),
    Sample(f64),
    SortByCount(String),
    ReplaceRoot(String),
    Unset(Vec<String>),
}

/// Stage operators that have a form (`STAGE_CODECS` keys minus `$match`, see module doc).
pub const FORM_STAGES: &[&str] = &[
    "$group",
    "$sort",
    "$project",
    "$addFields",
    "$set",
    "$limit",
    "$skip",
    "$unwind",
    "$lookup",
    "$count",
    "$sample",
    "$sortByCount",
    "$replaceRoot",
    "$unset",
];

/// The form for stage `name` with `body`; `None` when the stage has no form or the body cannot be
/// represented exactly.
pub fn parse_stage_form(name: &str, body: &Value) -> Option<StageForm> {
    use simple::*;
    Some(match name {
        "$group" => StageForm::Group(group::parse_group(body)?),
        "$sort" => StageForm::Sort(parse_sort(body)?),
        "$project" => StageForm::Project(project::parse_project(body, true)?),
        "$addFields" | "$set" => StageForm::AddFields(project::parse_project(body, false)?),
        "$limit" | "$skip" => StageForm::LimitSkip(parse_limit_skip(body)?),
        "$unwind" => StageForm::Unwind(parse_unwind(body)?),
        "$lookup" => StageForm::Lookup(parse_lookup(body)?),
        "$count" => StageForm::Count(parse_count(body)?),
        "$sample" => StageForm::Sample(parse_sample(body)?),
        "$sortByCount" => StageForm::SortByCount(parse_sort_by_count(body)?),
        "$replaceRoot" => StageForm::ReplaceRoot(parse_replace_root(body)?),
        "$unset" => StageForm::Unset(parse_unset(body)?),
        _ => return None,
    })
}

/// The stage body for a form.
pub fn build_stage_form(f: &StageForm) -> Value {
    use simple::*;
    match f {
        StageForm::Group(m) => group::build_group(m),
        StageForm::Sort(m) => build_sort(m),
        StageForm::Project(m) | StageForm::AddFields(m) => project::build_project(m),
        StageForm::LimitSkip(n) => build_limit_skip(*n),
        StageForm::Unwind(m) => build_unwind(m),
        StageForm::Lookup(m) => build_lookup(m),
        StageForm::Count(m) => build_count(m),
        StageForm::Sample(n) => build_sample(*n),
        StageForm::SortByCount(p) => build_sort_by_count(p),
        StageForm::ReplaceRoot(p) => build_replace_root(p),
        StageForm::Unset(f) => build_unset(f),
    }
}

/// One-line English summary shown on a collapsed stage card (as in 0.6.0).
pub fn summarize_stage_form(f: &StageForm) -> String {
    use simple::*;
    match f {
        StageForm::Group(m) => group::summarize_group(m),
        StageForm::Sort(m) => summarize_sort(m),
        StageForm::Project(m) | StageForm::AddFields(m) => project::summarize_project(m),
        StageForm::LimitSkip(n) => summarize_limit_skip(*n),
        StageForm::Unwind(m) => summarize_unwind(m),
        StageForm::Lookup(m) => summarize_lookup(m),
        StageForm::Count(m) => summarize_count(m),
        StageForm::Sample(n) => summarize_sample(*n),
        StageForm::SortByCount(p) => summarize_sort_by_count(p),
        StageForm::ReplaceRoot(p) => summarize_replace_root(p),
        StageForm::Unset(f) => summarize_unset(f),
    }
}

#[cfg(test)]
mod tests;

//! Builder assistance: stage picker categories, "what next" suggestions, templates and warnings.
//! Ports of `catalog.ts`, `nextSteps.ts`, `templates.ts`, `warnings.ts`.

use serde_json::{json, Map, Value};

use crate::js_compat::{js_number_value, js_to_number};
use crate::pipeline_stages::StageEntry;

/// A stage without builder identity: operator name + body.
#[derive(Debug, Clone, PartialEq)]
pub struct Stage {
    pub name: String,
    pub body: Value,
}

fn st(name: &str, body: Value) -> Stage {
    Stage { name: name.into(), body }
}

/// The stage picker's grouping (key = i18n suffix), in the order people reach for them.
pub const STAGE_CATEGORIES: &[(&str, &[&str])] = &[
    ("filter", &["$match", "$sort", "$limit", "$skip", "$sample"]),
    ("reshape", &["$project", "$addFields", "$set", "$unset", "$replaceRoot", "$unwind"]),
    ("group", &["$group", "$sortByCount", "$count", "$bucket", "$facet"]),
    ("join", &["$lookup"]),
    ("output", &["$out", "$merge"]),
];

#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub label: String,
    pub stage: Stage,
}

fn group_step() -> Step {
    Step { label: "Group ($group)".into(), stage: st("$group", json!({ "_id": null, "count": { "$sum": 1 } })) }
}
fn limit10() -> Step {
    Step { label: "Limit 10".into(), stage: st("$limit", json!(10)) }
}

fn unwind_path(body: &Value) -> Option<String> {
    let p = match body {
        Value::String(s) => s.as_str(),
        Value::Object(o) => o.get("path")?.as_str()?,
        _ => return None,
    };
    (p.chars().count() > 1 && p.starts_with('$')).then(|| p[1..].to_string())
}

/// Suggested "what next" chips from the pipeline's last stage (`None` = empty pipeline).
pub fn next_steps(last: Option<(&str, &Value)>) -> Vec<Step> {
    let Some((name, body)) = last else {
        return vec![Step { label: "Filter ($match)".into(), stage: st("$match", json!({})) }, group_step()];
    };
    match name {
        "$match" => vec![group_step(), Step { label: "Sort".into(), stage: st("$sort", json!({ "_id": 1 })) }],
        "$group" => {
            let first = body.as_object().and_then(|o| o.keys().find(|k| *k != "_id")).map_or("_id", String::as_str);
            let mut sort = Map::new();
            sort.insert(first.to_string(), json!(-1));
            vec![Step { label: format!("Sort by {first} ↓"), stage: st("$sort", Value::Object(sort)) }, limit10()]
        }
        "$lookup" => match body.get("as").and_then(Value::as_str).filter(|a| !a.is_empty() && body.is_object()) {
            Some(as_) => vec![Step { label: format!("Unwind {as_}"), stage: st("$unwind", Value::from(format!("${as_}"))) }],
            None => vec![limit10()],
        },
        "$unwind" => match unwind_path(body) {
            None => vec![limit10()],
            Some(p) => vec![Step {
                label: format!("Group by {p}"),
                stage: st("$group", json!({ "_id": format!("${p}"), "count": { "$sum": 1 } })),
            }],
        },
        "$limit" | "$count" | "$out" | "$merge" => Vec::new(),
        _ => vec![limit10()],
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateId {
    CountBy,
    TopN,
    SumPerMonth,
    Join,
    Duplicates,
    Latest,
    Distinct,
    CountPerDay,
}

/// Expands a template (answers to its 1-2 questions, by name) into concrete stages. Missing
/// answers are empty strings; `n` is read with JS `Number()` (missing → NaN → `null`). `topN`'s
/// optional `by` is accepted but unused: ranking is always by the group count.
pub fn expand_template(id: TemplateId, args: &[(&str, &str)]) -> Vec<Stage> {
    let s = |k: &str| args.iter().find(|(n, _)| *n == k).map_or("", |(_, v)| *v).to_string();
    let n = || js_number_value(args.iter().find(|(k, _)| *k == "n").map_or(f64::NAN, |(_, v)| js_to_number(v)));
    let d = |k: &str| format!("${}", s(k));
    match id {
        TemplateId::CountBy => vec![
            st("$group", json!({ "_id": d("field"), "count": { "$sum": 1 } })),
            st("$sort", json!({ "count": -1 })),
        ],
        TemplateId::TopN => vec![
            st("$group", json!({ "_id": d("field"), "count": { "$sum": 1 } })),
            st("$sort", json!({ "count": -1 })),
            st("$limit", n()),
        ],
        TemplateId::SumPerMonth => vec![
            st(
                "$group",
                json!({ "_id": { "$dateToString": { "format": "%Y-%m", "date": d("dateField") } }, "total": { "$sum": d("valueField") } }),
            ),
            st("$sort", json!({ "_id": 1 })),
        ],
        TemplateId::Join => vec![
            st("$lookup", json!({ "from": s("from"), "localField": s("localField"), "foreignField": s("foreignField"), "as": s("as") })),
            st("$unwind", json!({ "path": d("as"), "preserveNullAndEmptyArrays": true })),
        ],
        TemplateId::Duplicates => vec![
            st("$group", json!({ "_id": d("field"), "count": { "$sum": 1 }, "ids": { "$push": "$_id" } })),
            st("$match", json!({ "count": { "$gt": 1 } })),
            st("$sort", json!({ "count": -1 })),
        ],
        TemplateId::Latest => {
            let mut sort = Map::new();
            sort.insert(s("dateField"), json!(-1));
            vec![st("$sort", Value::Object(sort)), st("$limit", n())]
        }
        TemplateId::Distinct => vec![st("$group", json!({ "_id": d("field") })), st("$sort", json!({ "_id": 1 }))],
        TemplateId::CountPerDay => vec![
            st(
                "$group",
                json!({ "_id": { "$dateToString": { "format": "%Y-%m-%d", "date": d("dateField") } }, "count": { "$sum": 1 } }),
            ),
            st("$sort", json!({ "_id": 1 })),
        ],
    }
}

const RESHAPE: &[&str] = &["$group", "$project", "$unwind", "$addFields", "$set", "$lookup"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageWarning {
    /// Index into the given stage list.
    pub index: usize,
    /// i18n key suffix: `sort_after_limit`, `match_after_reshape`, `lookup_unindexed`,
    /// `writes_disable_preview`.
    pub key: &'static str,
}

/// Non-blocking warnings; disabled stages are ignored. `indexed_fields(coll)` = the fields with an
/// index in that collection, `None` when unknown.
pub fn stage_warnings(stages: &[StageEntry], indexed_fields: &dyn Fn(&str) -> Option<Vec<String>>) -> Vec<StageWarning> {
    let mut out = Vec::new();
    let (mut reshaped, mut limited) = (false, false);
    for (index, s) in stages.iter().enumerate() {
        if !s.enabled {
            continue;
        }
        let n = s.name.as_str();
        // A $sort after a $limit only orders the survivors of the cut — rarely what's meant.
        if n == "$sort" && limited {
            out.push(StageWarning { index, key: "sort_after_limit" });
        }
        if n == "$limit" {
            limited = true;
        }
        if matches!(n, "$group" | "$sortByCount" | "$count") {
            limited = false;
        }
        if n == "$match" && reshaped {
            out.push(StageWarning { index, key: "match_after_reshape" });
        }
        if n == "$lookup" {
            if let Some(o) = s.body.as_object() {
                if let (Some(from), Some(ff)) = (o.get("from").and_then(Value::as_str), o.get("foreignField").and_then(Value::as_str)) {
                    if ff != "_id" && indexed_fields(from).is_some_and(|idx| !idx.iter().any(|f| f == ff)) {
                        out.push(StageWarning { index, key: "lookup_unindexed" });
                    }
                }
            }
        }
        if n == "$out" || n == "$merge" {
            out.push(StageWarning { index, key: "writes_disable_preview" });
        }
        if RESHAPE.contains(&n) {
            reshaped = true;
        }
    }
    out
}

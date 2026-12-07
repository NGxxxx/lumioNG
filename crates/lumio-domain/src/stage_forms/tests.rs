//! Ports of `codecs.test.ts`, `more.test.ts` and `assist.test.ts`.
use serde_json::{json, Value};

use super::*;
use crate::mongo_ops::PIPELINE_STAGES;
use crate::pipeline_stages::{default_stage_body, pipeline_to_json, StageEntry};

fn round_trip(name: &str, body: Value) -> StageForm {
    let m = parse_stage_form(name, &body).unwrap_or_else(|| panic!("{name} should parse {body}"));
    assert!(deep_equal_ordered(&build_stage_form(&m), &body), "{name}: {body}");
    m
}
fn rejects(name: &str, body: Value) {
    assert_eq!(parse_stage_form(name, &body), None, "{name} should reject {body}");
}
fn summary(name: &str, body: Value) -> String {
    summarize_stage_form(&parse_stage_form(name, &body).unwrap())
}
fn acc(name: &str, op: GroupOp, field: Option<&str>) -> Accumulator {
    Accumulator { name: name.into(), op, field: field.map(Into::into) }
}
fn pe(field: &str, mode: ProjectMode, value: Option<&str>) -> ProjectEntry {
    ProjectEntry { field: field.into(), mode, value: value.map(Into::into) }
}

// ---- codecs.test.ts ----

#[test]
fn group_round_trips_all_shapes() {
    assert_eq!(
        round_trip("$group", json!({"_id": null, "n": {"$sum": 1}})),
        StageForm::Group(GroupModel { by: None, accumulators: vec![acc("n", GroupOp::Count, None)] })
    );
    assert_eq!(
        round_trip("$group", json!({"_id": "$customer.tier", "count": {"$sum": 1}, "total": {"$sum": "$total"}})),
        StageForm::Group(GroupModel {
            by: Some(vec!["customer.tier".into()]),
            accumulators: vec![acc("count", GroupOp::Count, None), acc("total", GroupOp::Sum, Some("total"))],
        })
    );
    round_trip("$group", json!({"_id": {"a": "$a", "tier": "$customer.tier"}, "x": {"$avg": "$x"}}));
    for op in ["$avg", "$min", "$max", "$first", "$last", "$push", "$addToSet"] {
        round_trip("$group", json!({"_id": "$k", "v": {op: "$f"}}));
    }
    round_trip("$group", json!({"_id": null}));
}

#[test]
fn group_rejects_what_it_cannot_represent() {
    for b in [
        json!({"_id": "$k", "v": {"$sum": {"$multiply": ["$a", "$b"]}}}),
        json!({"_id": "$k", "v": {"$sum": 2}}),
        json!({"_id": "$k", "v": {"$count": {}}}),
        json!({"_id": "$k", "v": {"$stdDevPop": "$a"}}),
        json!({"_id": "$k", "v": {"$sum": "$a", "$max": "$a"}}),
        json!({"_id": "$k", "v": 1}),
        json!({"_id": {"a": "$b"}}),
        json!({"_id": {"a": "$a"}}),
        json!({"_id": {"a": "$a", "b": {"$year": "$d"}}}),
        json!({"_id": "$$ROOT"}),
        json!({"_id": "x"}),
        json!({"n": {"$sum": 1}, "_id": null}),
        json!({"n": {"$sum": 1}}),
        json!("x"),
    ] {
        rejects("$group", b);
    }
}

#[test]
fn group_summaries() {
    assert_eq!(
        summary("$group", json!({"_id": "$customer.tier", "count": {"$sum": 1}, "t": {"$sum": "$total"}})),
        "by customer.tier · count, sum(total)"
    );
    assert_eq!(summary("$group", json!({"_id": null, "c": {"$sum": 1}})), "all documents · count");
    assert_eq!(summary("$group", json!({"_id": {"a": "$a", "b": "$b"}, "m": {"$max": "$x"}})), "by a, b · max(x)");
}

#[test]
fn sort_round_trips_and_summarizes() {
    let m = round_trip("$sort", json!({"total": -1, "name": 1}));
    assert_eq!(
        m,
        StageForm::Sort(vec![SortKey { field: "total".into(), dir: -1 }, SortKey { field: "name".into(), dir: 1 }])
    );
    assert_eq!(summarize_stage_form(&m), "total ↓, name ↑");
}

#[test]
fn sort_rejects() {
    for b in [json!({"score": {"$meta": "textScore"}}), json!({"a": 2}), json!({"a": true}), json!({}), json!([1])] {
        rejects("$sort", b);
    }
}

#[test]
fn project_modes_round_trip_with_key_order() {
    let body = json!({"a": 1, "b": 1, "c": 0, "x": "$y", "z": {"$add": ["$p", 1]}, "lit": "hi", "t": true});
    let m = round_trip("$project", body);
    assert_eq!(
        m,
        StageForm::Project(vec![
            pe("a", ProjectMode::Include, None),
            pe("b", ProjectMode::Include, None),
            pe("c", ProjectMode::Exclude, None),
            pe("x", ProjectMode::Rename, Some("y")),
            pe("z", ProjectMode::Expr, Some(r#"{"$add":["$p",1]}"#)),
            pe("lit", ProjectMode::Expr, Some(r#""hi""#)),
            pe("t", ProjectMode::Expr, Some("true")),
        ])
    );
    assert_eq!(summarize_stage_form(&m), "keep a, b · drop c · rename y→x · compute z, lit, t");
}

#[test]
fn project_summary_only_lists_present_parts() {
    assert_eq!(summary("$project", json!({"a": 1})), "keep a");
    assert_eq!(summary("$project", json!({"n": "$m"})), "rename m→n");
}

#[test]
fn add_fields_and_set_have_no_include_exclude() {
    for n in ["$addFields", "$set"] {
        assert_eq!(
            round_trip(n, json!({"a": 1, "b": 0, "c": "$d"})),
            StageForm::AddFields(vec![
                pe("a", ProjectMode::Expr, Some("1")),
                pe("b", ProjectMode::Expr, Some("0")),
                pe("c", ProjectMode::Rename, Some("d")),
            ])
        );
    }
}

#[test]
fn project_rejects_nested_objects_empties_bad() {
    rejects("$project", json!({"a": {"b": 1}}));
    rejects("$project", json!({"a": {}}));
    rejects("$addFields", json!({"a": {"b": "$c"}}));
    rejects("$project", json!({}));
    rejects("$project", json!([1]));
}

#[test]
fn an_operator_object_with_a_nested_plain_object_inside_is_fine() {
    round_trip("$addFields", json!({"a": {"$cond": [{"$gt": ["$x", 1]}, {"k": 1}, null]}}));
}

#[test]
fn limit_skip_count_round_trip() {
    assert_eq!(round_trip("$limit", json!(10)), StageForm::LimitSkip(10.0));
    assert_eq!(round_trip("$skip", json!(0)), StageForm::LimitSkip(0.0));
    assert_eq!(summarize_stage_form(&StageForm::LimitSkip(10.0)), "10");
    assert_eq!(summarize_stage_form(&StageForm::LimitSkip(20.0)), "20");
    assert_eq!(round_trip("$count", json!("n")), StageForm::Count("n".into()));
    assert_eq!(summarize_stage_form(&StageForm::Count("n".into())), "as n");
}

#[test]
fn limit_skip_count_reject() {
    // JS also rejected NaN, which JSON cannot hold.
    for v in [json!(-1), json!(1.5), json!("10"), Value::Null, json!({"$numberLong": "1"})] {
        rejects("$limit", v.clone());
        rejects("$skip", v);
    }
    rejects("$count", json!(""));
    rejects("$count", json!(3));
}

#[test]
fn unwind_string_form() {
    let m = round_trip("$unwind", json!("$items"));
    assert_eq!(m, StageForm::Unwind(UnwindModel { path: "items".into(), preserve: false }));
    assert_eq!(summarize_stage_form(&m), "items");
}

#[test]
fn unwind_object_form_with_preserve() {
    let m = round_trip("$unwind", json!({"path": "$items", "preserveNullAndEmptyArrays": true}));
    assert_eq!(m, StageForm::Unwind(UnwindModel { path: "items".into(), preserve: true }));
    assert_eq!(summarize_stage_form(&m), "items (keep empty)");
}

#[test]
fn unwind_build_of_preserve_false_is_the_string_form() {
    assert_eq!(build_stage_form(&StageForm::Unwind(UnwindModel { path: "a".into(), preserve: false })), json!("$a"));
}

#[test]
fn unwind_rejects() {
    for b in [
        json!({"path": "$a", "includeArrayIndex": "i"}),
        json!({"path": "$a", "preserveNullAndEmptyArrays": true, "includeArrayIndex": "i"}),
        json!({"path": "$a", "preserveNullAndEmptyArrays": false}),
        json!({"path": "$a"}),
        json!({"preserveNullAndEmptyArrays": true, "path": "$a"}),
        json!("items"),
        json!("$"),
    ] {
        rejects("$unwind", b);
    }
}

fn lookup_body() -> Value {
    json!({"from": "customers", "localField": "customerId", "foreignField": "_id", "as": "customer"})
}

#[test]
fn lookup_round_trips_and_summarizes() {
    let m = round_trip("$lookup", lookup_body());
    assert_eq!(summarize_stage_form(&m), "customerId → customers._id as customer");
}

#[test]
fn lookup_rejects_pipeline_let_extra_order_non_strings() {
    let mut with_pipeline = lookup_body();
    with_pipeline["pipeline"] = json!([]);
    let mut from_num = lookup_body();
    from_num["from"] = json!(3);
    for b in [
        json!({"from": "c", "let": {}, "pipeline": [], "as": "x"}),
        with_pipeline,
        json!({"as": "customer", "from": "customers", "localField": "a", "foreignField": "b"}),
        from_num,
        json!({"from": "c", "as": "x"}),
    ] {
        rejects("$lookup", b);
    }
}

// ---- more.test.ts ----

#[test]
fn sample_form() {
    assert_eq!(round_trip("$sample", json!({"size": 25})), StageForm::Sample(25.0));
    rejects("$sample", json!({"size": 0}));
    rejects("$sample", json!({"size": 2.5}));
    rejects("$sample", json!({"size": 3, "extra": 1}));
    assert_eq!(summarize_stage_form(&StageForm::Sample(25.0)), "25 random");
}

#[test]
fn sort_by_count_form() {
    assert_eq!(round_trip("$sortByCount", json!("$status")), StageForm::SortByCount("status".into()));
    rejects("$sortByCount", json!({"$toLower": "$s"}));
    rejects("$sortByCount", json!("status"));
}

#[test]
fn replace_root_form() {
    assert_eq!(round_trip("$replaceRoot", json!({"newRoot": "$customer"})), StageForm::ReplaceRoot("customer".into()));
    rejects("$replaceRoot", json!({"newRoot": {"$mergeObjects": ["$a", "$b"]}}));
    rejects("$replaceRoot", json!({"newRoot": "$a", "x": 1}));
}

#[test]
fn unset_form() {
    assert_eq!(round_trip("$unset", json!("secret")), StageForm::Unset(vec!["secret".into()]));
    assert_eq!(round_trip("$unset", json!(["a", "b.c"])), StageForm::Unset(vec!["a".into(), "b.c".into()]));
    rejects("$unset", json!(["only"]));
    rejects("$unset", json!(["a", 1]));
    rejects("$unset", json!(""));
}

#[test]
fn every_new_stages_default_body_opens_in_its_form() {
    for name in ["$sample", "$sortByCount", "$replaceRoot", "$unset"] {
        assert!(parse_stage_form(name, &default_stage_body(name)).is_some(), "{name}");
    }
}

#[test]
fn catalog_files_every_pipeline_stage_under_exactly_one_category() {
    let mut listed: Vec<&str> = STAGE_CATEGORIES.iter().flat_map(|(_, s)| s.iter().copied()).collect();
    let n = listed.len();
    listed.sort();
    listed.dedup();
    assert_eq!(listed.len(), n);
    let mut all: Vec<&str> = PIPELINE_STAGES.iter().map(|s| s.label).collect();
    all.sort();
    assert_eq!(listed, all);
}

fn sv(name: &str, body: Value) -> Stage {
    Stage { name: name.into(), body }
}

#[test]
fn template_latest_n_by_date() {
    assert_eq!(
        expand_template(TemplateId::Latest, &[("dateField", "createdAt"), ("n", "5")]),
        [sv("$sort", json!({"createdAt": -1})), sv("$limit", json!(5))]
    );
}

#[test]
fn template_distinct_values() {
    assert_eq!(
        expand_template(TemplateId::Distinct, &[("field", "status")]),
        [sv("$group", json!({"_id": "$status"})), sv("$sort", json!({"_id": 1}))]
    );
}

#[test]
fn template_count_per_day() {
    let g = &expand_template(TemplateId::CountPerDay, &[("dateField", "at")])[0];
    assert_eq!(g.body, json!({"_id": {"$dateToString": {"format": "%Y-%m-%d", "date": "$at"}}, "count": {"$sum": 1}}));
}

fn entry(name: &str, body: Value, enabled: bool) -> StageEntry {
    StageEntry { id: String::new(), name: name.into(), body, enabled }
}
fn warn_keys(names: &[&str]) -> Vec<StageWarning> {
    let stages: Vec<_> = names.iter().map(|n| entry(n, json!({}), true)).collect();
    stage_warnings(&stages, &|_| None)
}

#[test]
fn flags_a_sort_that_follows_a_limit() {
    assert_eq!(warn_keys(&["$limit", "$sort"]), [StageWarning { index: 1, key: "sort_after_limit" }]);
}

#[test]
fn sort_after_limit_is_cleared_by_a_grouping_stage() {
    assert!(!warn_keys(&["$limit", "$group", "$sort"]).iter().any(|w| w.key == "sort_after_limit"));
    assert!(warn_keys(&["$sort", "$limit"]).is_empty());
}

#[test]
fn pipeline_to_json_keeps_enabled_stages_only_pretty() {
    let text = pipeline_to_json(&[
        entry("$match", json!({"a": 1}), true),
        entry("$limit", json!(5), false),
        entry("$sort", json!({"a": -1}), true),
    ]);
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), json!([{"$match": {"a": 1}}, {"$sort": {"a": -1}}]));
    assert!(text.contains("\n  "));
}

// ---- assist.test.ts ----

fn group_step() -> Step {
    Step { label: "Group ($group)".into(), stage: sv("$group", json!({"_id": null, "count": {"$sum": 1}})) }
}
fn limit_step() -> Step {
    Step { label: "Limit 10".into(), stage: sv("$limit", json!(10)) }
}
fn step(label: &str, name: &str, body: Value) -> Step {
    Step { label: label.into(), stage: sv(name, body) }
}
fn after(name: &str, body: Value) -> Vec<Step> {
    next_steps(Some((name, &body)))
}

#[test]
fn next_steps_empty() {
    assert_eq!(next_steps(None), [step("Filter ($match)", "$match", json!({})), group_step()]);
}

#[test]
fn next_steps_after_match() {
    assert_eq!(after("$match", json!({})), [group_step(), step("Sort", "$sort", json!({"_id": 1}))]);
}

#[test]
fn next_steps_after_group() {
    assert_eq!(
        after("$group", json!({"_id": "$a", "total": {"$sum": "$t"}, "n": {"$sum": 1}})),
        [step("Sort by total ↓", "$sort", json!({"total": -1})), limit_step()]
    );
    assert_eq!(after("$group", json!({"_id": "$a"}))[0], step("Sort by _id ↓", "$sort", json!({"_id": -1})));
}

#[test]
fn next_steps_after_lookup_and_unwind() {
    assert_eq!(
        after("$lookup", json!({"from": "c", "localField": "a", "foreignField": "b", "as": "cust"})),
        [step("Unwind cust", "$unwind", json!("$cust"))]
    );
    let g = step("Group by items", "$group", json!({"_id": "$items", "count": {"$sum": 1}}));
    assert_eq!(after("$unwind", json!("$items")), std::slice::from_ref(&g));
    assert_eq!(after("$unwind", json!({"path": "$items", "preserveNullAndEmptyArrays": true})), [g]);
}

#[test]
fn next_steps_sort_others_terminal() {
    assert_eq!(after("$sort", json!({"a": 1})), [limit_step()]);
    assert_eq!(after("$project", json!({"a": 1})), [limit_step()]);
    for n in ["$limit", "$count", "$out", "$merge"] {
        assert!(after(n, json!(1)).is_empty());
    }
}

#[test]
fn template_count_by() {
    assert_eq!(
        expand_template(TemplateId::CountBy, &[("field", "status")]),
        [sv("$group", json!({"_id": "$status", "count": {"$sum": 1}})), sv("$sort", json!({"count": -1}))]
    );
}

#[test]
fn template_top_n() {
    assert_eq!(
        expand_template(TemplateId::TopN, &[("field", "status"), ("n", "5")]),
        [
            sv("$group", json!({"_id": "$status", "count": {"$sum": 1}})),
            sv("$sort", json!({"count": -1})),
            sv("$limit", json!(5))
        ]
    );
}

#[test]
fn template_sum_per_month() {
    assert_eq!(
        expand_template(TemplateId::SumPerMonth, &[("dateField", "at"), ("valueField", "amt")]),
        [
            sv("$group", json!({"_id": {"$dateToString": {"format": "%Y-%m", "date": "$at"}}, "total": {"$sum": "$amt"}})),
            sv("$sort", json!({"_id": 1}))
        ]
    );
}

#[test]
fn template_join() {
    assert_eq!(
        expand_template(TemplateId::Join, &[("from", "c"), ("localField", "cid"), ("foreignField", "_id"), ("as", "cust")]),
        [
            sv("$lookup", json!({"from": "c", "localField": "cid", "foreignField": "_id", "as": "cust"})),
            sv("$unwind", json!({"path": "$cust", "preserveNullAndEmptyArrays": true}))
        ]
    );
}

#[test]
fn template_duplicates() {
    assert_eq!(
        expand_template(TemplateId::Duplicates, &[("field", "email")]),
        [
            sv("$group", json!({"_id": "$email", "count": {"$sum": 1}, "ids": {"$push": "$_id"}})),
            sv("$match", json!({"count": {"$gt": 1}})),
            sv("$sort", json!({"count": -1}))
        ]
    );
}

fn w(stages: &[StageEntry], idx: &dyn Fn(&str) -> Option<Vec<String>>) -> Vec<StageWarning> {
    stage_warnings(stages, idx)
}
fn none(_: &str) -> Option<Vec<String>> {
    None
}

#[test]
fn warns_match_after_reshape() {
    for r in ["$group", "$project", "$unwind", "$addFields", "$set", "$lookup"] {
        let out = w(&[entry(r, json!({}), true), entry("$match", json!({}), true)], &none);
        assert!(out.contains(&StageWarning { index: 1, key: "match_after_reshape" }), "{r}");
    }
    assert!(w(&[entry("$match", json!({}), true), entry("$sort", json!({}), true)], &none).is_empty());
}

#[test]
fn warnings_skip_disabled_stages() {
    assert!(w(&[entry("$group", json!({}), false), entry("$match", json!({}), true)], &none).is_empty());
    assert!(w(&[entry("$group", json!({}), true), entry("$match", json!({}), false)], &none).is_empty());
}

#[test]
fn warns_lookup_unindexed() {
    let lk = |f: &str| entry("$lookup", json!({"from": "c", "localField": "a", "foreignField": f, "as": "x"}), true);
    let idx = |c: &str| (c == "c").then(|| vec!["email".to_string()]);
    assert_eq!(w(&[lk("name")], &idx), [StageWarning { index: 0, key: "lookup_unindexed" }]);
    assert!(w(&[lk("email")], &idx).is_empty());
    assert!(w(&[lk("_id")], &|_| Some(Vec::new())).is_empty());
    assert!(w(&[lk("name")], &none).is_empty());
}

#[test]
fn warns_writes_disable_preview() {
    assert_eq!(
        w(&[entry("$match", json!({}), true), entry("$out", json!("t"), true)], &none),
        [StageWarning { index: 1, key: "writes_disable_preview" }]
    );
    assert_eq!(w(&[entry("$merge", json!({}), true)], &none), [StageWarning { index: 0, key: "writes_disable_preview" }]);
    assert!(w(&[entry("$out", json!("t"), false)], &none).is_empty());
}

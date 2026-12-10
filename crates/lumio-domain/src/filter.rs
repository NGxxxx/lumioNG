//! Validate a user filter and splice single-field conditions into it. Port of `filter.ts`.
use serde_json::{json, Value};

use crate::js::{trim, trim_end, stringify};
use crate::mongosh_literal::parse_mongosh_value;

/// What a bare `ISODate()` in a typed filter resolves to: the system clock, as in 0.6.0.
fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Condition kinds `add_condition` can merge into a filter. `Empty` = null, "" or [] ("is empty").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterOp {
    Eq,
    Ne,
    Exists,
    NotExists,
    Empty,
}

pub const ERR_INVALID_JSON: &str = "err_filter_invalid_json";
pub const ERR_NOT_OBJECT: &str = "err_filter_not_object";

/// Validate the syntax of a filter (strict JSON / Extended JSON, or a mongosh literal object).
/// Empty input normalizes to `"{}"`. `Ok` holds the JSON text, `Err` a message key.
/// Strict JSON is kept verbatim (big integers, `1.0`, key order); mongosh syntax is normalized.
pub fn parse_filter(text: &str) -> Result<String, &'static str> {
    let trimmed = trim(text);
    if trimmed.is_empty() {
        return Ok("{}".into());
    }
    let (parsed, json) = match serde_json::from_str::<Value>(trimmed) {
        Ok(v) => (v, trimmed.to_string()),
        Err(_) => {
            let r = parse_mongosh_value(trimmed, 0, now_ms()).ok_or(ERR_INVALID_JSON)?;
            if !trim(&trimmed[r.end..]).is_empty() {
                return Err(ERR_INVALID_JSON);
            }
            let json = stringify(&r.value);
            (r.value, json)
        }
    };
    if !parsed.is_object() {
        return Err(ERR_NOT_OBJECT);
    }
    Ok(json)
}

/// Merge a single-field condition into the filter text by splicing it into the user's own text
/// (big integers, `1.0`, key order and duplicates survive); wraps in `$and` when the path or
/// `$or`/`$and` is already used. `value` is used by `Eq`/`Ne` (`None` = null).
pub fn add_condition(filter_text: &str, path: &str, op: FilterOp, value: Option<&Value>) -> Result<String, &'static str> {
    let json = parse_filter(filter_text)?;
    let current: Value = serde_json::from_str(&json).map_err(|_| ERR_INVALID_JSON)?;
    let current = current.as_object().ok_or(ERR_NOT_OBJECT)?;
    let value = value.cloned().unwrap_or(Value::Null);
    let cond = match op {
        FilterOp::Eq => value,
        FilterOp::Ne => json!({ "$ne": value }),
        FilterOp::Empty => json!({ "$in": [null, "", []] }),
        FilterOp::Exists => json!({ "$exists": true }),
        FilterOp::NotExists => json!({ "$exists": false }),
    };
    let member = format!("{}: {}", stringify(&Value::String(path.into())), stringify(&cond));
    if current.is_empty() {
        return Ok(format!("{{{member}}}"));
    }
    if current.contains_key(path) || current.contains_key("$or") || current.contains_key("$and") {
        return Ok(format!("{{\"$and\": [{json}, {{{member}}}]}}"));
    }
    // parse_filter guarantees a non-empty object, so the last "}" closes it.
    let close = json.rfind('}').unwrap_or(json.len());
    let head = trim_end(&json[..close]);
    Ok(format!("{head}, {member}{}", &json[head.len()..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(r: Result<String, &'static str>) -> Value {
        serde_json::from_str(&r.unwrap()).unwrap()
    }

    #[test]
    fn empty_and_whitespace_to_empty_object() {
        assert_eq!(parse_filter(""), Ok("{}".into()));
        assert_eq!(parse_filter("   "), Ok("{}".into()));
    }

    #[test]
    fn valid_object_keeps_trimmed_text() {
        assert_eq!(parse_filter("  {\"a\":1} "), Ok("{\"a\":1}".into()));
    }

    #[test]
    fn rejects_invalid_array_scalar_null() {
        assert!(parse_filter("{a:1").is_err());
        assert!(parse_filter("[1,2]").is_err());
        assert!(parse_filter("5").is_err());
        assert!(parse_filter("\"x\"").is_err());
        assert!(parse_filter("null").is_err());
    }

    #[test]
    fn add_to_empty_filter() {
        assert_eq!(
            parse(add_condition("", "status", FilterOp::Eq, Some(&json!("shipped")))),
            json!({ "status": "shipped" })
        );
        assert_eq!(parse(add_condition("{}", "a", FilterOp::Eq, Some(&json!(1)))), json!({ "a": 1 }));
    }

    #[test]
    fn new_path_spliced_before_final_brace() {
        assert_eq!(add_condition("{\"a\":1}", "b", FilterOp::Eq, Some(&json!(2))).unwrap(), "{\"a\":1, \"b\": 2}");
        assert_eq!(
            add_condition("{\n  \"a\": 1\n}", "b", FilterOp::Eq, Some(&json!(2))).unwrap(),
            "{\n  \"a\": 1, \"b\": 2\n}"
        );
    }

    #[test]
    fn same_path_wraps_in_and() {
        let r = add_condition("{\"status\":\"pending\"}", "status", FilterOp::Eq, Some(&json!("shipped")));
        assert!(r.clone().unwrap().contains("{\"status\":\"pending\"}"));
        assert_eq!(parse(r), json!({ "$and": [{ "status": "pending" }, { "status": "shipped" }] }));
    }

    #[test]
    fn top_level_or_wraps_in_and() {
        assert_eq!(
            parse(add_condition("{\"$or\":[{\"a\":1},{\"b\":2}]}", "c", FilterOp::Eq, Some(&json!(3)))),
            json!({ "$and": [{ "$or": [{ "a": 1 }, { "b": 2 }] }, { "c": 3 }] })
        );
    }

    #[test]
    fn existing_and_is_wrapped() {
        let r = add_condition("{\"$and\":[{\"a\":1}]}", "b", FilterOp::Eq, Some(&json!(2)));
        assert!(r.clone().unwrap().contains("{\"$and\":[{\"a\":1}]}"));
        assert_eq!(parse(r), json!({ "$and": [{ "$and": [{ "a": 1 }] }, { "b": 2 }] }));
    }

    #[test]
    fn ne_exists_not_exists_empty() {
        assert_eq!(parse(add_condition("", "a", FilterOp::Ne, Some(&json!("x")))), json!({ "a": { "$ne": "x" } }));
        assert_eq!(parse(add_condition("", "a", FilterOp::Exists, None)), json!({ "a": { "$exists": true } }));
        assert_eq!(parse(add_condition("", "a", FilterOp::NotExists, None)), json!({ "a": { "$exists": false } }));
        assert_eq!(
            parse(add_condition("{\"b\": 1}", "a", FilterOp::Empty, None)),
            json!({ "b": 1, "a": { "$in": [null, "", []] } })
        );
    }

    #[test]
    fn extjson_value_preserved() {
        let oid = json!({ "$oid": "652f0a1b2c3d4e5f60718293" });
        assert_eq!(parse(add_condition("", "_id", FilterOp::Eq, Some(&oid))), json!({ "_id": oid }));
    }

    #[test]
    fn invalid_and_not_object_errors() {
        assert_eq!(add_condition("{a:", "x", FilterOp::Eq, Some(&json!(1))), Err(ERR_INVALID_JSON));
        assert_eq!(add_condition("[1]", "x", FilterOp::Eq, Some(&json!(1))), Err(ERR_NOT_OBJECT));
    }

    #[test]
    fn big_integers_and_one_point_zero_survive() {
        let one = json!(1);
        assert!(add_condition("{\"n\": 9007199254740993}", "b", FilterOp::Eq, Some(&one))
            .unwrap()
            .contains("\"n\": 9007199254740993"));
        assert!(add_condition("{\"a\": 1.0}", "b", FilterOp::Eq, Some(&one)).unwrap().contains("\"a\": 1.0"));
        assert!(add_condition("{\"a\": 1.0}", "a", FilterOp::Eq, Some(&json!(2))).unwrap().contains("{\"a\": 1.0}"));
    }

    #[test]
    fn duplicate_keys_and_order_survive() {
        assert_eq!(
            add_condition("{\"z\":1,\"z\":2,\"a\":3}", "b", FilterOp::Eq, Some(&json!(1))).unwrap(),
            "{\"z\":1,\"z\":2,\"a\":3, \"b\": 1}"
        );
    }

    #[test]
    fn mongosh_syntax_normalized() {
        assert_eq!(parse_filter("{age: {$gt: 30}, name: 'Ann'}"), Ok("{\"age\":{\"$gt\":30},\"name\":\"Ann\"}".into()));
    }

    #[test]
    fn mongosh_constructors_to_extjson() {
        assert_eq!(
            parse_filter("{_id: ObjectId(\"507f1f77bcf86cd799439011\")}"),
            Ok("{\"_id\":{\"$oid\":\"507f1f77bcf86cd799439011\"}}".into())
        );
        assert_eq!(
            parse_filter("{n: NumberLong(\"9007199254740993\")}"),
            Ok("{\"n\":{\"$numberLong\":\"9007199254740993\"}}".into())
        );
    }

    #[test]
    fn strict_json_kept_verbatim() {
        assert_eq!(parse_filter("{\"n\": 9007199254740993, \"a\": 1.0}"), Ok("{\"n\": 9007199254740993, \"a\": 1.0}".into()));
    }

    #[test]
    fn mongosh_rejects_non_objects_and_outside_subset() {
        assert_eq!(parse_filter("[1, 2]"), Err(ERR_NOT_OBJECT));
        assert_eq!(parse_filter("{a: someVariable}"), Err(ERR_INVALID_JSON));
        assert_eq!(parse_filter("{a: 1} trailing"), Err(ERR_INVALID_JSON));
    }

    #[test]
    fn add_condition_on_mongosh_filter() {
        assert_eq!(
            add_condition("{age: {$gt: 30}}", "name", FilterOp::Eq, Some(&json!("Ann"))),
            Ok("{\"age\":{\"$gt\":30}, \"name\": \"Ann\"}".into())
        );
    }

    // collectionView.test.ts: the cell menu's filters go through `filterBy` → `addCondition` on the
    // applied filter.
    #[test]
    fn cell_menu_exclude_this_value_on_a_dotted_path() {
        assert_eq!(parse(add_condition("{}", "address.city", FilterOp::Ne, Some(&json!("Hanoi")))), json!({ "address.city": { "$ne": "Hanoi" } }));
    }

    #[test]
    fn cell_menu_field_exists() {
        assert_eq!(parse(add_condition("", "total", FilterOp::Exists, None)), json!({ "total": { "$exists": true } }));
    }

    #[test]
    fn cell_menu_is_empty_keeps_a_filter_that_is_not_chip_shaped() {
        assert_eq!(
            parse(add_condition(r#"{"$or": [{"a": 1}, {"b": 2}]}"#, "total", FilterOp::Empty, None)),
            json!({ "$and": [{ "$or": [{ "a": 1 }, { "b": 2 }] }, { "total": { "$in": [null, "", []] } }] })
        );
    }

    #[test]
    fn cell_menu_filter_by_a_missing_value_is_null() {
        assert_eq!(parse(add_condition("", "x", FilterOp::Eq, None)), json!({ "x": null }));
    }
}

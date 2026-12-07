//! Suggests a compound index for a COLLSCAN via the Equality-Sort-Range (ESR) rule; deliberately
//! conservative: `None` on `$or`/`$nor`/`$and` or an empty query. Port of `indexAdvisor.ts`.

use serde_json::{Map, Value};

use crate::mongosh::create_index_cmd;

#[derive(Debug, Clone, PartialEq)]
pub struct IndexSuggestion {
    /// Field → 1 / -1, in index order.
    pub keys: Map<String, Value>,
    /// mongosh `createIndex` command.
    pub snippet: String,
}

const RANGE_OPERATORS: &[&str] = &["$gt", "$gte", "$lt", "$lte", "$ne", "$in", "$nin", "$regex", "$exists", "$elemMatch", "$all"];
const BAIL_OPERATORS: &[&str] = &["$or", "$nor", "$and"];

/// Shaped like a range/other query operator (any key from `RANGE_OPERATORS`).
fn is_range_value(v: &Value) -> bool {
    v.as_object().is_some_and(|o| o.keys().any(|k| RANGE_OPERATORS.contains(&k.as_str())))
}

fn parse_object(json: &str) -> Option<Map<String, Value>> {
    match serde_json::from_str(json) {
        Ok(Value::Object(o)) => Some(o),
        _ => None,
    }
}

pub fn suggest_index(coll: &str, filter_json: &str, sort_json: Option<&str>) -> Option<IndexSuggestion> {
    let filter = parse_object(if filter_json.is_empty() { "{}" } else { filter_json })?;
    let sort = sort_json.filter(|s| !s.is_empty()).and_then(parse_object).unwrap_or_default();
    if filter.keys().any(|k| BAIL_OPERATORS.contains(&k.as_str())) {
        return None;
    }
    if filter.is_empty() && sort.is_empty() {
        return None;
    }
    // Equality = anything not shaped like a range operator (scalars, {$eq}, BSON wrappers).
    let equality: Vec<&String> = filter.iter().filter(|(_, v)| !is_range_value(v)).map(|(k, _)| k).collect();
    let sort_fields: Vec<&String> = sort.keys().filter(|k| !equality.contains(k)).collect();
    let range: Vec<&String> = filter
        .iter()
        .filter(|(k, v)| !equality.contains(k) && !sort_fields.contains(k) && is_range_value(v))
        .map(|(k, _)| k)
        .collect();
    let mut keys = Map::new();
    for k in &equality {
        keys.insert((*k).clone(), Value::from(1));
    }
    for k in &sort_fields {
        let desc = matches!(&sort[k.as_str()], Value::Number(n) if n.as_f64() == Some(-1.0))
            || sort[k.as_str()].as_str() == Some("-1");
        keys.insert((*k).clone(), Value::from(if desc { -1 } else { 1 }));
    }
    for k in &range {
        keys.insert((*k).clone(), Value::from(1));
    }
    if keys.is_empty() {
        return None;
    }
    let snippet = create_index_cmd(coll, &keys, None);
    Some(IndexSuggestion { keys, snippet })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn keys(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }
    fn k(coll: &str, f: &str, s: Option<&str>) -> Option<Map<String, Value>> {
        suggest_index(coll, f, s).map(|x| x.keys)
    }

    #[test]
    fn equality_only_suggests_a_single_ascending_field() {
        assert_eq!(
            suggest_index("orders", r#"{"status":"pending"}"#, None),
            Some(IndexSuggestion {
                keys: keys(json!({"status": 1})),
                snippet: r#"db.getCollection("orders").createIndex({"status":1})"#.into()
            })
        );
    }
    #[test]
    fn equality_then_sort() {
        assert_eq!(k("orders", r#"{"status":"pending"}"#, Some(r#"{"createdAt":-1}"#)), Some(keys(json!({"status": 1, "createdAt": -1}))));
    }
    #[test]
    fn equality_sort_range() {
        assert_eq!(
            k("orders", r#"{"status":"pending","total":{"$gt":100}}"#, Some(r#"{"createdAt":-1}"#)),
            Some(keys(json!({"status": 1, "createdAt": -1, "total": 1})))
        );
    }
    #[test]
    fn sort_only() {
        assert_eq!(k("orders", "{}", Some(r#"{"createdAt":-1}"#)), Some(keys(json!({"createdAt": -1}))));
    }
    #[test]
    fn bails_on_or_nor_and() {
        assert_eq!(suggest_index("orders", r#"{"$or":[{"a":1},{"b":2}]}"#, None), None);
        assert_eq!(suggest_index("orders", r#"{"$nor":[{"a":1}]}"#, None), None);
        assert_eq!(suggest_index("orders", r#"{"$and":[{"a":1},{"b":2}]}"#, None), None);
    }
    #[test]
    fn bails_on_an_empty_filter_without_sort() {
        assert_eq!(suggest_index("orders", "{}", None), None);
    }
    #[test]
    fn bails_on_invalid_json() {
        assert_eq!(suggest_index("orders", "not json", None), None);
    }
    #[test]
    fn dotted_paths_pass_through() {
        assert_eq!(k("orders", r#"{"address.city":"NYC"}"#, None), Some(keys(json!({"address.city": 1}))));
    }
    #[test]
    fn bson_wrappers_are_equality() {
        assert_eq!(k("orders", r#"{"_id":{"$oid":"507f1f77bcf86cd799439011"}}"#, None), Some(keys(json!({"_id": 1}))));
    }
    #[test]
    fn range_operator_is_range() {
        assert_eq!(k("orders", r#"{"total":{"$gt":100}}"#, None), Some(keys(json!({"total": 1}))));
    }
}

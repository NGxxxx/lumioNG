//! Export documents as CSV, a Canonical ExtJSON array, or generic SQL. Port of `exporter.ts`.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::doc::Doc;
use crate::extjson::{describe_value, BsonType};
use crate::js_compat::{js_num_str, js_to_number, stringify, stringify_pretty};
use crate::schema::{flatten_paths, get_by_path};

/// Escape a CSV field: quoted when it contains `,` `"` `\n` `\r`; inner quotes doubled.
pub fn escape_csv(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

/// Raw CSV cell: missing → ""; array/object → JSON text; otherwise the display text.
pub fn csv_cell(value: Option<&Value>) -> String {
    let Some(v) = value else { return String::new() };
    let info = describe_value(v);
    match info.ty {
        BsonType::Object | BsonType::Array => stringify(v),
        _ => info.display,
    }
}

/// CSV with columns from `flatten_paths` (`_id` first), header row first.
pub fn to_csv(docs: &[Doc]) -> String {
    if docs.is_empty() {
        return String::new();
    }
    let paths = flatten_paths(docs);
    let mut lines = Vec::with_capacity(docs.len() + 1);
    lines.push(paths.iter().map(|p| escape_csv(p)).collect::<Vec<_>>().join(","));
    for d in docs {
        lines.push(paths.iter().map(|p| escape_csv(&csv_cell(get_by_path(d, p)))).collect::<Vec<_>>().join(","));
    }
    lines.join("\n")
}

/// A Canonical ExtJSON array, pretty-printed at 2 spaces.
pub fn to_json_array(docs: &[Doc]) -> String {
    stringify_pretty(&Value::Array(docs.iter().cloned().map(Value::Object).collect()))
}

/// Escape a single-quoted SQL string literal (doubles embedded quotes).
pub fn escape_sql_string(s: &str) -> String {
    s.replace('\'', "''")
}

static DECIMAL_TEXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^-?\d+(\.\d+)?$").expect("regex"));

/// SQL literal for one cell: NULL, an unquoted number/boolean, or a quoted string. Object/array/
/// ObjectId/Date are written as their display/JSON text.
pub fn sql_literal(value: Option<&Value>) -> String {
    let v = match value {
        None | Some(Value::Null) => return "NULL".into(),
        Some(Value::Bool(b)) => return if *b { "TRUE" } else { "FALSE" }.into(),
        Some(v) => v,
    };
    let info = describe_value(v);
    match info.ty {
        // the exact digit string: Number() would corrupt values past float64's 53-bit range
        BsonType::Int | BsonType::Long | BsonType::Decimal => {
            if DECIMAL_TEXT.is_match(&info.display) {
                info.display
            } else {
                "NULL".into()
            }
        }
        BsonType::Double => {
            let n = js_to_number(&info.display);
            if n.is_finite() {
                js_num_str(n)
            } else {
                "NULL".into()
            }
        }
        BsonType::Object | BsonType::Array => format!("'{}'", escape_sql_string(&stringify(v))),
        _ => format!("'{}'", escape_sql_string(&info.display)),
    }
}

/// Top-level field union across every doc, `_id` first.
fn top_level_columns(docs: &[Doc]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut order: Vec<String> = Vec::new();
    for d in docs {
        for k in d.keys() {
            if seen.insert(k.as_str()) {
                order.push(k.clone());
            }
        }
    }
    if let Some(i) = order.iter().position(|k| k == "_id").filter(|&i| i > 0) {
        let id = order.remove(i);
        order.insert(0, id);
    }
    order
}

/// SQL column type per field from the BSON types seen across every doc.
fn sql_column_type(docs: &[Doc], c: &str) -> &'static str {
    let (mut number, mut boolean, mut other, mut float) = (false, false, false, false);
    for v in docs.iter().filter_map(|d| d.get(c)) {
        match v {
            Value::Null => {}
            Value::Bool(_) => boolean = true,
            _ => match describe_value(v).ty {
                BsonType::Int | BsonType::Long => number = true,
                BsonType::Double | BsonType::Decimal => {
                    number = true;
                    float = true;
                }
                _ => other = true,
            },
        }
    }
    if other || (number && boolean) {
        "TEXT"
    } else if boolean {
        "BOOLEAN"
    } else if number {
        if float {
            "REAL"
        } else {
            "INTEGER"
        }
    } else {
        "TEXT"
    }
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// `CREATE TABLE` + one `INSERT INTO` per doc (generic ANSI SQL; not lossless).
pub fn to_sql(docs: &[Doc], table_name: &str) -> String {
    if docs.is_empty() {
        return String::new();
    }
    let table = quote_ident(table_name);
    let columns = top_level_columns(docs);
    let create_cols: Vec<String> =
        columns.iter().map(|c| format!("  {} {}", quote_ident(c), sql_column_type(docs, c))).collect();
    let mut out = vec![format!("CREATE TABLE {table} (\n{}\n);", create_cols.join(",\n")), String::new()];
    let col_list = columns.iter().map(|c| quote_ident(c)).collect::<Vec<_>>().join(", ");
    for d in docs {
        let values = columns.iter().map(|c| sql_literal(d.get(c))).collect::<Vec<_>>().join(", ");
        out.push(format!("INSERT INTO {table} ({col_list}) VALUES ({values});"));
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc(v: Value) -> Doc {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn escape_csv_leaves_plain_text() {
        assert_eq!(escape_csv("hello"), "hello");
    }
    #[test]
    fn escape_csv_quotes_commas() {
        assert_eq!(escape_csv("a,b"), "\"a,b\"");
    }
    #[test]
    fn escape_csv_doubles_inner_quotes() {
        assert_eq!(escape_csv("a\"b"), "\"a\"\"b\"");
    }
    #[test]
    fn escape_csv_quotes_newlines() {
        assert_eq!(escape_csv("a\nb"), "\"a\nb\"");
    }

    #[test]
    fn csv_cell_missing_is_empty() {
        assert_eq!(csv_cell(None), "");
    }
    #[test]
    fn csv_cell_null() {
        assert_eq!(csv_cell(Some(&Value::Null)), "null");
    }
    #[test]
    fn csv_cell_string_verbatim() {
        assert_eq!(csv_cell(Some(&json!("hi"))), "hi");
    }
    #[test]
    fn csv_cell_object_id_hex() {
        assert_eq!(csv_cell(Some(&json!({"$oid": "507f1f77bcf86cd799439011"}))), "507f1f77bcf86cd799439011");
    }
    #[test]
    fn csv_cell_int_wrapper() {
        assert_eq!(csv_cell(Some(&json!({"$numberInt": "5"}))), "5");
    }
    #[test]
    fn csv_cell_array_full_json() {
        assert_eq!(csv_cell(Some(&json!([1, 2]))), "[1,2]");
    }
    #[test]
    fn csv_cell_object_full_json() {
        assert_eq!(csv_cell(Some(&json!({"a": 1}))), r#"{"a":1}"#);
    }

    #[test]
    fn to_csv_empty() {
        assert_eq!(to_csv(&[]), "");
    }
    #[test]
    fn to_csv_header_union_id_first_missing_empty() {
        let docs = [doc(json!({"_id": {"$oid": "a"}, "name": "x"})), doc(json!({"_id": {"$oid": "b"}, "age": {"$numberInt": "3"}}))];
        let csv = to_csv(&docs);
        let lines: Vec<&str> = csv.split('\n').collect();
        assert_eq!(lines, ["_id,name,age", "a,x,", "b,,3"]);
    }
    #[test]
    fn to_csv_nested_doc_dot_path_column() {
        let csv = to_csv(&[doc(json!({"_id": {"$oid": "a"}, "p": {"city": "Hanoi"}}))]);
        assert_eq!(csv.split('\n').collect::<Vec<_>>(), ["_id,p.city", "a,Hanoi"]);
    }

    #[test]
    fn to_json_array_round_trips() {
        let docs = vec![doc(json!({"_id": {"$oid": "a"}, "x": 1}))];
        let back: Vec<Doc> = serde_json::from_str(&to_json_array(&docs)).unwrap();
        assert_eq!(back, docs);
    }

    #[test]
    fn escape_sql_string_doubles_quotes() {
        assert_eq!(escape_sql_string("O'Brien"), "O''Brien");
        assert_eq!(escape_sql_string("hello"), "hello");
    }

    fn lit(v: Value) -> String {
        sql_literal(Some(&v))
    }
    #[test]
    fn sql_literal_null_and_missing() {
        assert_eq!(lit(Value::Null), "NULL");
        assert_eq!(sql_literal(None), "NULL");
    }
    #[test]
    fn sql_literal_booleans() {
        assert_eq!(lit(json!(true)), "TRUE");
        assert_eq!(lit(json!(false)), "FALSE");
    }
    #[test]
    fn sql_literal_numeric_wrappers() {
        assert_eq!(lit(json!({"$numberInt": "5"})), "5");
        assert_eq!(lit(json!({"$numberDouble": "3.14"})), "3.14");
    }
    #[test]
    fn sql_literal_big_long_decimal_keep_exact_digits() {
        assert_eq!(lit(json!({"$numberLong": "9223372036854775807"})), "9223372036854775807");
        assert_eq!(lit(json!({"$numberDecimal": "123456789012345678901234.5"})), "123456789012345678901234.5");
    }
    #[test]
    fn sql_literal_string_quoted_and_escaped() {
        assert_eq!(lit(json!("O'Brien")), "'O''Brien'");
    }
    #[test]
    fn sql_literal_object_id_quoted_display() {
        assert_eq!(lit(json!({"$oid": "507f1f77bcf86cd799439011"})), "'507f1f77bcf86cd799439011'");
    }
    #[test]
    fn sql_literal_object_array_quoted_json() {
        assert_eq!(lit(json!({"a": 1})), r#"'{"a":1}'"#);
        assert_eq!(lit(json!([1, 2])), "'[1,2]'");
    }

    #[test]
    fn to_sql_empty() {
        assert_eq!(to_sql(&[], "t"), "");
    }
    #[test]
    fn to_sql_creates_table_id_first_and_inserts() {
        let sql = to_sql(&[doc(json!({"_id": {"$oid": "a"}, "name": "Ada", "age": {"$numberInt": "30"}, "active": true}))], "users");
        for s in [
            r#"CREATE TABLE "users" ("#,
            r#""_id" TEXT"#,
            r#""name" TEXT"#,
            r#""age" INTEGER"#,
            r#""active" BOOLEAN"#,
            r#"INSERT INTO "users" ("_id", "name", "age", "active") VALUES ('a', 'Ada', 30, TRUE);"#,
        ] {
            assert!(sql.contains(s), "{s}\n{sql}");
        }
    }
    #[test]
    fn to_sql_mixed_column_falls_back_to_text() {
        assert!(to_sql(&[doc(json!({"_id": 1, "v": 5})), doc(json!({"_id": 2, "v": "x"}))], "t").contains(r#""v" TEXT"#));
    }
    #[test]
    fn to_sql_float_column_real_int_column_integer() {
        assert!(to_sql(&[doc(json!({"_id": 1, "v": 1.5}))], "t").contains(r#""v" REAL"#));
        assert!(to_sql(&[doc(json!({"_id": 1, "v": {"$numberInt": "5"}}))], "t").contains(r#""v" INTEGER"#));
    }
    #[test]
    fn to_sql_nested_stays_one_json_text_column() {
        let sql = to_sql(&[doc(json!({"_id": 1, "address": {"city": "Hanoi"}, "tags": ["a", "b"]}))], "t");
        assert!(sql.contains(r#""address" TEXT"#));
        assert!(sql.contains(r#""tags" TEXT"#));
        assert!(!sql.contains(r#""address.city""#));
        assert!(sql.contains(r#"'{"city":"Hanoi"}'"#));
    }
}

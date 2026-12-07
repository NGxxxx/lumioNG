//! Ready-made statements for the Query editor, written against one collection; `field`/`value`
//! are placeholders to overwrite. Port of `queryTemplates.ts`.

use serde_json::Value;

use crate::completion::char_to_byte;
use crate::js_compat::stringify;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryTemplate {
    /// Also the message-context suffix of its label: `query_template_<id>`.
    pub id: &'static str,
    pub text: String,
}

pub fn query_templates(coll: &str) -> Vec<QueryTemplate> {
    let c = format!("db.getCollection({})", stringify(&Value::from(coll)));
    let t = |id, body: &str| QueryTemplate { id, text: format!("{c}{body}") };
    vec![
        t("find", ".find({ \"field\": \"value\" })\n  .sort({ \"_id\": -1 })\n  .limit(20)"),
        t("date_range", ".find({\n  \"createdAt\": { \"$gte\": ISODate(\"2024-01-01\"), \"$lt\": ISODate(\"2024-02-01\") }\n})"),
        t("missing", ".find({ \"field\": { \"$exists\": false } })"),
        t("group_count", ".aggregate([\n  { \"$group\": { \"_id\": \"$field\", \"count\": { \"$sum\": 1 } } },\n  { \"$sort\": { \"count\": -1 } }\n])"),
        t(
            "duplicates",
            ".aggregate([\n  { \"$group\": { \"_id\": \"$field\", \"count\": { \"$sum\": 1 }, \"ids\": { \"$push\": \"$_id\" } } },\n  { \"$match\": { \"count\": { \"$gt\": 1 } } }\n])",
        ),
        t(
            "lookup",
            ".aggregate([\n  { \"$lookup\": { \"from\": \"other\", \"localField\": \"otherId\", \"foreignField\": \"_id\", \"as\": \"other\" } },\n  { \"$limit\": 20 }\n])",
        ),
        t("distinct", ".distinct(\"field\")"),
        t("update_many", ".updateMany(\n  { \"field\": \"old\" },\n  { \"$set\": { \"field\": \"new\" } }\n)"),
        t("indexes", ".getIndexes()"),
        t("stats", ".stats()"),
    ]
}

/// Text to insert over `doc[from..to)` (char offsets) so the template sits on its own lines, a
/// blank line apart from neighbouring code, and the caret after it (char offset).
pub fn template_insertion(doc: &str, from: usize, to: usize, text: &str) -> (String, usize) {
    let before = &doc[..char_to_byte(doc, from)];
    let after = &doc[char_to_byte(doc, to)..];
    let lead = if before.is_empty() || before.ends_with("\n\n") {
        ""
    } else if before.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    let trail = if after.is_empty() || after.starts_with("\n\n") {
        ""
    } else if after.starts_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    (format!("{lead}{text}{trail}"), from + lead.len() + text.chars().count())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query_statement::method_head_at;

    /// Stand-in for JS `new Function(text)` (no JS engine here): brackets balance outside strings
    /// and every string literal is closed.
    fn balanced(text: &str) -> bool {
        let mut stack = Vec::new();
        let mut quote: Option<char> = None;
        let mut esc = false;
        for ch in text.chars() {
            if let Some(q) = quote {
                if esc {
                    esc = false;
                } else if ch == '\\' {
                    esc = true;
                } else if ch == q {
                    quote = None;
                }
                continue;
            }
            match ch {
                '"' | '\'' => quote = Some(ch),
                '(' | '[' | '{' => stack.push(ch),
                ')' | ']' | '}' => {
                    let open = match ch {
                        ')' => '(',
                        ']' => '[',
                        _ => '{',
                    };
                    if stack.pop() != Some(open) {
                        return false;
                    }
                }
                _ => {}
            }
        }
        stack.is_empty() && quote.is_none()
    }

    #[test]
    fn every_template_is_well_formed() {
        for t in query_templates("orders") {
            assert!(balanced(&t.text), "{}", t.id);
        }
    }
    #[test]
    fn every_template_targets_the_given_collection() {
        for t in query_templates("orders") {
            assert!(t.text.starts_with("db.getCollection(\"orders\")."), "{}", t.id);
        }
    }
    #[test]
    fn collection_names_are_quoted_safely() {
        let t = &query_templates("we\"ird")[0];
        assert!(balanced(&t.text));
        assert!(t.text.contains(r#"db.getCollection("we\"ird")"#));
    }
    #[test]
    fn autocomplete_still_recognizes_the_statement() {
        let t = &query_templates("orders")[0];
        assert_eq!(method_head_at(&t.text, t.text.chars().count()).unwrap().coll, "orders");
    }
    #[test]
    fn every_template_has_a_label_message() {
        // 0.6.0 checked messages/en.json; the Slint app's catalog is the gettext .po (msgctxt = key).
        let po = include_str!("../../lumio-app/po/vi/LC_MESSAGES/lumio-app.po");
        for t in query_templates("orders") {
            assert!(po.contains(&format!("msgctxt \"query_template_{}\"", t.id)), "{}", t.id);
        }
    }

    #[test]
    fn into_an_empty_editor_just_the_text() {
        assert_eq!(template_insertion("", 0, 0, "X"), ("X".into(), 1));
    }
    #[test]
    fn after_existing_code_separated_by_a_blank_line() {
        assert_eq!(template_insertion("a()", 3, 3, "X"), ("\n\nX".into(), 6));
        assert_eq!(template_insertion("a()\n", 4, 4, "X"), ("\nX".into(), 6));
    }
    #[test]
    fn in_the_middle_of_a_line_the_rest_moves_to_its_own_line() {
        assert_eq!(template_insertion("ab", 1, 1, "X"), ("\n\nX\n\n".into(), 4));
        assert_eq!(template_insertion("a\nb", 2, 2, "X"), ("\nX\n\n".into(), 4));
    }
    #[test]
    fn replaces_a_selection() {
        assert_eq!(template_insertion("old", 0, 3, "X"), ("X".into(), 1));
    }
}

//! State of the visual `$jsonSchema` validator editor (port of `stores/validatorEditor.svelte.ts`):
//! the field tree and the JSON text kept in sync both ways, the selected node, what Save sends and
//! the "violators" filter / statement. UI-free; `admin.rs` pushes it to `AdminUi`.

use lumio_domain::json_schema_model::{
    add_property, empty_node, get_at, join_validator, json_equal, parse_json_schema, remove_property, rename_property, schema_is_opaque, set_required,
    split_validator, to_json_schema, update_at, violators_filter, SchemaNode, SchemaPatch, ITEMS,
};
use lumio_domain::mongosh::{find_cmd, FindCmd};
use serde_json::{Map, Value};

/// Documents listed by "Open violators".
pub const VIOLATOR_PREVIEW: i64 = 20;

/// Why the JSON text was not applied.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonProblem {
    Parse(String),
    NotObject,
}

#[derive(Debug, Clone)]
pub struct ValidatorModel {
    pub root: SchemaNode,
    rest: Map<String, Value>,
    /// The validator as it would be saved (tree edits re-serialise it; JSON edits set it as typed).
    current: Value,
    /// `$jsonSchema` is not an object: only the JSON text edits it.
    pub locked: bool,
    /// False until a tree edit or a JSON edit that really changes the value.
    pub dirty: bool,
    /// The stored validator is unreadable: Save stays blocked until the JSON text is fixed.
    pub load_error: Option<String>,
    pub json_text: String,
    pub json_error: Option<JsonProblem>,
    /// What the server holds (`None` when unreadable).
    original: Option<Value>,
    /// The stored text, sent byte-identical when nothing was edited.
    stored: Option<String>,
    /// Path of the selected node (empty = the root).
    pub selected: Vec<String>,
}

/// The node at `path` (`ITEMS` steps into an array's items).
fn node_mut<'a>(node: &'a mut SchemaNode, path: &[String]) -> Option<&'a mut SchemaNode> {
    path.iter().try_fold(node, |cur, seg| {
        if seg == ITEMS {
            cur.items.as_deref_mut()
        } else {
            cur.properties.iter_mut().find(|(n, _)| n == seg).map(|(_, c)| c)
        }
    })
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string())
}

impl ValidatorModel {
    /// Opens the editor on the stored validator text (`None` / blank = no validator).
    pub fn load(stored: Option<&str>) -> Self {
        let mut m = ValidatorModel {
            root: empty_node(),
            rest: Map::new(),
            current: Value::Object(Map::new()),
            locked: false,
            dirty: false,
            load_error: None,
            json_text: "{}".into(),
            json_error: None,
            original: None,
            stored: stored.filter(|t| !t.trim().is_empty()).map(str::to_string),
            selected: Vec::new(),
        };
        match m.stored.as_deref().map(serde_json::from_str::<Value>) {
            None => {
                m.original = Some(Value::Object(Map::new()));
            }
            Some(Ok(v)) if v.is_object() => {
                m.json_text = pretty(&v);
                m.adopt(&v);
                m.original = Some(v);
            }
            Some(Ok(_)) => {
                m.load_error = Some("Stored validator is not a JSON object".into());
                m.json_text = m.stored.clone().unwrap_or_default();
            }
            Some(Err(e)) => {
                m.load_error = Some(e.to_string());
                m.json_text = m.stored.clone().unwrap_or_default();
            }
        }
        m
    }

    fn adopt(&mut self, v: &Value) {
        let (schema, rest) = split_validator(v);
        self.current = v.clone();
        self.rest = rest;
        self.locked = schema_is_opaque(schema.as_ref());
        self.root = match &schema {
            Some(s) if !self.locked => parse_json_schema(s),
            _ => empty_node(),
        };
        if get_at(&self.root, &self.selected).is_none() {
            self.selected.clear();
        }
    }

    /// Tree edit: applies `f` to the root and rewrites the JSON text. No-op while locked or unreadable.
    pub fn edit(&mut self, f: impl FnOnce(&SchemaNode) -> SchemaNode) -> bool {
        if self.locked || self.load_error.is_some() {
            return false;
        }
        self.root = f(&self.root);
        self.current = join_validator(Some(&to_json_schema(&self.root)), &self.rest);
        self.dirty = true;
        self.json_text = pretty(&self.current);
        self.json_error = None;
        true
    }

    /// JSON text edit: a valid object replaces the tree; anything else keeps the tree and reports.
    pub fn set_json_text(&mut self, text: &str) {
        self.json_text = text.to_string();
        match serde_json::from_str::<Value>(text) {
            Ok(v) if v.is_object() => {
                self.adopt(&v);
                self.dirty = self.original.as_ref().is_none_or(|o| !json_equal(&v, o));
                self.load_error = None;
                self.json_error = None;
            }
            Ok(_) => self.json_error = Some(JsonProblem::NotObject),
            Err(e) => self.json_error = Some(JsonProblem::Parse(e.to_string())),
        }
    }

    /// The validator as edited (what Test counts against).
    pub fn current(&self) -> &Value {
        &self.current
    }

    /// Filter matching the documents that break the validator.
    pub fn violators_filter_json(&self) -> String {
        violators_filter(&self.current).to_string()
    }

    /// mongosh statement for a Query tab listing the first violators.
    pub fn violators_statement(&self, coll: &str) -> String {
        let filter = self.violators_filter_json();
        find_cmd(&FindCmd { coll, filter: Some(&filter), limit: Some(VIOLATOR_PREVIEW), ..Default::default() })
    }

    /// What Save sends: the stored text when untouched, else the edited value; `None` while the JSON
    /// text is invalid or the stored validator unreadable.
    pub fn save_json(&self) -> Option<String> {
        if self.json_error.is_some() || self.load_error.is_some() {
            return None;
        }
        Some(if self.dirty { self.current.to_string() } else { self.stored.clone().unwrap_or_else(|| "{}".into()) })
    }

    // ---- tree edits on the selected node ----

    pub fn selected_node(&self) -> &SchemaNode {
        get_at(&self.root, &self.selected).unwrap_or(&self.root)
    }

    /// The selected node is an array's items (no name, not required, cannot be removed).
    pub fn selected_is_items(&self) -> bool {
        self.selected.last().is_some_and(|l| l == ITEMS)
    }

    fn parent_and_leaf(&self) -> Option<(Vec<String>, String)> {
        let (leaf, parent) = self.selected.split_last()?;
        (leaf != ITEMS).then(|| (parent.to_vec(), leaf.clone()))
    }

    pub fn selected_required(&self) -> bool {
        self.parent_and_leaf().is_some_and(|(p, leaf)| get_at(&self.root, &p).is_some_and(|n| n.required.contains(&leaf)))
    }

    pub fn update(&mut self, patch: &SchemaPatch) -> bool {
        let path = self.selected.clone();
        self.edit(|r| update_at(r, &path, patch))
    }

    /// Adds a child field to the selected node (not to items, as 0.6.0).
    pub fn add_field(&mut self, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() || self.selected_is_items() {
            return false;
        }
        let path = self.selected.clone();
        self.edit(|r| add_property(r, &path, name))
    }

    pub fn remove_selected(&mut self) -> bool {
        let Some((parent, leaf)) = self.parent_and_leaf() else { return false };
        let done = self.edit(|r| remove_property(r, &parent, &leaf));
        if done {
            self.selected = parent;
        }
        done
    }

    pub fn rename_selected(&mut self, to: &str) -> bool {
        let to = to.trim();
        let Some((parent, leaf)) = self.parent_and_leaf() else { return false };
        if to.is_empty() || to == leaf || get_at(&self.root, &parent).is_some_and(|n| n.property(to).is_some()) {
            return false;
        }
        let done = self.edit(|r| rename_property(r, &parent, &leaf, to));
        if done {
            self.selected = parent;
            self.selected.push(to.to_string());
        }
        done
    }

    pub fn set_selected_required(&mut self, on: bool) -> bool {
        let Some((parent, leaf)) = self.parent_and_leaf() else { return false };
        self.edit(|r| set_required(r, &parent, &leaf, on))
    }

    pub fn toggle_type(&mut self, t: &str, on: bool) -> bool {
        let mut next = self.selected_node().bson_type.clone();
        next.retain(|x| x != t);
        if on {
            next.push(t.to_string());
        }
        self.update(&SchemaPatch { bson_type: Some(next), ..Default::default() })
    }

    /// `minimum` / `maximum` / `minLength` / `maxLength` typed: blank clears, a non-number is ignored.
    pub fn set_number(&mut self, field: &str, raw: &str) -> bool {
        let n = match raw.trim() {
            "" => None,
            t => match t.parse::<f64>() {
                Ok(n) if n.is_finite() => Some(n),
                _ => return false,
            },
        };
        let mut p = SchemaPatch::default();
        match field {
            "minimum" => p.minimum = Some(n),
            "maximum" => p.maximum = Some(n),
            "minLength" => p.min_length = Some(n),
            "maxLength" => p.max_length = Some(n),
            _ => return false,
        }
        self.update(&p)
    }

    /// `pattern` / `description` typed: blank clears.
    pub fn set_text(&mut self, field: &str, raw: &str) -> bool {
        let v = (!raw.is_empty()).then(|| raw.to_string());
        let mut p = SchemaPatch::default();
        match field {
            "pattern" => p.pattern = Some(v),
            "description" => p.description = Some(v),
            _ => return false,
        }
        self.update(&p)
    }

    /// `enum` typed as a JSON array: blank clears; returns `false` when the text is not an array.
    pub fn set_enum(&mut self, raw: &str) -> bool {
        let v = if raw.trim().is_empty() {
            None
        } else {
            match serde_json::from_str::<Value>(raw) {
                Ok(Value::Array(a)) => Some(a),
                _ => return false,
            }
        };
        self.update(&SchemaPatch { enum_: Some(v), ..Default::default() });
        true
    }

    /// "Define items" on an array without them (0.6.0 starts them as strings).
    pub fn add_items(&mut self) -> bool {
        if self.selected_node().items.is_some() {
            return false;
        }
        let path = self.selected.clone();
        self.edit(|r| {
            let mut next = r.clone();
            if let Some(n) = node_mut(&mut next, &path) {
                n.items = Some(Box::new(SchemaNode { bson_type: vec!["string".into()], ..empty_node() }));
            }
            next
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumio_domain::json_schema_model::from_sampled_schema;
    use lumio_domain::schema::infer_schema;
    use serde_json::json;

    // validatorEditor.test.ts
    #[test]
    fn parses_the_stored_validator_into_the_tree_and_keeps_other_operators() {
        let m = ValidatorModel::load(Some(&json!({"$jsonSchema": {"bsonType": "object", "properties": {"a": {"bsonType": "int"}}}, "p": {"$gt": 1}}).to_string()));
        assert_eq!(m.root.properties.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["a"]);
        assert_eq!(m.current()["p"], json!({"$gt": 1}));
    }

    #[test]
    fn tree_edit_updates_the_json_text() {
        let mut m = ValidatorModel::load(None);
        assert!(m.edit(|r| SchemaNode { bson_type: vec!["object".into()], ..r.clone() }));
        assert!(m.add_field("email"));
        let v: Value = serde_json::from_str(&m.json_text).unwrap();
        assert_eq!(v["$jsonSchema"]["properties"]["email"]["bsonType"], "string");
    }

    #[test]
    fn json_edit_updates_the_tree_and_invalid_json_keeps_it() {
        let mut m = ValidatorModel::load(None);
        m.set_json_text(r#"{"$jsonSchema":{"bsonType":"object","required":["x"],"properties":{"x":{"bsonType":"int"}}}}"#);
        assert_eq!(m.root.required, ["x"]);
        m.set_json_text("{ nope");
        assert!(matches!(m.json_error, Some(JsonProblem::Parse(_))));
        assert_eq!(m.root.required, ["x"]);
        m.set_json_text("[1]");
        assert_eq!(m.json_error, Some(JsonProblem::NotObject));
        assert!(m.save_json().is_none());
    }

    #[test]
    fn create_from_sample_fills_the_tree() {
        let docs: Vec<lumio_domain::doc::Doc> =
            [json!({"_id": {"$oid": "a".repeat(24)}, "n": "x"}), json!({"_id": {"$oid": "b".repeat(24)}, "n": "y"})].iter().map(|d| d.as_object().unwrap().clone()).collect();
        let node = from_sampled_schema(&infer_schema(&docs), 0.99);
        let mut m = ValidatorModel::load(None);
        m.edit(|_| node);
        assert_eq!(m.root.properties.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["_id", "n"]);
        assert_eq!(m.root.required, ["_id", "n"]);
        assert_eq!(serde_json::from_str::<Value>(&m.json_text).unwrap()["$jsonSchema"]["bsonType"], "object");
    }

    #[test]
    fn violators_use_the_whole_validator_and_the_statement_lists_twenty() {
        let v = json!({"$jsonSchema": {"bsonType": "object"}, "price": {"$gt": 0}});
        let m = ValidatorModel::load(Some(&v.to_string()));
        assert_eq!(serde_json::from_str::<Value>(&m.violators_filter_json()).unwrap(), json!({"$nor": [v]}));
        let stmt = m.violators_statement("orders");
        assert!(stmt.starts_with("db.getCollection(\"orders\").find({\"$nor\""), "{stmt}");
        assert!(stmt.contains("$gt") && stmt.ends_with(".limit(20)"), "{stmt}");
    }

    #[test]
    fn an_empty_validator_saves_braces_and_invalid_json_is_blocked() {
        let mut m = ValidatorModel::load(Some(r#"{"$jsonSchema":{"bsonType":"object"}}"#));
        m.set_json_text("{}");
        assert_eq!(m.save_json().as_deref(), Some("{}"));
        m.set_json_text("{");
        assert_eq!(m.save_json(), None);
    }

    const STORED: &str = "{\n  \"$jsonSchema\": {\n    \"bsonType\": [\"object\"],\n    \"required\": [],\n    \"properties\": {\n      \"n\": { \"bsonType\": [\"int\"], \"minimum\": { \"$numberLong\": \"9007199254740993\" } },\n      \"o\": { \"bsonType\": \"object\", \"properties\": {} }\n    }\n  }\n}";

    #[test]
    fn an_untouched_validator_is_sent_byte_identical() {
        let m = ValidatorModel::load(Some(STORED));
        assert_eq!(m.save_json().as_deref(), Some(STORED));
        let mut same = ValidatorModel::load(Some(STORED));
        same.set_json_text(&serde_json::from_str::<Value>(STORED).unwrap().to_string());
        assert!(!same.dirty, "a JSON edit that does not change the value is not dirty");
        assert_eq!(same.save_json().as_deref(), Some(STORED));
    }

    #[test]
    fn editing_one_field_keeps_the_number_long_wrapper_exact() {
        let mut m = ValidatorModel::load(Some(STORED));
        assert!(m.add_field("extra"));
        let sent = m.save_json().unwrap();
        assert!(sent.contains(r#""$numberLong":"9007199254740993""#), "{sent}");
        assert_eq!(serde_json::from_str::<Value>(&sent).unwrap()["$jsonSchema"]["properties"]["extra"]["bsonType"], "string");
    }

    #[test]
    fn an_unreadable_stored_validator_blocks_save_until_the_json_is_fixed() {
        let mut m = ValidatorModel::load(Some("{ broken"));
        assert!(m.load_error.is_some());
        assert_eq!(m.save_json(), None);
        assert!(!m.add_field("x"));
        assert_eq!(m.save_json(), None);
        m.set_json_text(r#"{"$jsonSchema":{"bsonType":"object"}}"#);
        assert!(m.load_error.is_none());
        assert!(m.save_json().is_some());
    }

    #[test]
    fn a_non_object_schema_is_only_edited_through_json() {
        let mut m = ValidatorModel::load(Some(r#"{"$jsonSchema":"oops","p":1}"#));
        assert!(m.locked);
        assert!(!m.add_field("x"));
        assert!(!m.toggle_type("object", true));
        assert!(!m.dirty);
        assert_eq!(m.save_json().as_deref(), Some(r#"{"$jsonSchema":"oops","p":1}"#));
        m.set_json_text(r#"{"$jsonSchema":{"bsonType":"object"}}"#);
        assert!(!m.locked);
    }

    // ValidatorEditor.svelte: property form of the selected node.
    #[test]
    fn selected_node_property_edits() {
        let mut m = ValidatorModel::load(Some(r#"{"$jsonSchema":{"bsonType":"object","properties":{"tags":{"bsonType":"array"},"age":{"bsonType":"int"}}}}"#));
        m.selected = vec!["age".into()];
        assert!(!m.selected_required());
        assert!(m.set_selected_required(true));
        assert!(m.selected_required());
        assert!(m.set_number("minimum", "18"));
        assert!(!m.set_number("maximum", "abc"), "not a number: ignored");
        assert!(m.set_text("description", "years"));
        assert!(!m.set_enum("[1, 2"), "not an array yet");
        assert!(m.set_enum("[18, 21]"));
        assert!(m.toggle_type("long", true));
        let s = &m.current()["$jsonSchema"];
        assert_eq!(s["required"], json!(["age"]));
        assert_eq!(s["properties"]["age"], json!({"bsonType": ["int", "long"], "description": "years", "enum": [18, 21], "minimum": 18}));
        assert!(m.set_number("minimum", ""));
        assert!(m.current()["$jsonSchema"]["properties"]["age"].get("minimum").is_none());

        // Rename keeps the selection and the required entry; a taken name is refused.
        assert!(!m.rename_selected("tags"));
        assert!(m.rename_selected("years"));
        assert_eq!(m.selected, ["years"]);
        assert_eq!(m.current()["$jsonSchema"]["required"], json!(["years"]));

        // Items: defined on the array, selectable, not removable / renamable.
        m.selected = vec!["tags".into()];
        assert!(m.add_items());
        m.selected = vec!["tags".into(), ITEMS.into()];
        assert!(m.selected_is_items());
        assert!(!m.add_field("x"));
        assert!(!m.remove_selected());
        assert!(!m.rename_selected("z"));
        assert!(m.toggle_type("int", true));
        assert_eq!(m.current()["$jsonSchema"]["properties"]["tags"]["items"]["bsonType"], json!(["string", "int"]));

        // Remove selects the parent; a JSON edit that drops the selected node selects the root.
        m.selected = vec!["years".into()];
        assert!(m.remove_selected());
        assert!(m.selected.is_empty());
        assert!(m.current()["$jsonSchema"]["required"].is_null());
        m.selected = vec!["tags".into()];
        m.set_json_text("{}");
        assert!(m.selected.is_empty());
    }
}

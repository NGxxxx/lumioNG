//! The document tree editor's model (port of the state in `TreeEditor.svelte` /
//! `TreeLeafInput.svelte` / `TreeAdderRow.svelte`): the document being edited, which containers are
//! open, which leaves hold invalid text, and the flattened rows shown. Window-free, so the BSON
//! round-trip gate is tested here without a UI.
//!
//! Dates typed WITHOUT a zone are local time; dates shown keep the ISO text of the
//! value (`…Z`).

use std::collections::{HashMap, HashSet};

use lumio_domain::bsontree::{edit_text_of, empty_value, rebuild_leaf, validate_new_field_name, AddableType, LeafInputType, ADDABLE_TYPES};
use lumio_domain::doc::Doc;
use lumio_domain::edit_tree::{
    all_expandable_paths, ancestor_paths_of, existing_keys_at, find_field_matches, flatten_editable_doc, insert_at_path, remove_at_path, set_at_path,
    EditRow, PathSegment,
};
use lumio_domain::extjson::{binary_summary, bson_type_of, describe_value, nested_json_pretty, BsonType};
use serde_json::{json, Value};

/// Strings longer than this (or with a line break) get a multi-line input.
const MULTILINE_THRESHOLD: usize = 100;

/// How a row's value is edited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// No input: the display text only (locked fields, binary, regex, containers…).
    None,
    Line,
    Bool,
    Multiline,
}

/// One visible row, as plain data (the window builds its model from these).
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub adder: bool,
    pub path: String,
    pub segments: Vec<PathSegment>,
    pub key: String,
    pub depth: usize,
    pub badge: String,
    pub input: Input,
    pub leaf: Option<LeafInputType>,
    pub text: String,
    pub summary: String,
    pub expandable: bool,
    pub open: bool,
    pub locked: bool,
    pub removable: bool,
    pub error: Option<&'static str>,
    pub is_array: bool,
    pub nested_json: bool,
    pub prefer_bare: bool,
}

/// Minutes east of UTC at a UTC instant (the app passes `local_time::utc_offset_minutes`).
pub type Offset = fn(i64) -> i32;

/// `true` for an ISO date-time without `Z` / `±hh:mm` (JS reads those as LOCAL time).
fn is_zoneless_datetime(t: &str) -> bool {
    t.len() > 10 && !t.ends_with(['Z', 'z']) && !t.get(10..).is_some_and(|rest| rest.contains(['+', '-']))
}

/// [`rebuild_leaf`], but a date-time typed without a zone is local time.
pub fn rebuild_leaf_local(ty: LeafInputType, text: &str, prefer_bare: bool, off: Offset) -> Result<Value, &'static str> {
    // The canonical non-finite doubles stay editable (0.6.0 refused them, so such a value could not
    // be re-typed without changing it).
    if ty == LeafInputType::Double && matches!(text.trim(), "Infinity" | "-Infinity" | "NaN") {
        return Ok(json!({ "$numberDouble": text.trim() }));
    }
    let v = rebuild_leaf(ty, text, prefer_bare)?;
    if ty != LeafInputType::Date || !is_zoneless_datetime(text.trim()) {
        return Ok(v);
    }
    let Some(local) = v["$date"]["$numberLong"].as_str().and_then(|s| s.parse::<i64>().ok()) else { return Ok(v) };
    // Same two-step as lumio_domain::local_time::local_to_utc (the offset of the resulting instant).
    let guess = local - i64::from(off(local)) * 60_000;
    let utc = local - i64::from(off(guess)) * 60_000;
    Ok(json!({ "$date": { "$numberLong": utc.to_string() } }))
}

pub struct TreeModel {
    doc: Value,
    open: HashSet<String>,
    errors: HashMap<String, &'static str>,
    /// Text typed into a leaf that does not parse yet (shown instead of the value's text).
    pending: HashMap<String, String>,
    locked: Vec<String>,
    all_expanded: bool,
    rows: Vec<Row>,
    /// Field search: matched paths and the current one.
    matches: Vec<String>,
    match_index: Option<usize>,
    off: Offset,
}

impl TreeModel {
    pub fn new(doc: Doc, off: Offset) -> TreeModel {
        let mut m = TreeModel {
            doc: Value::Object(doc),
            open: HashSet::new(),
            errors: HashMap::new(),
            pending: HashMap::new(),
            locked: vec!["_id".to_string()],
            all_expanded: false,
            rows: Vec::new(),
            matches: Vec::new(),
            match_index: None,
            off,
        };
        m.rebuild();
        m
    }

    pub fn doc(&self) -> &Doc {
        self.doc.as_object().expect("the root is always an object")
    }

    /// Replaces the whole document (JSON tab → tree): errors and pending text are dropped.
    pub fn set_doc(&mut self, doc: Doc) {
        self.doc = Value::Object(doc);
        self.errors.clear();
        self.pending.clear();
        self.rebuild();
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn valid(&self) -> bool {
        self.errors.is_empty()
    }

    pub fn all_expanded(&self) -> bool {
        self.all_expanded
    }

    pub fn field_count(&self) -> usize {
        self.doc().len()
    }

    pub fn matches(&self) -> (usize, Option<usize>) {
        (self.matches.len(), self.match_index)
    }

    fn rebuild(&mut self) {
        let doc = self.doc.as_object().expect("object root");
        self.rows = flatten_editable_doc(doc, &self.open, &self.locked)
            .into_iter()
            .map(|r| match r {
                EditRow::Adder(a) => Row {
                    adder: true,
                    path: a.path,
                    segments: a.segments,
                    key: String::new(),
                    depth: a.depth,
                    badge: String::new(),
                    input: Input::None,
                    leaf: None,
                    text: String::new(),
                    summary: String::new(),
                    expandable: false,
                    open: false,
                    locked: false,
                    removable: false,
                    error: None,
                    is_array: a.is_array,
                    nested_json: false,
                    prefer_bare: false,
                },
                EditRow::Field(f) => {
                    let ty = bson_type_of(f.value);
                    let container = matches!(ty, BsonType::Object | BsonType::Array) && f.child_count.is_some();
                    let leaf = if container || f.locked { None } else { LeafInputType::from_bson(ty) };
                    let text = match self.pending.get(&f.path) {
                        Some(t) => t.clone(),
                        None if leaf.is_some() => edit_text_of(f.value),
                        None => String::new(),
                    };
                    let input = match leaf {
                        None => Input::None,
                        Some(LeafInputType::Bool) => Input::Bool,
                        Some(LeafInputType::String) if text.len() > MULTILINE_THRESHOLD || text.contains('\n') => Input::Multiline,
                        Some(_) => Input::Line,
                    };
                    let badge = match (ty, f.child_count) {
                        (BsonType::Array, Some(n)) => format!("array[{n}]"),
                        (BsonType::Object, Some(_)) => "object".to_string(),
                        _ => ty.as_str().to_string(),
                    };
                    let summary = match (ty, f.child_count) {
                        (BsonType::Object, Some(0)) => "{}".to_string(),
                        (BsonType::Array, Some(0)) => "[]".to_string(),
                        _ if container || leaf.is_some() => String::new(),
                        (BsonType::Binary, _) => binary_summary(f.value).unwrap_or_default(),
                        _ => describe_value(f.value).display,
                    };
                    Row {
                        adder: false,
                        open: self.open.contains(&f.path),
                        error: self.errors.get(&f.path).copied(),
                        nested_json: ty == BsonType::String && f.value.as_str().is_some_and(|s| nested_json_pretty(s).is_some()),
                        prefer_bare: f.value.is_number(),
                        path: f.path,
                        segments: f.segments,
                        key: f.key,
                        depth: f.depth,
                        badge,
                        input,
                        leaf,
                        text,
                        summary,
                        expandable: f.expandable,
                        locked: f.locked,
                        removable: f.removable,
                        is_array: false,
                    }
                }
            })
            .map(|mut r| {
                r.open = r.open && r.expandable;
                r
            })
            .collect();
    }

    /// Whether row `i` is the current search match.
    pub fn is_hit(&self, i: usize) -> bool {
        let Some(h) = self.match_index.and_then(|m| self.matches.get(m)) else { return false };
        self.rows.get(i).is_some_and(|r| !r.adder && &r.path == h)
    }

    pub fn toggle(&mut self, i: usize) {
        let Some(r) = self.rows.get(i).filter(|r| r.expandable) else { return };
        let path = r.path.clone();
        if !self.open.remove(&path) {
            self.open.insert(path);
        }
        self.all_expanded = false;
        self.rebuild();
    }

    pub fn toggle_expand_all(&mut self) {
        if self.all_expanded {
            self.open.clear();
            self.all_expanded = false;
        } else {
            self.open = all_expandable_paths(self.doc());
            self.all_expanded = true;
        }
        self.rebuild();
    }

    /// Text typed into leaf row `i`. A valid text updates the document in place (the rows keep
    /// their structure, so only this row changes); an invalid one is kept as an error on the row.
    /// Returns `false` when `i` is not an editable leaf.
    pub fn edit_leaf(&mut self, i: usize, text: &str) -> bool {
        let Some(r) = self.rows.get(i) else { return false };
        let Some(ty) = r.leaf else { return false };
        let (path, segments) = (r.path.clone(), r.segments.clone());
        let result = rebuild_leaf_local(ty, text, r.prefer_bare, self.off);
        match result {
            Ok(v) => {
                self.doc = set_at_path(&self.doc, &segments, v);
                self.errors.remove(&path);
                self.pending.remove(&path);
            }
            Err(e) => {
                self.errors.insert(path.clone(), e);
                self.pending.insert(path.clone(), text.to_string());
            }
        }
        let error = self.errors.get(&path).copied();
        let r = &mut self.rows[i];
        r.text = text.to_string();
        r.error = error;
        if let Some(v) = lumio_domain::edit_tree::get_at_path(&self.doc, &segments) {
            r.prefer_bare = v.is_number();
        }
        true
    }

    /// Removes the field / element of row `i`.
    pub fn remove(&mut self, i: usize) {
        let Some(r) = self.rows.get(i).filter(|r| r.removable && !r.adder) else { return };
        let (path, segments) = (r.path.clone(), r.segments.clone());
        self.doc = remove_at_path(&self.doc, &segments);
        // Paths of later siblings shift for arrays: drop state under the removed path's parent.
        let parent = path.rsplit_once('.').map(|(p, _)| format!("{p}.")).unwrap_or_default();
        let is_array_child = matches!(segments.last(), Some(PathSegment::Index(_)));
        let affected = |p: &String| p == &path || p.starts_with(&format!("{path}.")) || (is_array_child && p.starts_with(&parent));
        self.errors.retain(|p, _| !affected(p));
        self.pending.retain(|p, _| !affected(p));
        self.rebuild();
    }

    /// Adds a field (objects: `name` required) or an item (arrays) of `ADDABLE_TYPES[type_index]`
    /// to the container of adder row `i`. Returns the error key when refused.
    pub fn add(&mut self, i: usize, name: &str, type_index: usize) -> Result<(), &'static str> {
        let Some(r) = self.rows.get(i).filter(|r| r.adder) else { return Ok(()) };
        let ty: AddableType = ADDABLE_TYPES.get(type_index).copied().unwrap_or(ADDABLE_TYPES[0]);
        let segments = r.segments.clone();
        let is_array = r.is_array;
        let container_path = r.path.strip_suffix("__add").map(|p| p.trim_end_matches('.').to_string()).unwrap_or_default();
        if is_array {
            self.doc = insert_at_path(&self.doc, &segments, None, empty_value(ty));
        } else {
            let existing = existing_keys_at(&self.doc, &segments);
            if let Some(e) = validate_new_field_name(name, &existing) {
                return Err(e);
            }
            self.doc = insert_at_path(&self.doc, &segments, Some(name.trim()), empty_value(ty));
        }
        // Show what was just added: the container stays open.
        if !container_path.is_empty() {
            self.open.insert(container_path);
        }
        self.rebuild();
        Ok(())
    }

    /// Pretty JSON of the nested-JSON string of row `i`.
    pub fn nested_preview(&self, i: usize) -> Option<String> {
        let r = self.rows.get(i)?;
        let v = lumio_domain::edit_tree::get_at_path(&self.doc, &r.segments)?;
        nested_json_pretty(v.as_str()?)
    }

    /// Field search by name: opens the ancestors of the first match. Returns the row to scroll to.
    pub fn search(&mut self, query: &str) -> Option<usize> {
        self.matches = find_field_matches(self.doc(), query).into_iter().map(|m| m.path).collect();
        self.match_index = None;
        if self.matches.is_empty() {
            self.rebuild();
            return None;
        }
        self.jump(0)
    }

    /// Next (`+1`) / previous (`-1`) match, wrapping.
    pub fn step(&mut self, delta: i32) -> Option<usize> {
        let n = self.matches.len() as i64;
        if n == 0 {
            return None;
        }
        let cur = self.match_index.unwrap_or(0) as i64;
        self.jump((cur + i64::from(delta)).rem_euclid(n) as usize)
    }

    fn jump(&mut self, idx: usize) -> Option<usize> {
        let path = self.matches.get(idx)?.clone();
        self.match_index = Some(idx);
        for a in ancestor_paths_of(&path) {
            self.open.insert(a);
        }
        self.all_expanded = false;
        self.rebuild();
        self.rows.iter().position(|r| !r.adder && r.path == path)
    }
}

/// The type names offered by the "add" rows (`ADDABLE_TYPES` order).
pub fn addable_type_names() -> Vec<&'static str> {
    ADDABLE_TYPES.iter().map(|t| t.as_str()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(_: i64) -> i32 {
        0
    }
    fn plus7(_: i64) -> i32 {
        7 * 60
    }

    fn model(v: Value) -> TreeModel {
        TreeModel::new(v.as_object().unwrap().clone(), utc)
    }

    fn row(m: &TreeModel, key: &str) -> usize {
        m.rows().iter().position(|r| !r.adder && r.key == key).unwrap_or_else(|| panic!("no row {key}"))
    }

    /// Every BSON type survives an edit round trip through the tree editor (each
    /// editable leaf re-typed with its own text) and through the JSON tab (pretty text → parse),
    /// checked against the BSON the server would store (lumio-core's ExtJSON → BSON conversion).
    #[test]
    fn every_bson_type_keeps_its_type_through_tree_and_json_edits() {
        let canonical = r#"{
            "_id": {"$oid": "507f1f77bcf86cd799439011"},
            "str": "hello",
            "multi": "line one\nline two",
            "int": {"$numberInt": "42"},
            "negInt": {"$numberInt": "-7"},
            "long": {"$numberLong": "9007199254740993"},
            "double": {"$numberDouble": "1.5"},
            "wholeDouble": {"$numberDouble": "2.0"},
            "inf": {"$numberDouble": "Infinity"},
            "decimal": {"$numberDecimal": "12345.6789"},
            "boolT": true,
            "boolF": false,
            "date": {"$date": {"$numberLong": "1705320000123"}},
            "oldDate": {"$date": {"$numberLong": "-86400000"}},
            "oid": {"$oid": "65a4f1e2b3c4d5e6f7a8b9c0"},
            "null": null,
            "binary": {"$binary": {"base64": "AQID", "subType": "00"}},
            "uuid": {"$binary": {"base64": "c//SZESzTGmQ6OfR38A11A==", "subType": "04"}},
            "regex": {"$regularExpression": {"pattern": "^a.*z$", "options": "im"}},
            "ts": {"$timestamp": {"t": 1700000000, "i": 3}},
            "min": {"$minKey": 1},
            "max": {"$maxKey": 1},
            "code": {"$code": "function () { return 1; }"},
            "codeScope": {"$code": "x + 1", "$scope": {"x": {"$numberInt": "1"}}},
            "symbol": {"$symbol": "sym"},
            "dbPointer": {"$dbPointer": {"$ref": "c", "$id": {"$oid": "507f1f77bcf86cd799439011"}}},
            "undef": {"$undefined": true},
            "obj": {"a": {"$numberInt": "1"}, "b": {"c": {"$numberLong": "2"}}},
            "arr": [{"$numberInt": "1"}, "two", {"$numberDouble": "3.25"}, [{"$date": {"$numberLong": "0"}}]],
            "empty": {},
            "emptyArr": []
        }"#;
        let original = lumio_core::json_bson::canonical_string_to_doc(canonical).unwrap();
        let start: Value = serde_json::from_str(canonical).unwrap();
        let mut m = model(start);
        m.toggle_expand_all();

        // Re-type every editable leaf with the text it shows.
        let mut edited = 0;
        for i in 0..m.rows().len() {
            let r = m.rows()[i].clone();
            if r.leaf.is_some() {
                assert!(m.edit_leaf(i, &r.text), "{}", r.path);
                assert_eq!(m.rows()[i].error, None, "{} = {:?}", r.path, r.text);
                edited += 1;
            }
        }
        assert!(edited >= 20, "{edited}");
        assert!(m.valid());
        let after_tree = serde_json::to_string(&Value::Object(m.doc().clone())).unwrap();
        assert_eq!(lumio_core::json_bson::canonical_string_to_doc(&after_tree).unwrap(), original, "tree edit");

        // JSON tab: what the editor shows, parsed back.
        let text = serde_json::to_string_pretty(&Value::Object(m.doc().clone())).unwrap();
        let parsed = lumio_domain::docparse::parse_document_text(&text).unwrap();
        m.set_doc(parsed);
        let after_json = serde_json::to_string(&Value::Object(m.doc().clone())).unwrap();
        let back = lumio_core::json_bson::canonical_string_to_doc(&after_json).unwrap();
        assert_eq!(back, original, "json edit");
        for (k, v) in original.iter() {
            assert_eq!(back.get(k).map(|b| b.element_type()), Some(v.element_type()), "{k}");
        }
    }

    #[test]
    fn changing_a_value_keeps_its_type() {
        let mut m = model(json!({"n": {"$numberInt": "1"}, "l": {"$numberLong": "1"}, "d": {"$numberDecimal": "1"}, "x": 1.5}));
        let i = row(&m, "n");
        m.edit_leaf(i, "7");
        let i = row(&m, "l");
        m.edit_leaf(i, "8");
        let i = row(&m, "d");
        m.edit_leaf(i, "9.5");
        let i = row(&m, "x");
        m.edit_leaf(i, "2.5");
        assert_eq!(Value::Object(m.doc().clone()), json!({"n": {"$numberInt": "7"}, "l": {"$numberLong": "8"}, "d": {"$numberDecimal": "9.5"}, "x": 2.5}));
    }

    #[test]
    fn invalid_text_marks_the_row_and_keeps_the_last_valid_value() {
        let mut m = model(json!({"n": {"$numberInt": "1"}, "id": {"$oid": "507f1f77bcf86cd799439011"}}));
        let i = row(&m, "n");
        m.edit_leaf(i, "1.5");
        assert_eq!(m.rows()[i].error, Some("err_number_int32"));
        assert!(!m.valid());
        assert_eq!(m.doc()["n"], json!({"$numberInt": "1"}));
        // Structural changes elsewhere keep the typed text and the error.
        let j = row(&m, "id");
        m.toggle(j);
        let i = row(&m, "n");
        assert_eq!(m.rows()[i].text, "1.5");
        m.edit_leaf(i, "3");
        assert!(m.valid());
        assert_eq!(m.doc()["n"], json!({"$numberInt": "3"}));
    }

    #[test]
    fn dates_without_a_zone_are_local_time() {
        let mut m = TreeModel::new(json!({"d": {"$date": {"$numberLong": "0"}}}).as_object().unwrap().clone(), plus7);
        let i = row(&m, "d");
        m.edit_leaf(i, "2024-01-15T19:00:00");
        assert_eq!(m.doc()["d"], json!({"$date": {"$numberLong": "1705320000000"}}), "19:00 at UTC+7 is 12:00Z");
        m.edit_leaf(i, "2024-01-15T12:00:00Z");
        assert_eq!(m.doc()["d"], json!({"$date": {"$numberLong": "1705320000000"}}));
        m.edit_leaf(i, "2024-01-15T12:00:00+00:00");
        assert_eq!(m.doc()["d"], json!({"$date": {"$numberLong": "1705320000000"}}));
        // A date alone is UTC midnight (JS rule).
        m.edit_leaf(i, "2024-01-15");
        assert_eq!(m.doc()["d"], json!({"$date": {"$numberLong": "1705276800000"}}));
    }

    #[test]
    fn id_is_locked_and_not_removable() {
        let m = model(json!({"_id": {"$oid": "507f1f77bcf86cd799439011"}, "a": "x"}));
        let r = &m.rows()[row(&m, "_id")];
        assert!(r.locked && !r.removable && r.input == Input::None);
        assert_eq!(r.summary, "507f1f77bcf86cd799439011");
    }

    #[test]
    fn add_fields_and_items_and_remove_them() {
        let mut m = model(json!({"a": "x", "arr": ["q"]}));
        let root_adder = m.rows().len() - 1;
        assert_eq!(m.add(root_adder, "", 0), Err("err_field_name_empty"));
        assert_eq!(m.add(root_adder, "a", 0), Err("err_field_name_duplicate"));
        let long_index = addable_type_names().iter().position(|t| *t == "long").unwrap();
        m.add(root_adder, " count ", long_index).unwrap();
        assert_eq!(m.doc()["count"], json!({"$numberLong": "0"}));

        let arr = row(&m, "arr");
        m.toggle(arr);
        let adder = m.rows().iter().position(|r| r.adder && r.is_array).unwrap();
        let obj_index = addable_type_names().iter().position(|t| *t == "object").unwrap();
        m.add(adder, "ignored", obj_index).unwrap();
        assert_eq!(m.doc()["arr"], json!(["q", {}]));
        assert!(m.rows().iter().any(|r| r.path == "arr.1"), "the array stays open");

        let first = m.rows().iter().position(|r| r.path == "arr.0").unwrap();
        m.remove(first);
        assert_eq!(m.doc()["arr"], json!([{}]));
        let a = row(&m, "a");
        m.remove(a);
        assert!(!m.doc().contains_key("a"));
    }

    #[test]
    fn search_opens_ancestors_and_wraps() {
        let mut m = model(json!({"a": {"name": 1}, "b": {"c": {"name": 2}}}));
        let hit = m.search("name").unwrap();
        assert_eq!(m.rows()[hit].path, "a.name");
        assert!(m.is_hit(hit));
        let hit = m.step(1).unwrap();
        assert_eq!(m.rows()[hit].path, "b.c.name");
        let hit = m.step(1).unwrap();
        assert_eq!(m.rows()[hit].path, "a.name");
        assert_eq!(m.matches(), (2, Some(0)));
        assert_eq!(m.search("zzz"), None);
    }
}

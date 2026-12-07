//! Reference target resolution: given an ObjectId (or DBRef) value at a field path, work out which
//! collection(s) it most likely points to. Port of `refTarget.ts`.
use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::js_compat::stringify;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefTarget {
    pub db: String,
    pub coll: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefReason {
    DbRef,
    Remembered,
    Guessed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefResolution {
    One { target: RefTarget, reason: RefReason },
    Many(Vec<RefTarget>),
    None,
}

fn is_object_id(v: &Value) -> bool {
    v.get("$oid")
        .and_then(Value::as_str)
        .is_some_and(|s| v.is_object() && s.len() == 24 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

struct DbRef<'a> {
    reference: &'a str,
    id: &'a Value,
    db: Option<&'a str>,
}

fn as_db_ref(v: &Value) -> Option<DbRef<'_>> {
    let o: &Map<String, Value> = v.as_object()?;
    Some(DbRef { reference: o.get("$ref")?.as_str()?, id: o.get("$id")?, db: o.get("$db").and_then(Value::as_str) })
}

/// Canonical ExtJSON text of an ObjectId value, or of a DBRef's `$id`; `None` otherwise.
pub fn ref_id_text(value: Option<&Value>) -> Option<String> {
    let v = value?;
    if is_object_id(v) {
        return Some(stringify(v));
    }
    as_db_ref(v).map(|r| stringify(r.id))
}

/// True only for the document's own top-level `_id`.
pub fn is_self_id(path: &str) -> bool {
    path == "_id"
}

/// Key under which a chosen target collection is remembered.
pub fn memory_key(conn_id: Option<i64>, db: &str, coll: &str, path: &str) -> String {
    let c = conn_id.map_or_else(|| "-".to_string(), |c| c.to_string());
    format!("{c}|{db}|{coll}|{path}")
}

const IRREGULAR: [(&str, &str); 8] = [
    ("person", "people"),
    ("child", "children"),
    ("man", "men"),
    ("woman", "women"),
    ("mouse", "mice"),
    ("datum", "data"),
    ("index", "indices"),
    ("status", "statuses"),
];

const ID_SUFFIXES: [&str; 5] = ["_ids", "Ids", "_id", "Id", "ID"];

fn strip_id_suffix(field: &str) -> &str {
    for suf in ID_SUFFIXES {
        if field.len() > suf.len() && field.ends_with(suf) {
            return &field[..field.len() - suf.len()];
        }
    }
    field
}

fn ends_sibilant(w: &str) -> bool {
    ["s", "x", "z", "ch", "sh"].iter().any(|s| w.ends_with(s))
}

fn is_vowel(c: char) -> bool {
    matches!(c, 'a' | 'e' | 'i' | 'o' | 'u')
}

/// Char before the suffix `suf` (which `w` ends with).
fn before(w: &str, suf: &str) -> Option<char> {
    w.strip_suffix(suf)?.chars().next_back()
}

fn pluralize(w: &str) -> String {
    if let Some((_, p)) = IRREGULAR.iter().find(|(s, _)| *s == w) {
        return (*p).to_string();
    }
    if ends_sibilant(w) {
        return format!("{w}es");
    }
    if before(w, "y").is_some_and(|c| !is_vowel(c)) {
        return format!("{}ies", &w[..w.len() - 1]);
    }
    format!("{w}s")
}

fn singularize(w: &str) -> Option<String> {
    if let Some((s, _)) = IRREGULAR.iter().find(|(_, p)| *p == w) {
        return Some((*s).to_string());
    }
    if IRREGULAR.iter().any(|(s, _)| *s == w) {
        return None; // already a known singular (e.g. "status")
    }
    if before(w, "ies").is_some_and(|c| !is_vowel(c)) {
        return Some(format!("{}y", &w[..w.len() - 3]));
    }
    if w.strip_suffix("es").is_some_and(ends_sibilant) {
        return Some(w[..w.len() - 2].to_string());
    }
    if before(w, "s").is_some_and(|c| c != 's') {
        return Some(w[..w.len() - 1].to_string());
    }
    None
}

static CAMEL1: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([a-z0-9])([A-Z])").unwrap());
static CAMEL2: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([A-Z]+)([A-Z][a-z])").unwrap());
static SEP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[_\-\s]+").unwrap());

/// Split camelCase / snake_case into lower-cased words.
fn words(base: &str) -> Vec<String> {
    let a = CAMEL1.replace_all(base, "${1}_${2}");
    let b = CAMEL2.replace_all(&a, "${1}_${2}");
    SEP.split(&b).filter(|s| !s.is_empty()).map(str::to_lowercase).collect()
}

/// Candidate collection names (lower-cased, deduplicated, in discovery order) for a field name.
pub fn name_forms(field: &str) -> Vec<String> {
    let base = strip_id_suffix(field);
    let mut out: Vec<String> = Vec::new();
    let mut add = |s: String| {
        if !out.contains(&s) {
            out.push(s);
        }
    };
    add(base.to_lowercase());
    let ws = words(base);
    let Some((last, head)) = ws.split_last() else {
        return out;
    };
    let mut last_forms = vec![last.clone(), pluralize(last)];
    if let Some(s) = singularize(last) {
        last_forms.push(s);
    }
    for lf in last_forms {
        let mut parts = head.to_vec();
        parts.push(lf);
        add(parts.join(""));
        add(parts.join("_"));
    }
    out
}

fn last_segment(path: &str) -> &str {
    path.rsplit_once('.').map_or(path, |(_, s)| s)
}

/// Resolve where a reference value at `path` (in `db`) points. Priority: DBRef → remembered (if
/// still present) → name guess against the same database's collection names.
pub fn resolve_ref<S: AsRef<str>>(
    path: &str,
    value: Option<&Value>,
    db: &str,
    collections: &[S],
    remembered: Option<&str>,
) -> RefResolution {
    if is_self_id(path) || ref_id_text(value).is_none() {
        return RefResolution::None;
    }
    let target = |coll: &str| RefTarget { db: db.to_string(), coll: coll.to_string() };
    if let Some(r) = value.and_then(as_db_ref) {
        let t = RefTarget { db: r.db.unwrap_or(db).to_string(), coll: r.reference.to_string() };
        return RefResolution::One { target: t, reason: RefReason::DbRef };
    }
    if let Some(rem) = remembered.filter(|r| collections.iter().any(|c| c.as_ref() == *r)) {
        return RefResolution::One { target: target(rem), reason: RefReason::Remembered };
    }
    let forms: HashSet<String> = name_forms(last_segment(path)).into_iter().collect();
    let mut seen = HashSet::new();
    let mut targets = Vec::new();
    for c in collections {
        let c = c.as_ref();
        if seen.contains(c) || !forms.contains(&c.to_lowercase()) {
            continue;
        }
        seen.insert(c);
        targets.push(target(c));
    }
    match targets.len() {
        0 => RefResolution::None,
        1 => RefResolution::One { target: targets.remove(0), reason: RefReason::Guessed },
        _ => RefResolution::Many(targets),
    }
}

/// The value a reference jump would follow from a cell: an ObjectId or DBRef, or the single element
/// of a one-element array of them. `None` when there is nothing to follow (never for `_id`).
pub fn followable_value<'a>(path: &str, value: Option<&'a Value>) -> Option<&'a Value> {
    if is_self_id(path) {
        return None;
    }
    if ref_id_text(value).is_some() {
        return value;
    }
    match value? {
        Value::Array(a) if a.len() == 1 && ref_id_text(a.first()).is_some() => a.first(),
        _ => None,
    }
}

/// For the `g` key: the preferred column when it is followable, else the first followable column.
pub fn first_followable<'d, D: ?Sized, S: AsRef<str>>(
    doc: &'d D,
    paths: &[S],
    get: impl Fn(&'d D, &str) -> Option<&'d Value>,
    preferred: Option<&str>,
) -> Option<(String, &'d Value)> {
    let mut order: Vec<&str> = paths.iter().map(AsRef::as_ref).collect();
    if let Some(p) = preferred.filter(|p| order.contains(p)) {
        order.retain(|x| *x != p);
        order.insert(0, p);
    }
    order.into_iter().find_map(|path| followable_value(path, get(doc, path)).map(|v| (path.to_string(), v)))
}

/// A field path without array indexes (`items.2.productId` → `items.productId`).
pub fn normalize_ref_path(path: &str) -> String {
    path.split('.')
        .filter(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
        .collect::<Vec<_>>()
        .join(".")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Doc;
    use serde_json::json;

    const OID: &str = "652f0a1b2c3d4e5f60718293";
    fn oid() -> Value {
        json!({ "$oid": OID })
    }
    fn oid_text() -> String {
        format!("{{\"$oid\":\"{OID}\"}}")
    }
    fn has_all(forms: &[String], want: &[&str]) -> bool {
        want.iter().all(|w| forms.iter().any(|f| f == w))
    }
    fn one(db: &str, coll: &str, reason: RefReason) -> RefResolution {
        RefResolution::One { target: RefTarget { db: db.into(), coll: coll.into() }, reason }
    }
    fn resolve(path: &str, v: &Value, colls: &[&str], rem: Option<&str>) -> RefResolution {
        resolve_ref(path, Some(v), "shop", colls, rem)
    }

    #[test]
    fn name_forms_basic() {
        assert!(has_all(&name_forms("customerId"), &["customer", "customers"]));
        assert!(has_all(&name_forms("category_id"), &["category", "categories"]));
        assert!(has_all(&name_forms("addressIds"), &["address", "addresses"]));
        assert!(has_all(&name_forms("personId"), &["person", "people"]));
    }

    #[test]
    fn name_forms_irregulars_and_suffixes() {
        assert!(has_all(&name_forms("childId"), &["children"]));
        assert!(has_all(&name_forms("statusId"), &["statuses"]));
        assert!(has_all(&name_forms("boxId"), &["boxes"]));
        assert!(has_all(&name_forms("branchId"), &["branches"]));
        assert!(has_all(&name_forms("keyId"), &["keys"]));
        assert!(!has_all(&name_forms("keyId"), &["keies"]));
    }

    #[test]
    fn name_forms_strip_and_singular() {
        assert!(has_all(&name_forms("userID"), &["user", "users"]));
        assert!(has_all(&name_forms("tag_ids"), &["tag", "tags"]));
        assert!(has_all(&name_forms("categories"), &["category"]));
        assert!(has_all(&name_forms("people"), &["person"]));
    }

    #[test]
    fn name_forms_snake_camel() {
        assert!(has_all(&name_forms("orderItemId"), &["orderitem", "orderitems", "order_item", "order_items"]));
        assert!(has_all(&name_forms("order_item_id"), &["order_item", "order_items", "orderitem", "orderitems"]));
    }

    #[test]
    fn name_forms_lower_and_dedup() {
        let f = name_forms("CustomerId");
        assert!(f.iter().all(|s| *s == s.to_lowercase()));
        assert_eq!(f.iter().collect::<HashSet<_>>().len(), f.len());
    }

    #[test]
    fn name_forms_keeps_bare_id() {
        assert!(has_all(&name_forms("paid"), &["paid"]));
    }

    #[test]
    fn ref_id_text_object_id_and_dbref() {
        assert_eq!(ref_id_text(Some(&oid())), Some(oid_text()));
        assert_eq!(ref_id_text(Some(&json!({ "$ref": "users", "$id": oid() }))), Some(oid_text()));
        assert_eq!(ref_id_text(Some(&json!({ "$ref": "users", "$id": "abc" }))).as_deref(), Some("\"abc\""));
        assert_eq!(
            ref_id_text(Some(&json!({ "$ref": "users", "$id": { "$numberInt": "7" } }))).as_deref(),
            Some("{\"$numberInt\":\"7\"}")
        );
    }

    #[test]
    fn ref_id_text_otherwise_none() {
        assert_eq!(ref_id_text(Some(&json!("abc"))), None);
        assert_eq!(ref_id_text(Some(&Value::Null)), None);
        assert_eq!(ref_id_text(None), None);
        assert_eq!(ref_id_text(Some(&json!({ "$oid": "nothex" }))), None);
        assert_eq!(ref_id_text(Some(&json!({ "a": 1 }))), None);
        assert_eq!(ref_id_text(Some(&json!([oid()]))), None);
    }

    #[test]
    fn self_id_only_top_level() {
        assert!(is_self_id("_id"));
        assert!(!is_self_id("a._id"));
        assert!(!is_self_id("id"));
    }

    #[test]
    fn memory_key_format() {
        assert_eq!(memory_key(Some(3), "shop", "orders", "items.productId"), "3|shop|orders|items.productId");
        assert_eq!(memory_key(None, "shop", "orders", "customerId"), "-|shop|orders|customerId");
    }

    #[test]
    fn resolve_guessed_single() {
        assert_eq!(resolve("customerId", &oid(), &["orders", "customers"], None), one("shop", "customers", RefReason::Guessed));
    }

    #[test]
    fn resolve_uses_last_segment() {
        assert_eq!(resolve("items.productId", &oid(), &["products", "items"], None), one("shop", "products", RefReason::Guessed));
    }

    #[test]
    fn resolve_dbref() {
        assert_eq!(
            resolve("owner", &json!({ "$ref": "users", "$id": oid() }), &["orders"], None),
            one("shop", "users", RefReason::DbRef)
        );
        assert_eq!(
            resolve("owner", &json!({ "$ref": "users", "$id": "u1", "$db": "auth" }), &["users"], Some("orders")),
            one("auth", "users", RefReason::DbRef)
        );
    }

    #[test]
    fn resolve_remembered() {
        assert_eq!(
            resolve("customerId", &oid(), &["customers", "clients"], Some("clients")),
            one("shop", "clients", RefReason::Remembered)
        );
        assert_eq!(resolve("customerId", &oid(), &["customers"], Some("gone")), one("shop", "customers", RefReason::Guessed));
    }

    #[test]
    fn resolve_many_in_collection_order() {
        let t = |c: &str| RefTarget { db: "shop".into(), coll: c.into() };
        assert_eq!(
            resolve("customerId", &oid(), &["customers", "orders", "customer"], None),
            RefResolution::Many(vec![t("customers"), t("customer")])
        );
    }

    #[test]
    fn resolve_none_cases() {
        assert_eq!(resolve("customerId", &oid(), &["orders", "users"], None), RefResolution::None);
        assert_eq!(resolve("customerId", &json!("abc"), &["customers"], None), RefResolution::None);
        assert_eq!(resolve("_id", &oid(), &["orders"], Some("orders")), RefResolution::None);
    }

    #[test]
    fn resolve_case_insensitive_and_snake() {
        assert_eq!(resolve("customerId", &oid(), &["Customers"], None), one("shop", "Customers", RefReason::Guessed));
        assert_eq!(resolve("orderItemId", &oid(), &["order_items"], None), one("shop", "order_items", RefReason::Guessed));
    }

    #[test]
    fn followable_values() {
        let o = json!({ "$oid": "652f1a9e0000000000000c41" });
        let r = json!({ "$ref": "users", "$id": o });
        assert_eq!(followable_value("customerId", Some(&o)), Some(&o));
        assert_eq!(followable_value("ref", Some(&r)), Some(&r));
        assert_eq!(followable_value("tagIds", Some(&json!([o]))), Some(&o));
        assert_eq!(followable_value("tagIds", Some(&json!([o, o]))), None);
        assert_eq!(followable_value("_id", Some(&o)), None);
        assert_eq!(followable_value("name", Some(&json!("abc"))), None);
    }

    #[test]
    fn first_followable_prefers_clicked_column() {
        let o = json!({ "$oid": "652f1a9e0000000000000c41" });
        let doc: Doc = json!({ "_id": o, "name": "x", "customerId": o, "productId": o }).as_object().unwrap().clone();
        fn get<'a>(d: &'a Doc, p: &str) -> Option<&'a Value> {
            d.get(p)
        }
        let path = |paths: &[&str], pref| first_followable(&doc, paths, get, pref).map(|(p, _)| p);
        assert_eq!(path(&["_id", "name", "customerId", "productId"], None).as_deref(), Some("customerId"));
        assert_eq!(path(&["_id", "name", "customerId", "productId"], Some("productId")).as_deref(), Some("productId"));
        assert_eq!(path(&["_id", "name", "customerId"], Some("name")).as_deref(), Some("customerId"));
        let only_id: Doc = json!({ "_id": o }).as_object().unwrap().clone();
        assert_eq!(first_followable(&only_id, &["_id"], get, None), None);
    }

    #[test]
    fn normalize_drops_indexes() {
        assert_eq!(normalize_ref_path("productIds.2"), "productIds");
        assert_eq!(normalize_ref_path("items.0.productId"), "items.productId");
        assert_eq!(normalize_ref_path("customerId"), "customerId");
        let v = json!({ "$oid": "652f1a9e0000000000000c41" });
        assert_eq!(
            resolve_ref(&normalize_ref_path("productIds.2"), Some(&v), "d", &["products"], None),
            one("d", "products", RefReason::Guessed)
        );
    }
}

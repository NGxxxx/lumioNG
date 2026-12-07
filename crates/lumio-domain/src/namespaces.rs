//! Collection / database name rules and sidebar ordering.
//! Port of `legacy/web/src/lib/domain/namespaces.ts`.

use crate::connuri::string_enum;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

/// One database and the collection names it contains (same JSON as core's `DbInfo`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DbInfo {
    pub name: String,
    pub collections: Vec<String>,
}

string_enum!(
    #[derive(Default)]
    CollectionSortMode { #[default] Default => "default", Asc => "asc", Desc => "desc" }
);

/// Approximation of JS `a.localeCompare(b)` (ICU root collation) without an ICU dependency:
/// case-insensitive first, then lower case before upper case, then code point order.
/// ASSUMPTION: good enough for collection names (ASCII in practice); accents and punctuation do
/// not get ICU's exact weights.
pub fn locale_compare(a: &str, b: &str) -> Ordering {
    let primary = a.to_lowercase().cmp(&b.to_lowercase());
    if primary != Ordering::Equal {
        return primary;
    }
    for (x, y) in a.chars().zip(b.chars()) {
        if x != y {
            match (x.is_lowercase(), y.is_lowercase()) {
                (true, false) => return Ordering::Less,
                (false, true) => return Ordering::Greater,
                _ => return x.cmp(&y),
            }
        }
    }
    a.len().cmp(&b.len())
}

/// Order collection names per the sidebar's sort setting; `Default` keeps server order.
pub fn sort_collection_names(names: &[String], mode: CollectionSortMode) -> Vec<String> {
    let mut sorted = names.to_vec();
    if mode == CollectionSortMode::Default {
        return sorted;
    }
    sorted.sort_by(|a, b| locale_compare(a, b));
    if mode == CollectionSortMode::Desc {
        sorted.reverse();
    }
    sorted
}

/// Returns a message key or `None` for the given collection name.
pub fn validate_collection_name(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        return Some("err_coll_name_empty");
    }
    if name.contains('$') {
        return Some("err_coll_name_dollar");
    }
    if name.starts_with("system.") {
        return Some("err_coll_name_system");
    }
    if name.contains('\0') {
        return Some("err_coll_name_null_char");
    }
    if name.len() > 235 {
        return Some("err_coll_name_too_long");
    }
    None
}

/// Validate a database name against MongoDB rules. Returns a message key or `None`.
pub fn validate_database_name(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        return Some("err_db_name_empty");
    }
    if name.contains(['/', '\\', '.', ' ', '"', '$', '*', '<', '>', ':', '|', '?']) {
        return Some("err_db_name_invalid_chars");
    }
    if name.len() > 63 {
        return Some("err_db_name_too_long");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_collection_name_is_none() {
        assert_eq!(validate_collection_name("users"), None);
        assert_eq!(validate_collection_name("orders_2026"), None);
    }
    #[test]
    fn empty_collection_name() {
        assert_eq!(validate_collection_name(""), Some("err_coll_name_empty"));
    }
    #[test]
    fn collection_name_with_dollar() {
        assert_eq!(validate_collection_name("a$b"), Some("err_coll_name_dollar"));
    }
    #[test]
    fn collection_name_starting_with_system() {
        assert_eq!(validate_collection_name("system.users"), Some("err_coll_name_system"));
    }
    #[test]
    fn collection_name_with_null_byte() {
        assert_eq!(validate_collection_name("a\0b"), Some("err_coll_name_null_char"));
    }

    #[test]
    fn valid_database_name_is_none() {
        assert_eq!(validate_database_name("shop"), None);
    }
    #[test]
    fn empty_database_name() {
        assert_eq!(validate_database_name(""), Some("err_db_name_empty"));
    }
    #[test]
    fn database_name_with_forbidden_chars() {
        for bad in ["a/b", "a.b", "a b", "a$b", "a\"b", "a\\b"] {
            assert_eq!(validate_database_name(bad), Some("err_db_name_invalid_chars"), "{bad}");
        }
    }
    #[test]
    fn database_name_over_63_bytes() {
        assert_eq!(validate_database_name(&"x".repeat(64)), Some("err_db_name_too_long"));
    }
    #[test]
    fn database_name_counts_bytes_not_characters() {
        assert_eq!(validate_database_name(&"é".repeat(32)), Some("err_db_name_too_long"));
    }

    fn names() -> Vec<String> {
        ["zebra", "Apple", "mango"].map(String::from).to_vec()
    }
    #[test]
    fn sort_default_returns_server_order() {
        assert_eq!(sort_collection_names(&names(), CollectionSortMode::Default), names());
    }
    #[test]
    fn sort_asc_is_a_to_z_locale_aware() {
        assert_eq!(sort_collection_names(&names(), CollectionSortMode::Asc), ["Apple", "mango", "zebra"]);
    }
    #[test]
    fn sort_desc_is_z_to_a() {
        assert_eq!(sort_collection_names(&names(), CollectionSortMode::Desc), ["zebra", "mango", "Apple"]);
    }
    #[test]
    fn sort_does_not_mutate_the_input() {
        let input = names();
        sort_collection_names(&input, CollectionSortMode::Asc);
        assert_eq!(input, names());
    }
    // Rust-only: pins the localeCompare approximation.
    #[test]
    fn locale_compare_is_case_insensitive_then_lowercase_first() {
        assert_eq!(locale_compare("apple", "Banana"), Ordering::Less);
        assert_eq!(locale_compare("a", "A"), Ordering::Less);
        assert_eq!(locale_compare("same", "same"), Ordering::Equal);
    }
}

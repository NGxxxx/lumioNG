//! Import Dialog helpers: SQL multi-table target planning, single-target notice, large-file gate.
//! Port of `importPlan.ts`.

/// Mirrors core's SQL import target resolution: a non-blank target collection takes every selected
/// table's rows; a blank one creates one new collection per selected table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqlImportTargetPlan {
    Existing { coll: String },
    New { collections: Vec<String> },
}

pub fn describe_sql_import_targets(selected: &[String], target_coll: Option<&str>) -> SqlImportTargetPlan {
    let trimmed = crate::js::trim(target_coll.unwrap_or(""));
    if trimmed.is_empty() {
        SqlImportTargetPlan::New { collections: selected.to_vec() }
    } else {
        SqlImportTargetPlan::Existing { coll: trimmed.to_string() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportTargetPlan {
    Existing { coll: String },
    New { coll: String },
    /// No target chosen yet (no notice to show).
    Unset,
}

/// Single-target formats (JSON/JSONL/BSON/CSV): blank = unset; an existing name writes into it;
/// any other name creates a new collection. Names are trimmed.
pub fn describe_import_target(target_coll: &str, existing_collections: &[String]) -> ImportTargetPlan {
    let trimmed = crate::js::trim(target_coll);
    if trimmed.is_empty() {
        ImportTargetPlan::Unset
    } else if existing_collections.iter().any(|c| c == trimmed) {
        ImportTargetPlan::Existing { coll: trimmed.to_string() }
    } else {
        ImportTargetPlan::New { coll: trimmed.to_string() }
    }
}

/// A coarse confirm gate before any import starts parsing (not a RAM guarantee).
pub const LARGE_IMPORT_FILE_BYTES: u64 = 200 * 1024 * 1024;

pub fn is_large_import_file(bytes: u64) -> bool {
    bytes > LARGE_IMPORT_FILE_BYTES
}

/// MB with one decimal (JS `toFixed(1)`: halves round up), e.g. `1.5 MB`.
pub fn format_file_size(bytes: u64) -> String {
    const MIB: u128 = 1024 * 1024;
    let tenths = (u128::from(bytes) * 10 + MIB / 2) / MIB;
    format!("{}.{} MB", tenths / 10, tenths % 10)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_non_blank_target_takes_every_selected_table() {
        assert_eq!(describe_sql_import_targets(&v(&["movie"]), Some("films")), SqlImportTargetPlan::Existing { coll: "films".into() });
        assert_eq!(
            describe_sql_import_targets(&v(&["users", "orders"]), Some("films")),
            SqlImportTargetPlan::Existing { coll: "films".into() }
        );
    }
    #[test]
    fn a_blank_target_creates_one_collection_per_table() {
        assert_eq!(describe_sql_import_targets(&v(&["movie"]), None), SqlImportTargetPlan::New { collections: v(&["movie"]) });
        assert_eq!(describe_sql_import_targets(&v(&["users"]), Some("   ")), SqlImportTargetPlan::New { collections: v(&["users"]) });
    }
    #[test]
    fn reflects_a_selection_change() {
        assert_eq!(
            describe_sql_import_targets(&v(&["users", "orders"]), None),
            SqlImportTargetPlan::New { collections: v(&["users", "orders"]) }
        );
    }

    #[test]
    fn exactly_the_threshold_is_not_large() {
        assert!(!is_large_import_file(LARGE_IMPORT_FILE_BYTES));
    }
    #[test]
    fn one_byte_over_is_large() {
        assert!(is_large_import_file(LARGE_IMPORT_FILE_BYTES + 1));
    }

    #[test]
    fn formats_bytes_as_mb_with_one_decimal() {
        assert_eq!(format_file_size(200 * 1024 * 1024), "200.0 MB");
        assert_eq!(format_file_size(1024 * 1024), "1.0 MB");
        assert_eq!(format_file_size(1536 * 1024), "1.5 MB");
    }

    #[test]
    fn blank_input_is_unset() {
        assert_eq!(describe_import_target("", &v(&["users"])), ImportTargetPlan::Unset);
        assert_eq!(describe_import_target("   ", &v(&["users"])), ImportTargetPlan::Unset);
    }
    #[test]
    fn an_existing_name_is_existing() {
        assert_eq!(describe_import_target("users", &v(&["users", "orders"])), ImportTargetPlan::Existing { coll: "users".into() });
    }
    #[test]
    fn an_unknown_name_is_new() {
        assert_eq!(describe_import_target("users_backup", &v(&["users", "orders"])), ImportTargetPlan::New { coll: "users_backup".into() });
    }
    #[test]
    fn trims_before_comparing() {
        assert_eq!(describe_import_target("  users  ", &v(&["users"])), ImportTargetPlan::Existing { coll: "users".into() });
    }
    #[test]
    fn trims_on_the_new_path_too() {
        assert_eq!(describe_import_target("  new_coll  ", &v(&["users"])), ImportTargetPlan::New { coll: "new_coll".into() });
    }
}

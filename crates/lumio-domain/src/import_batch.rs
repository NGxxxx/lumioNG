//! Planning for importing several files at once (multi-select, or a folder such as a `mongodump`
//! database directory): one collection per file, named after the file. Port of `importBatch.ts`.

use crate::namespaces::{locale_compare, validate_collection_name};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportFormat {
    Json,
    Jsonl,
    Bson,
    Csv,
    Sql,
}

/// The extension decides the import flow; anything unrecognised is read as JSON.
pub fn import_format_of(path: &str) -> ImportFormat {
    let p = path.to_lowercase();
    if p.ends_with(".sql") {
        ImportFormat::Sql
    } else if p.ends_with(".csv") {
        ImportFormat::Csv
    } else if p.ends_with(".bson") {
        ImportFormat::Bson
    } else if p.ends_with(".jsonl") {
        ImportFormat::Jsonl
    } else {
        ImportFormat::Json
    }
}

/// Last path component (both `/` and `\` separate).
pub fn file_name_of(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// Length of a batch format extension (`.jsonl|.json|.bson|.csv`, any case) ending `name`.
fn batch_ext_len(name: &str) -> Option<usize> {
    let lower = name.to_lowercase();
    // ASCII-only extensions, so lengths in `lower` and `name` agree at the end.
    [".jsonl", ".json", ".bson", ".csv"].iter().find(|e| lower.ends_with(*e)).map(|e| e.len())
}

/// `orders.bson` → `orders`, `logs.2024.jsonl` → `logs.2024` (only the format extension goes).
pub fn collection_name_from_file(path: &str) -> String {
    let name = file_name_of(path);
    match batch_ext_len(name) {
        Some(n) => name[..name.len() - n].to_string(),
        None => name.to_string(),
    }
}

/// Why a picked file is left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchSkip {
    /// An SQL dump (has its own table picker).
    Sql,
    /// A `.metadata.json` sidecar or `prelude.json` (applied with the data file).
    Metadata,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchPlanEntry {
    pub path: String,
    pub file_name: String,
    pub format: ImportFormat,
    /// Target collection, editable by the user ("" when skipped).
    pub coll: String,
    pub skip: Option<BatchSkip>,
}

/// One entry per picked file: importable ones first, then skipped ones, each group by name.
pub fn plan_import_batch<S: AsRef<str>>(paths: &[S]) -> Vec<BatchPlanEntry> {
    let mut sorted: Vec<&str> = paths.iter().map(AsRef::as_ref).collect();
    sorted.sort_by(|a, b| locale_compare(file_name_of(a), file_name_of(b)));
    let mut out: Vec<BatchPlanEntry> = sorted
        .into_iter()
        .map(|path| {
            let file_name = file_name_of(path);
            let lower = file_name.to_lowercase();
            let format = import_format_of(path);
            let skip = if lower.ends_with(".metadata.json") || lower == "prelude.json" {
                Some(BatchSkip::Metadata)
            } else if format == ImportFormat::Sql {
                Some(BatchSkip::Sql)
            } else if batch_ext_len(&lower).is_some() {
                None
            } else {
                Some(BatchSkip::Unsupported)
            };
            BatchPlanEntry {
                path: path.to_string(),
                file_name: file_name.to_string(),
                format,
                coll: if skip.is_some() { String::new() } else { collection_name_from_file(path) },
                skip,
            }
        })
        .collect();
    out.sort_by_key(|e| e.skip.is_some());
    out
}

/// Per entry: a collection-name error key, `err_coll_name_duplicate` when two files would write
/// into the same collection, or `None`. Skipped entries never have an error.
pub fn batch_target_errors(entries: &[(String, Option<BatchSkip>)]) -> Vec<Option<&'static str>> {
    let names: Vec<&str> = entries.iter().map(|(c, _)| crate::js::trim(c)).collect();
    entries
        .iter()
        .zip(&names)
        .map(|((_, skip), name)| {
            if skip.is_some() {
                return None;
            }
            let dupes = entries.iter().zip(&names).filter(|((_, s), n)| s.is_none() && *n == name).count();
            validate_collection_name(name).or((dupes > 1).then_some("err_coll_name_duplicate"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ImportFormat as F;

    #[test]
    fn maps_the_extension_unknown_reads_as_json() {
        let got: Vec<_> = ["a.SQL", "a.csv", "a.bson", "a.jsonl", "a.json", "a.txt"].map(import_format_of).to_vec();
        assert_eq!(got, [F::Sql, F::Csv, F::Bson, F::Jsonl, F::Json, F::Json]);
    }

    #[test]
    fn drops_the_directory_and_only_the_format_extension() {
        assert_eq!(collection_name_from_file("/dump/shop/orders.bson"), "orders");
        assert_eq!(collection_name_from_file("C:\\data\\logs.2024.JSONL"), "logs.2024");
        assert_eq!(collection_name_from_file("users.csv"), "users");
    }

    #[test]
    fn plans_one_collection_per_data_file_skipped_last() {
        let plan =
            plan_import_batch(&["/d/users.bson", "/d/users.metadata.json", "/d/a.sql", "/d/notes.txt", "/d/events.jsonl", "/d/prelude.json"]);
        let got: Vec<_> = plan.iter().map(|e| (e.file_name.as_str(), e.coll.as_str(), e.skip)).collect();
        assert_eq!(
            got,
            [
                ("events.jsonl", "events", None),
                ("users.bson", "users", None),
                ("a.sql", "", Some(BatchSkip::Sql)),
                ("notes.txt", "", Some(BatchSkip::Unsupported)),
                ("prelude.json", "", Some(BatchSkip::Metadata)),
                ("users.metadata.json", "", Some(BatchSkip::Metadata)),
            ]
        );
    }

    #[test]
    fn flags_invalid_and_duplicate_targets_never_skipped() {
        let e = |c: &str, s| (c.to_string(), s);
        assert_eq!(
            batch_target_errors(&[e("a", None), e(" a ", None), e("", None), e("b", None), e("", Some(BatchSkip::Sql))]),
            [Some("err_coll_name_duplicate"), Some("err_coll_name_duplicate"), Some("err_coll_name_empty"), None, None]
        );
    }
}

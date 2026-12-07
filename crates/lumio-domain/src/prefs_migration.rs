//! One-time move of old settings into the prefs file. Port of `prefsMigration.ts`.
//!
//! The Slint app cannot read the old webview's localStorage, so there is nothing left to import;
//! what still applies is the merge rule and the `__migrated_v1` marker, which 0.6.0 prefs files
//! carry and which must be preserved (and never replayed) by whatever writes prefs.
use std::collections::BTreeMap;

/// Marks a prefs file as already migrated; kept across "reset to default".
pub const MIGRATED_KEY: &str = "__migrated_v1";

/// Keys owned by another component (paraglide's locale), never copied.
const FOREIGN_KEYS: [&str; 1] = ["PARAGLIDE_LOCALE"];

/// Copies every `source` entry the prefs do not already have, then sets the marker. Runs only while
/// `existing` lacks the marker; an unreadable source (`Err`) returns `existing` unmigrated so the
/// next start retries. Returns `(entries, migrated)`.
pub fn migrate_entries<E>(
    source: Result<Vec<(String, String)>, E>,
    existing: &BTreeMap<String, String>,
) -> (BTreeMap<String, String>, bool) {
    if existing.contains_key(MIGRATED_KEY) {
        return (existing.clone(), false);
    }
    let Ok(source) = source else {
        return (existing.clone(), false);
    };
    let mut entries = existing.clone();
    for (k, v) in source {
        if !FOREIGN_KEYS.contains(&k.as_str()) && !entries.contains_key(&k) {
            entries.insert(k, v);
        }
    }
    entries.insert(MIGRATED_KEY.into(), "1".into());
    (entries, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(pairs: &[(&str, &str)]) -> Result<Vec<(String, String)>, ()> {
        Ok(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect())
    }
    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn migrates_once() {
        let ls = [("theme", "latte"), ("lumio.queryHistory.v1", "[1]")];
        let (first, migrated) = migrate_entries(src(&ls), &BTreeMap::new());
        assert!(migrated);
        assert_eq!(first, map(&[("theme", "latte"), ("lumio.queryHistory.v1", "[1]"), (MIGRATED_KEY, "1")]));
        let (second, again) = migrate_entries(src(&ls), &first);
        assert!(!again);
        assert_eq!(second, first);
    }

    #[test]
    fn does_not_overwrite_existing_values() {
        let (entries, _) = migrate_entries(src(&[("theme", "latte"), ("ui-size", "large")]), &map(&[("theme", "mocha")]));
        assert_eq!(entries["theme"], "mocha");
        assert_eq!(entries["ui-size"], "large");
    }

    #[test]
    fn skips_when_already_migrated() {
        let existing = map(&[(MIGRATED_KEY, "1"), ("theme", "mocha")]);
        let (entries, migrated) = migrate_entries(src(&[("theme", "latte"), ("extra", "x")]), &existing);
        assert!(!migrated);
        assert_eq!(entries, existing);
    }

    #[test]
    fn skips_foreign_keys_and_survives_unreadable_source() {
        let (entries, _) = migrate_entries(src(&[("PARAGLIDE_LOCALE", "vi"), ("a", "1")]), &BTreeMap::new());
        assert_eq!(entries, map(&[("a", "1"), (MIGRATED_KEY, "1")]));
        assert_eq!(migrate_entries::<&str>(Err("denied"), &BTreeMap::new()), (BTreeMap::new(), false));
    }
}

//! Audit log screen and settings helpers (the log itself is written by `lumio-core`).
//! Port of `audit.ts`. Entry-list helpers are generic over the entry type through a label accessor,
//! so the core's `AuditEntry` is used as is.
use serde_json::Value;

use crate::namespaces::locale_compare;

/// Which environments are audited; mirrors the core's `AuditScope`. PROD only by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditScope {
    Prod,
    StagingProd,
    All,
}

impl AuditScope {
    pub fn as_str(self) -> &'static str {
        match self {
            AuditScope::Prod => "prod",
            AuditScope::StagingProd => "staging_prod",
            AuditScope::All => "all",
        }
    }
}

pub const AUDIT_SCOPES: [AuditScope; 3] = [AuditScope::Prod, AuditScope::StagingProd, AuditScope::All];
pub const DEFAULT_AUDIT_SCOPE: AuditScope = AuditScope::Prod;

pub fn parse_audit_scope(raw: Option<&str>) -> AuditScope {
    AUDIT_SCOPES.into_iter().find(|s| Some(s.as_str()) == raw).unwrap_or(DEFAULT_AUDIT_SCOPE)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditRange {
    Day,
    Week,
    Month,
    All,
}

impl AuditRange {
    pub fn as_str(self) -> &'static str {
        match self {
            AuditRange::Day => "24h",
            AuditRange::Week => "7d",
            AuditRange::Month => "30d",
            AuditRange::All => "all",
        }
    }
}

pub const AUDIT_RANGES: [AuditRange; 4] = [AuditRange::Day, AuditRange::Week, AuditRange::Month, AuditRange::All];
const DAY_MS: i64 = 86_400_000;

/// `(from, to)` epoch-millis bounds for a range ending at `now`.
pub fn range_bounds(range: AuditRange, now: i64) -> (i64, i64) {
    match range {
        AuditRange::Day => (now - DAY_MS, now),
        AuditRange::Week => (now - 7 * DAY_MS, now),
        AuditRange::Month => (now - 30 * DAY_MS, now),
        AuditRange::All => (0, now),
    }
}

/// Distinct non-empty connection labels in the entries, sorted.
pub fn connection_labels<T>(entries: &[T], label: impl Fn(&T) -> &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in entries {
        let l = label(e);
        if !l.is_empty() && !out.iter().any(|x| x == l) {
            out.push(l.to_string());
        }
    }
    out.sort_by(|a, b| locale_compare(a, b));
    out
}

/// Entries of one connection label (`""` = all).
pub fn filter_by_connection<'a, T>(entries: &'a [T], wanted: &str, label: impl Fn(&T) -> &str) -> Vec<&'a T> {
    entries.iter().filter(|e| wanted.is_empty() || label(e) == wanted).collect()
}

/// Compact one-line text of a redacted filter for the table.
pub fn filter_text(f: Option<&Value>) -> String {
    match f {
        None | Some(Value::Null) => String::new(),
        Some(v) => crate::js_compat::stringify(v),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn scope_defaults_to_prod() {
        assert_eq!(parse_audit_scope(None), AuditScope::Prod);
        assert_eq!(parse_audit_scope(Some("everything")), AuditScope::Prod);
        assert_eq!(parse_audit_scope(Some("staging_prod")), AuditScope::StagingProd);
        assert_eq!(parse_audit_scope(Some("all")), AuditScope::All);
    }

    #[test]
    fn range_bounds_end_now() {
        assert_eq!(range_bounds(AuditRange::Day, 100_000_000), (100_000_000 - 86_400_000, 100_000_000));
        assert_eq!(range_bounds(AuditRange::All, 5), (0, 5));
        assert_eq!(range_bounds(AuditRange::Week, 8 * 86_400_000).0, 86_400_000);
    }

    #[test]
    fn labels_and_filtering() {
        let list = ["B", "A", "B", ""];
        fn label<'a>(s: &'a &str) -> &'a str {
            s
        }
        assert_eq!(connection_labels(&list, label), ["A", "B"]);
        assert_eq!(filter_by_connection(&list, "B", label).len(), 2);
        assert_eq!(filter_by_connection(&list, "", label).len(), 4);
    }

    #[test]
    fn filter_rendering() {
        assert_eq!(filter_text(Some(&json!({ "a": "<str:3>" }))), "{\"a\":\"<str:3>\"}");
        assert_eq!(filter_text(Some(&Value::Null)), "");
    }
}

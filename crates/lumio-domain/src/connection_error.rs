//! Recognizes common raw MongoDB driver errors so the UI can show a short, actionable, localized
//! message. Port of `legacy/web/src/lib/domain/connectionError.ts`.
//!
//! Note: Rust `regex` case-insensitivity is Unicode-aware where JS (no `u` flag) is not; it only
//! differs for exotic letters (e.g. KELVIN SIGN matching `k`), irrelevant for driver messages.

use crate::js::{trim_end, utf16_len};
use regex::Regex;
use std::sync::LazyLock;

const MAX_FALLBACK_LENGTH: usize = 200;

/// A message key (resolved by the caller) plus its params.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FriendlyError {
    pub key: &'static str,
    pub params: Vec<(&'static str, String)>,
}

impl FriendlyError {
    pub fn new(key: &'static str) -> Self {
        FriendlyError { key, params: Vec::new() }
    }
    fn with(key: &'static str, name: &'static str, value: &str) -> Self {
        FriendlyError { key, params: vec![(name, value.to_string())] }
    }
}

fn re(p: &str) -> Regex {
    Regex::new(p).expect("static regex")
}

static DUP_KEY_INDEX: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)E11000 duplicate key error collection: \S+ index: (\S+)"));
static DUP_KEY: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)E11000 duplicate key"));
static VALIDATION: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)document failed validation"));
static PLAINTEXT: LazyLock<Regex> = LazyLock::new(|| re(r"csfle_plaintext_required:(\S+)"));
static UNAUTHORIZED: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)not authorized on (\S+) to execute"));
static REFUSED: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)connection refused|actively refused|os error 111(?-u:\b)|os error 10061(?-u:\b)"));
static TLS: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)invalid peer certificate|certificate verify|tls handshake|InvalidContentType|ssl routines"));
static SELECTION: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)server selection timeout|no available servers"));
static ATLAS: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\.mongodb\.net(?-u:\b)"));
static AUTH: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)authentication failed|bad auth"));
static DNS: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)failed to lookup address|no such host|getaddrinfo"));

/// The friendly message for a raw error string (`Kind: message`), or `None` when it isn't recognized.
pub fn classify_error(raw: &str) -> Option<FriendlyError> {
    // Query errors first: their text embeds user names (collections, values) that could trip the patterns below.
    if let Some(c) = DUP_KEY_INDEX.captures(raw) {
        return Some(FriendlyError::with("err_dup_key_index", "index", &c[1]));
    }
    if DUP_KEY.is_match(raw) {
        return Some(FriendlyError::new("err_dup_key"));
    }
    if VALIDATION.is_match(raw) {
        return Some(FriendlyError::new("err_validation_failed"));
    }
    if let Some(c) = PLAINTEXT.captures(raw) {
        return Some(FriendlyError::with("err_csfle_plaintext_required", "paths", &c[1]));
    }
    if let Some(c) = UNAUTHORIZED.captures(raw) {
        return Some(FriendlyError::with("err_not_authorized", "db", &c[1]));
    }
    if REFUSED.is_match(raw) {
        return Some(FriendlyError::new("err_conn_refused"));
    }
    if TLS.is_match(raw) {
        return Some(FriendlyError::new("err_conn_tls"));
    }
    if SELECTION.is_match(raw) {
        return Some(FriendlyError::new(if ATLAS.is_match(raw) { "err_conn_atlas_unreachable" } else { "err_conn_unreachable" }));
    }
    if AUTH.is_match(raw) {
        return Some(FriendlyError::new("err_auth_failed"));
    }
    if DNS.is_match(raw) {
        return Some(FriendlyError::new("err_conn_dns"));
    }
    None
}

/// Shortens an unrecognized message so a topology dump can't blow out the layout.
/// Lengths are UTF-16 code units like JS; the cut never splits a character (JS could split a
/// surrogate pair).
pub fn truncate_error(raw: &str) -> String {
    if utf16_len(raw) <= MAX_FALLBACK_LENGTH {
        return raw.to_string();
    }
    let mut units = 0;
    let mut end = 0;
    for (i, c) in raw.char_indices() {
        if units + c.len_utf16() > MAX_FALLBACK_LENGTH {
            break;
        }
        units += c.len_utf16();
        end = i + c.len_utf8();
    }
    format!("{}…", trim_end(&raw[..end]))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOPOLOGY_ERROR: &str = r#"Query: Server selection timeout: No available servers. Topology: { Type: ReplicaSetNoPrimary, Set Name: atlas-10ylrw-shard-0, Max Set Version: 212, Max Election ID: 7fffffff0000000000000266, Servers: [ { Address: ac-ggoq9kd-shard-00-01.cr1s8rl.mongodb.net:27017, Type: Unknown, Error: Kind: I/O error: An existing connection was forcibly closed by the remote host. (os error 10054), labels: {"SystemOverloadedError", "RetryableError"}, source: None, server response: None }, ... ] }"#;

    fn key(raw: &str) -> Option<FriendlyError> {
        classify_error(raw)
    }
    fn k(k: &'static str) -> Option<FriendlyError> {
        Some(FriendlyError::new(k))
    }

    #[test]
    fn an_unreachable_atlas_cluster_points_at_the_ip_access_list() {
        assert_eq!(key(TOPOLOGY_ERROR), k("err_conn_atlas_unreachable"));
    }
    #[test]
    fn other_server_selection_timeouts_are_cant_reach_the_server() {
        assert_eq!(
            key("Query: Server selection timeout: No available servers. Topology: { Type: Unknown, Servers: [ { Address: db.local:27017 } ] }"),
            k("err_conn_unreachable")
        );
    }
    #[test]
    fn a_refused_connection_says_nothing_is_listening() {
        assert_eq!(key("Connection: Kind: I/O error: Connection refused (os error 111)"), k("err_conn_refused"));
        assert_eq!(
            key("Query: Server selection timeout: ... Error: Kind: I/O error: No connection could be made because the target machine actively refused it. (os error 10061)"),
            k("err_conn_refused")
        );
    }
    #[test]
    fn tls_certificate_failures() {
        assert_eq!(key("Connection: Kind: I/O error: invalid peer certificate: UnknownIssuer"), k("err_conn_tls"));
        assert_eq!(key("Connection: Kind: I/O error: received corrupt message of type InvalidContentType"), k("err_conn_tls"));
    }
    #[test]
    fn authentication_failures_both_driver_phrasings() {
        assert_eq!(key("Query: Authentication failed."), k("err_auth_failed"));
        assert_eq!(key("Connection: Kind: Authentication error: bad auth : authentication failed"), k("err_auth_failed"));
    }
    #[test]
    fn dns_host_lookup_failures() {
        assert_eq!(key("Connection: Kind: I/O error: failed to lookup address information: No such host is known."), k("err_conn_dns"));
    }
    #[test]
    fn missing_privileges_name_the_database() {
        assert_eq!(
            key("Query: Command failed: not authorized on admin to execute command { serverStatus: 1 }"),
            Some(FriendlyError::with("err_not_authorized", "db", "admin"))
        );
    }
    #[test]
    fn duplicate_keys_with_and_without_a_parseable_index_name() {
        assert_eq!(
            key(r#"Query: E11000 duplicate key error collection: mydb.users index: email_1 dup key: { email: "a@b.com" }"#),
            Some(FriendlyError::with("err_dup_key_index", "index", "email_1"))
        );
        assert_eq!(key("Query: E11000 duplicate key error, something unusual"), k("err_dup_key"));
    }
    #[test]
    fn a_duplicate_key_in_a_collection_whose_name_looks_like_a_tls_term_is_still_a_duplicate_key() {
        assert_eq!(
            key("Query: E11000 duplicate key error collection: app.certificates index: serial_1 dup key: { serial: 1 }"),
            Some(FriendlyError::with("err_dup_key_index", "index", "serial_1"))
        );
    }
    #[test]
    fn document_validation_failures() {
        assert_eq!(key("Query: Document failed validation"), k("err_validation_failed"));
    }
    #[test]
    fn anything_else_is_unrecognized() {
        assert_eq!(key("Query: Some totally new driver error we've never seen before."), None);
        assert_eq!(key("Connection: refused"), None);
    }

    // describe("truncateError")
    #[test]
    fn cuts_a_long_message_so_it_cant_blow_out_the_layout() {
        let out = truncate_error(&format!("Query: {}", "x".repeat(400)));
        assert!(utf16_len(&out) <= 201);
        assert!(out.ends_with('…'));
    }
    #[test]
    fn passes_a_short_message_through() {
        assert_eq!(truncate_error("Connection: refused"), "Connection: refused");
    }
}

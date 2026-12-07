//! Built-in MCP server helpers: settings validation, token formatting, and the copy-paste snippets
//! that register it with each AI client. Port of `mcp.ts`. Randomness for tokens is supplied by
//! the caller (this crate has no RNG).
use serde_json::{json, Value};

use crate::js::trim;
use crate::js_compat::stringify_pretty;

/// Unassigned by IANA and unlikely to clash with a dev server.
pub const DEFAULT_MCP_PORT: u16 = 7737;
pub const MCP_SERVER_NAME: &str = "lumiong";
/// Matches the core's minimum.
pub const MIN_TOKEN_LEN: usize = 16;
pub const MAX_ACTIVITY: usize = 50;

/// Per-connection sharing with MCP clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpAccess {
    Off,
    Read,
    Write,
}

impl McpAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            McpAccess::Off => "off",
            McpAccess::Read => "read",
            McpAccess::Write => "write",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        MCP_ACCESS_LEVELS.into_iter().find(|a| a.as_str() == s)
    }
}

pub const MCP_ACCESS_LEVELS: [McpAccess; 3] = [McpAccess::Off, McpAccess::Read, McpAccess::Write];
pub const DEFAULT_MCP_ACCESS: McpAccess = McpAccess::Read;

/// Field-name patterns whose values MCP redacts by default (`*` is a wildcard). Mirrors the core's
/// `DEFAULT_REDACT_FIELDS`.
pub const DEFAULT_REDACT_FIELDS: [&str; 8] = ["*password*", "*passwd*", "*secret*", "*token*", "*apikey*", "*api_key*", "*cardnumber*", "ssn"];

fn defaults() -> Vec<String> {
    DEFAULT_REDACT_FIELDS.iter().map(|s| s.to_string()).collect()
}

/// A stored or typed access level made valid: unknown → read, and PROD can never be write.
pub fn clamp_mcp_access(environment: &str, access: Option<&str>) -> McpAccess {
    let a = access.and_then(McpAccess::parse).unwrap_or(DEFAULT_MCP_ACCESS);
    if a == McpAccess::Write && environment == "prod" {
        McpAccess::Read
    } else {
        a
    }
}

/// The redaction list from its stored JSON array; missing or malformed gives the defaults.
pub fn parse_redact_fields(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw else { return defaults() };
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Array(a)) if a.iter().all(Value::is_string) => clean_fields(a.iter().filter_map(Value::as_str)),
        _ => defaults(),
    }
}

/// Trimmed, non-empty, de-duplicated (case-insensitively) field names.
pub fn clean_fields<'a>(fields: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for f in fields {
        let t = trim(f);
        if !t.is_empty() && seen.insert(t.to_lowercase()) {
            out.push(t.to_string());
        }
    }
    out
}

/// Text typed in the settings box (commas or new lines) → field list.
pub fn fields_from_text(text: &str) -> Vec<String> {
    clean_fields(text.split([',', '\n']))
}

pub fn fields_to_text<S: AsRef<str>>(fields: &[S]) -> String {
    fields.iter().map(AsRef::as_ref).collect::<Vec<_>>().join(", ")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpSession {
    pub id: String,
    pub label: String,
    pub environment: String,
    pub read_only: bool,
    pub access: McpAccess,
}

#[derive(Debug, Clone, PartialEq)]
pub struct McpActivity {
    pub tool: String,
    pub connection: Option<String>,
    pub ok: bool,
    pub ms: f64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnippetKind {
    Shell,
    Json,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpSnippet {
    /// `"claude-code"`, `"claude-desktop"`, `"cursor"`, `"vscode"`.
    pub id: &'static str,
    pub label: &'static str,
    pub kind: SnippetKind,
    pub text: String,
}

/// Ports 1024..=65535 (JS also rejected non-integers; `u32` input makes that a type guarantee).
pub fn is_valid_port(n: u32) -> bool {
    (1024..=65535).contains(&n)
}

/// 48 hex chars from 24 random bytes supplied by the caller (OS CSPRNG).
pub fn generate_token(bytes: [u8; 24]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn is_valid_token(t: &str) -> bool {
    let t = trim(t);
    t.chars().count() >= MIN_TOKEN_LEN && !t.chars().any(crate::js::is_js_whitespace)
}

pub fn endpoint_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/mcp")
}

/// Registration snippets for the common MCP clients. Claude Desktop only speaks stdio, so it goes
/// through the `mcp-remote` bridge (the header is passed via env to survive Windows arg quoting).
pub fn client_snippets(port: u16, token: &str) -> Vec<McpSnippet> {
    let url = endpoint_url(port);
    let auth = format!("Bearer {token}");
    let name = MCP_SERVER_NAME;
    vec![
        McpSnippet {
            id: "claude-code",
            label: "Claude Code",
            kind: SnippetKind::Shell,
            text: format!("claude mcp add --transport http {name} {url} --header \"Authorization: {auth}\""),
        },
        McpSnippet {
            id: "claude-desktop",
            label: "Claude Desktop",
            kind: SnippetKind::Json,
            text: stringify_pretty(&json!({ "mcpServers": { name: {
                "command": "npx",
                "args": ["-y", "mcp-remote", url, "--header", "Authorization:${LUMIO_AUTH}"],
                "env": { "LUMIO_AUTH": auth }
            } } })),
        },
        McpSnippet {
            id: "cursor",
            label: "Cursor",
            kind: SnippetKind::Json,
            text: stringify_pretty(&json!({ "mcpServers": { name: { "url": url, "headers": { "Authorization": auth } } } })),
        },
        McpSnippet {
            id: "vscode",
            label: "VS Code",
            kind: SnippetKind::Json,
            text: stringify_pretty(&json!({ "servers": { name: { "type": "http", "url": url, "headers": { "Authorization": auth } } } })),
        },
    ]
}

/// A session as the app knows it, for [`exposed_sessions`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionView<'a> {
    pub id: &'a str,
    pub label: &'a str,
    /// `"connected"`, `"degraded"`, `"error"`…
    pub status: &'a str,
    pub environment: &'a str,
    pub read_only: bool,
    pub mcp_access: Option<McpAccess>,
}

/// The connections MCP may see: connected sessions whose access is not off.
pub fn exposed_sessions(sessions: &[SessionView]) -> Vec<McpSession> {
    sessions
        .iter()
        .filter(|s| matches!(s.status, "connected" | "degraded") && s.mcp_access != Some(McpAccess::Off))
        .map(|s| McpSession {
            id: s.id.into(),
            label: s.label.into(),
            environment: s.environment.into(),
            read_only: s.read_only,
            access: clamp_mcp_access(s.environment, s.mcp_access.map(McpAccess::as_str)),
        })
        .collect()
}

/// Newest first, bounded to `max`.
pub fn push_activity(list: &[McpActivity], a: McpActivity, max: usize) -> Vec<McpActivity> {
    std::iter::once(a).chain(list.iter().cloned()).take(max).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports() {
        assert!(is_valid_port(7737));
        assert!(!is_valid_port(80));
        assert!(!is_valid_port(70000));
    }

    #[test]
    fn tokens() {
        let t = generate_token([171; 24]);
        assert_eq!(t, "ab".repeat(24));
        assert!(is_valid_token(&t));
        assert_ne!(generate_token([1; 24]), generate_token([2; 24]));
    }

    #[test]
    fn rejects_short_or_spaced_tokens() {
        assert!(!is_valid_token("short"));
        assert!(!is_valid_token("has space in the middle!!"));
        assert!(is_valid_token("  0123456789abcdef  "));
    }

    #[test]
    fn endpoint_and_snippets() {
        assert_eq!(endpoint_url(7737), "http://127.0.0.1:7737/mcp");
        let snippets = client_snippets(7737, "tok123");
        assert_eq!(snippets.iter().map(|s| s.id).collect::<Vec<_>>(), ["claude-code", "claude-desktop", "cursor", "vscode"]);
        for s in &snippets {
            assert!(s.text.contains("http://127.0.0.1:7737/mcp"));
            assert!(s.text.contains("Bearer tok123"));
            if s.kind == SnippetKind::Json {
                assert!(serde_json::from_str::<Value>(&s.text).is_ok());
            }
        }
        assert_eq!(
            snippets[0].text,
            "claude mcp add --transport http lumiong http://127.0.0.1:7737/mcp --header \"Authorization: Bearer tok123\""
        );
        assert_eq!(serde_json::from_str::<Value>(&snippets[3].text).unwrap()["servers"]["lumiong"]["type"], "http");
    }

    fn sv<'a>(id: &'a str, label: &'a str, status: &'a str, env: &'a str, access: Option<McpAccess>) -> SessionView<'a> {
        SessionView { id, label, status, environment: env, read_only: false, mcp_access: access }
    }

    #[test]
    fn exposes_only_connected() {
        let out = exposed_sessions(&[sv("a", "Local", "connected", "dev", None), sv("b", "Down", "error", "", None)]);
        assert_eq!(
            out,
            vec![McpSession { id: "a".into(), label: "Local".into(), environment: "dev".into(), read_only: false, access: McpAccess::Read }]
        );
    }

    #[test]
    fn off_connections_are_not_listed() {
        let out = exposed_sessions(&[
            sv("a", "Hidden", "connected", "dev", Some(McpAccess::Off)),
            sv("b", "Shared", "connected", "dev", Some(McpAccess::Write)),
        ]);
        assert_eq!(out.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["b"]);
        assert_eq!(out[0].access, McpAccess::Write);
    }

    #[test]
    fn prod_cannot_be_set_to_write() {
        assert_eq!(clamp_mcp_access("prod", Some("write")), McpAccess::Read);
        assert_eq!(clamp_mcp_access("staging", Some("write")), McpAccess::Write);
        assert_eq!(clamp_mcp_access("prod", Some("off")), McpAccess::Off);
        assert_eq!(clamp_mcp_access("dev", None), McpAccess::Read);
        assert_eq!(clamp_mcp_access("dev", Some("bogus")), McpAccess::Read);
        let out = exposed_sessions(&[sv("a", "P", "connected", "prod", Some(McpAccess::Write))]);
        assert_eq!(out[0].access, McpAccess::Read);
    }

    #[test]
    fn redaction_list_from_prefs() {
        assert_eq!(parse_redact_fields(None), defaults());
        assert_eq!(parse_redact_fields(Some("not json")), defaults());
        assert_eq!(parse_redact_fields(Some("{\"a\":1}")), defaults());
        assert_eq!(parse_redact_fields(Some("[\" iban \",\"IBAN\",\"\",  \"pin\"]")), ["iban", "pin"]);
        assert!(parse_redact_fields(Some("[]")).is_empty());
        assert_eq!(fields_from_text("a, b\nA ,,c"), ["a", "b", "c"]);
    }

    #[test]
    fn activity_newest_first_bounded() {
        let a = |tool: String| McpActivity { tool, connection: None, ok: true, ms: 1.0, error: None };
        let mut list = vec![];
        for i in 0..MAX_ACTIVITY + 5 {
            list = push_activity(&list, a(format!("t{i}")), MAX_ACTIVITY);
        }
        assert_eq!(list.len(), MAX_ACTIVITY);
        assert_eq!(list[0].tool, format!("t{}", MAX_ACTIVITY + 4));
    }
}

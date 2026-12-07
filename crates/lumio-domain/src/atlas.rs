//! Atlas helpers: host detection, Atlas Search index definitions and the Admin API browser's
//! cluster rows. Port of `atlas.ts`.
use std::sync::LazyLock;

use regex::{Regex, RegexBuilder};
use serde_json::{json, Value};

use crate::js::trim;
use crate::js_compat::stringify_pretty;
use crate::json_util::parse_obj_opt;

const ATLAS_SUFFIX: &str = ".mongodb.net";

/// Whether `host` (optionally with a port) is an Atlas node: `*.mongodb.net`, never `mongodb.net`
/// itself or a look-alike.
pub fn is_atlas_host(host: &str) -> bool {
    let mut h = trim(host).to_lowercase();
    if let Some(i) = h.rfind(':') {
        if i + 1 < h.len() && h[i + 1..].bytes().all(|b| b.is_ascii_digit()) {
            h.truncate(i);
        }
    }
    let h = h.strip_suffix('.').unwrap_or(&h);
    h.len() > ATLAS_SUFFIX.len() && h.ends_with(ATLAS_SUFFIX)
}

static URI_HOSTS: LazyLock<Regex> = LazyLock::new(|| {
    RegexBuilder::new(r"^mongodb(?:\+srv)?://(?:[^/?#]*@)?([^/?#]+)").case_insensitive(true).build().unwrap()
});

/// Whether any host of a `mongodb://` / `mongodb+srv://` string is an Atlas host.
pub fn is_atlas_uri(uri: Option<&str>) -> bool {
    URI_HOSTS.captures(trim(uri.unwrap_or(""))).is_some_and(|c| c[1].split(',').any(is_atlas_host))
}

static SEARCH_UNSUPPORTED: LazyLock<Regex> = LazyLock::new(|| {
    RegexBuilder::new(
        r"requires additional configuration|\$listSearchIndexes|Atlas Search|CommandNotSupported|command not supported|no such command:?\s*'?(?:createSearchIndexes|updateSearchIndex|dropSearchIndex|listSearchIndexes)",
    )
    .case_insensitive(true)
    .build()
    .unwrap()
});

/// The error a server that is not Atlas gives for search index commands.
pub fn is_search_unsupported(message: &str) -> bool {
    SEARCH_UNSUPPORTED.is_match(message)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchIndexType {
    Search,
    VectorSearch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchDefinitionProblem {
    Empty,
    Json,
    Object,
    SearchMappings,
    VectorFields,
}

/// Why `text` cannot be an index definition of `ty`, or `None` when it can.
pub fn validate_search_definition(text: &str, ty: SearchIndexType) -> Option<SearchDefinitionProblem> {
    use SearchDefinitionProblem as P;
    if trim(text).is_empty() {
        return Some(P::Empty);
    }
    let v: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(_) => return Some(P::Json),
    };
    let Value::Object(d) = v else {
        return Some(P::Object);
    };
    if d.is_empty() {
        return Some(P::Empty);
    }
    match ty {
        SearchIndexType::VectorSearch => {
            (!d.get("fields").and_then(Value::as_array).is_some_and(|a| !a.is_empty())).then_some(P::VectorFields)
        }
        SearchIndexType::Search => (!d.get("mappings").is_some_and(|m| m.is_object() || m.is_array())).then_some(P::SearchMappings),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchTemplate {
    /// `"dynamic"`, `"static"` or `"vector"`.
    pub id: &'static str,
    pub ty: SearchIndexType,
    pub definition: String,
}

/// Starting points for the definition editor.
pub fn search_templates() -> Vec<SearchTemplate> {
    vec![
        SearchTemplate { id: "dynamic", ty: SearchIndexType::Search, definition: stringify_pretty(&json!({ "mappings": { "dynamic": true } })) },
        SearchTemplate {
            id: "static",
            ty: SearchIndexType::Search,
            definition: stringify_pretty(
                &json!({ "mappings": { "dynamic": false, "fields": { "title": { "type": "string" }, "tags": { "type": "stringFacet" } } } }),
            ),
        },
        SearchTemplate {
            id: "vector",
            ty: SearchIndexType::VectorSearch,
            definition: stringify_pretty(
                &json!({ "fields": [{ "type": "vector", "path": "embedding", "numDimensions": 1536, "similarity": "cosine" }] }),
            ),
        },
    ]
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchIndexRow {
    pub name: String,
    /// `"search"`, `"vectorSearch"` or whatever the server reports.
    pub ty: String,
    pub status: String,
    pub queryable: bool,
    /// Pretty JSON of the latest definition.
    pub definition: String,
}

/// Rows from `$listSearchIndexes` documents (ExtJSON strings); documents without a name are skipped.
pub fn parse_search_index_list<S: AsRef<str>>(raw: &[S]) -> Vec<SearchIndexRow> {
    raw.iter()
        .filter_map(|s| {
            let d = parse_obj_opt(s.as_ref())?;
            let name = d.get("name").and_then(Value::as_str).filter(|n| !n.is_empty())?.to_string();
            let s = |k: &str| d.get(k).and_then(Value::as_str).map(String::from);
            let def = [d.get("latestDefinition"), d.get("definition")]
                .into_iter()
                .flatten()
                .find(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| json!({}));
            Some(SearchIndexRow {
                name,
                ty: s("type").unwrap_or_else(|| "search".into()),
                status: s("status").unwrap_or_default(),
                queryable: d.get("queryable") == Some(&Value::Bool(true)),
                definition: stringify_pretty(&def),
            })
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtlasProject {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtlasCluster {
    pub name: String,
    pub state: String,
    pub cluster_type: String,
    pub mongo_version: String,
    pub srv: Option<String>,
    pub standard: Option<String>,
    pub private_srv: Option<String>,
}

/// The connection string to prefill the form with: SRV when Atlas published one.
pub fn cluster_uri(c: &AtlasCluster) -> Option<&str> {
    c.srv.as_deref().or(c.standard.as_deref())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClusterStatus {
    Ready,
    NoConnection,
}

pub fn cluster_status(c: &AtlasCluster) -> ClusterStatus {
    if cluster_uri(c).is_some_and(|u| !u.is_empty()) {
        ClusterStatus::Ready
    } else {
        ClusterStatus::NoConnection
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atlas_hosts() {
        assert!(is_atlas_host("cluster0.ab1cd.mongodb.net"));
        assert!(is_atlas_host("Cluster0-shard-00-01.AB1CD.MONGODB.NET:27017"));
        assert!(is_atlas_host("cluster0-pri.ab1cd.mongodb.net."));
        assert!(!is_atlas_host("mongodb.net"));
        assert!(!is_atlas_host("evilmongodb.net"));
        assert!(!is_atlas_host("cluster0.mongodb.net.evil.com"));
        assert!(!is_atlas_host("localhost"));
        assert!(!is_atlas_host(""));
    }

    #[test]
    fn atlas_uris() {
        assert!(is_atlas_uri(Some("mongodb+srv://u:p%40ss@cluster0.ab1cd.mongodb.net/db?retryWrites=true")));
        assert!(is_atlas_uri(Some("mongodb://a.mongodb.net:27017,b.mongodb.net:27017/?ssl=true")));
        assert!(!is_atlas_uri(Some("mongodb://localhost:27017/?directConnection=true")));
        assert!(!is_atlas_uri(Some("mongodb://u:x@host.mongodb.net.example.com/db")));
        assert!(!is_atlas_uri(Some("not a uri")));
        assert!(!is_atlas_uri(None));
    }

    #[test]
    fn search_unsupported_errors() {
        assert!(is_search_unsupported(
            "Query: Using Atlas Search Database Commands and the $listSearchIndexes aggregation stage requires additional configuration."
        ));
        assert!(is_search_unsupported("Query error: Unrecognized pipeline stage name: '$listSearchIndexes'"));
        assert!(is_search_unsupported("no such command: 'createSearchIndexes'"));
        assert!(is_search_unsupported("Query error: Command not supported (CommandNotSupported)"));
        assert!(!is_search_unsupported("Query: not authorized on db"));
    }

    #[test]
    fn definition_validation() {
        use SearchDefinitionProblem as P;
        let s = SearchIndexType::Search;
        let v = SearchIndexType::VectorSearch;
        assert_eq!(validate_search_definition("{\"mappings\":{\"dynamic\":true}}", s), None);
        assert_eq!(validate_search_definition("", s), Some(P::Empty));
        assert_eq!(validate_search_definition("{", s), Some(P::Json));
        assert_eq!(validate_search_definition("[1]", s), Some(P::Object));
        assert_eq!(validate_search_definition("{}", s), Some(P::Empty));
        assert_eq!(
            validate_search_definition("{\"fields\":[{\"type\":\"vector\",\"path\":\"e\",\"numDimensions\":3,\"similarity\":\"cosine\"}]}", v),
            None
        );
        assert_eq!(validate_search_definition("{\"mappings\":{\"dynamic\":true}}", v), Some(P::VectorFields));
        assert_eq!(validate_search_definition("{\"fields\":[]}", v), Some(P::VectorFields));
        assert_eq!(validate_search_definition("{\"analyzer\":\"lucene.standard\"}", s), Some(P::SearchMappings));
    }

    #[test]
    fn templates_are_valid() {
        let ts = search_templates();
        for t in &ts {
            assert_eq!(validate_search_definition(&t.definition, t.ty), None, "{}", t.id);
        }
        let ids: Vec<_> = ts.iter().map(|t| t.id).collect();
        assert!(ids.contains(&"dynamic") && ids.contains(&"vector"));
    }

    #[test]
    fn search_index_list() {
        let rows = parse_search_index_list(&[
            json!({ "id": "1", "name": "default", "type": "search", "status": "READY", "queryable": true, "latestDefinition": { "mappings": { "dynamic": true } } }).to_string(),
            json!({ "name": "vec", "type": "vectorSearch", "status": "BUILDING", "queryable": false, "latestDefinition": { "fields": [] } }).to_string(),
            json!({ "name": "old", "definition": { "mappings": { "dynamic": false } } }).to_string(),
        ]);
        let summary: Vec<_> = rows.iter().map(|r| (r.name.as_str(), r.ty.as_str(), r.status.as_str(), r.queryable)).collect();
        assert_eq!(summary, [("default", "search", "READY", true), ("vec", "vectorSearch", "BUILDING", false), ("old", "search", "", false)]);
        assert_eq!(serde_json::from_str::<Value>(&rows[0].definition).unwrap(), json!({ "mappings": { "dynamic": true } }));
        assert_eq!(serde_json::from_str::<Value>(&rows[2].definition).unwrap(), json!({ "mappings": { "dynamic": false } }));
        assert!(parse_search_index_list(&[json!({ "status": "READY" }).to_string()]).is_empty());
    }

    fn base() -> AtlasCluster {
        AtlasCluster {
            name: "C0".into(),
            state: "IDLE".into(),
            cluster_type: "REPLICASET".into(),
            mongo_version: "7.0".into(),
            srv: Some("mongodb+srv://c0.ab.mongodb.net".into()),
            standard: Some("mongodb://h1:27017,h2:27017/?ssl=true".into()),
            private_srv: None,
        }
    }

    #[test]
    fn cluster_uris() {
        assert_eq!(cluster_uri(&base()), Some("mongodb+srv://c0.ab.mongodb.net"));
        assert_eq!(cluster_uri(&AtlasCluster { srv: None, ..base() }), Some("mongodb://h1:27017,h2:27017/?ssl=true"));
        assert_eq!(cluster_uri(&AtlasCluster { srv: None, standard: None, ..base() }), None);
    }

    #[test]
    fn cluster_statuses() {
        assert_eq!(cluster_status(&base()), ClusterStatus::Ready);
        assert_eq!(cluster_status(&AtlasCluster { srv: None, standard: None, ..base() }), ClusterStatus::NoConnection);
    }
}

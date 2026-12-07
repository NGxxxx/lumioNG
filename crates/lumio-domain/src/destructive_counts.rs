//! Counts shown before dropping / truncating (feeds the destructive-action gate). The pure half of
//! `stores/destructiveCounts.ts`: reading the `collStats` / `dbStats` replies (the I/O stays in the
//! app). Reads only the fields it needs instead of porting all of `stats.ts`.

use serde_json::{Map, Value};

use crate::extjson::num_from_ext;

/// What the gate shows: documents, plus data size (collection) or collection count (database).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CountResult {
    pub count: f64,
    pub bytes: Option<f64>,
    pub collections: Option<f64>,
}

/// Why no count could be read; the gate then escalates (as 0.6.0's thrown error did).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CountError {
    Malformed,
    NoCount,
}

fn parse(text: &str) -> Result<Map<String, Value>, CountError> {
    serde_json::from_str(text).map_err(|_| CountError::Malformed)
}

/// Documents + data size of one collection, from a `collStats` reply (ExtJSON text).
pub fn count_from_coll_stats(text: &str) -> Result<CountResult, CountError> {
    let d = parse(text)?;
    let count = d.get("count").and_then(num_from_ext).ok_or(CountError::NoCount)?;
    Ok(CountResult { count, bytes: d.get("size").and_then(num_from_ext), collections: None })
}

/// Documents + collections of one database, from a `dbStats` reply (ExtJSON text).
pub fn count_from_db_stats(text: &str) -> Result<CountResult, CountError> {
    let d = parse(text)?;
    let count = d.get("objects").and_then(num_from_ext).ok_or(CountError::NoCount)?;
    Ok(CountResult { count, bytes: None, collections: d.get("collections").and_then(num_from_ext) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_count_and_size() {
        let r = count_from_coll_stats(r#"{"ns":"shop.orders","count":{"$numberInt":"48213"},"size":{"$numberLong":"9000000"}}"#);
        assert_eq!(r, Ok(CountResult { count: 48213.0, bytes: Some(9_000_000.0), collections: None }));
    }
    #[test]
    fn database_objects_and_collections() {
        let r = count_from_db_stats(r#"{"db":"shop","collections":7,"objects":{"$numberLong":"120000"}}"#);
        assert_eq!(r, Ok(CountResult { count: 120_000.0, bytes: None, collections: Some(7.0) }));
    }
    #[test]
    fn no_count_is_an_error() {
        assert_eq!(count_from_coll_stats(r#"{"ns":"x"}"#), Err(CountError::NoCount));
        assert_eq!(count_from_coll_stats("{"), Err(CountError::Malformed));
    }
}

//! The "conn \ db \ coll" breadcrumb string for the top bar. Port of `legacy/web/src/lib/domain/breadcrumb.ts`.

/// Empty strings count as absent (JS falsy), like the legacy code.
pub fn build_breadcrumb(conn: Option<&str>, db: Option<&str>, coll: Option<&str>) -> String {
    fn present(s: Option<&str>) -> Option<&str> {
        s.filter(|v| !v.is_empty())
    }
    let Some(conn) = present(conn) else { return "Not connected".into() };
    let mut parts = vec![conn];
    if let Some(db) = present(db) {
        parts.push(db);
        if let Some(coll) = present(coll) {
            parts.push(coll);
        }
    }
    parts.join(" \\ ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_connection_is_not_connected() {
        assert_eq!(build_breadcrumb(None, None, None), "Not connected");
        assert_eq!(build_breadcrumb(Some(""), None, None), "Not connected");
    }
    #[test]
    fn connection_only() {
        assert_eq!(build_breadcrumb(Some("Local"), None, None), "Local");
    }
    #[test]
    fn connection_and_db() {
        assert_eq!(build_breadcrumb(Some("Local"), Some("shop"), None), "Local \\ shop");
    }
    #[test]
    fn connection_db_and_coll() {
        assert_eq!(build_breadcrumb(Some("Local"), Some("shop"), Some("users")), "Local \\ shop \\ users");
    }
    #[test]
    fn coll_is_ignored_when_db_is_absent() {
        assert_eq!(build_breadcrumb(Some("Local"), None, Some("users")), "Local");
    }
}

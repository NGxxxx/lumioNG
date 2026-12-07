//! Per-collection filter history: dedupe, cap, pin ordering. Port of `filterHistory.ts`.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterHistoryEntry {
    pub text: String,
    pub at: i64,
    pub pinned: bool,
}

/// Max number of unpinned entries kept.
const MAX_UNPINNED: usize = 10;

/// Remove insignificant whitespace (everything outside string literals).
pub fn normalize_filter(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut escaped = false;
    for ch in text.chars() {
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
        } else if ch == '"' {
            in_string = true;
            out.push(ch);
        } else if !crate::js::is_js_whitespace(ch) {
            out.push(ch);
        }
    }
    out
}

/// Record an applied filter: newest first, deduped by normalized text (pin kept), pinned never
/// evicted, at most 10 unpinned. Empty / `{}` filters return `None` (list unchanged).
pub fn push_filter(list: &[FilterHistoryEntry], text: &str, at: i64) -> Option<Vec<FilterHistoryEntry>> {
    let norm = normalize_filter(text);
    if norm.is_empty() || norm == "{}" {
        return None;
    }
    let existing = list.iter().position(|e| normalize_filter(&e.text) == norm);
    let pinned = existing.is_some_and(|i| list[i].pinned);
    let entry = FilterHistoryEntry { text: crate::js::trim(text).to_string(), at, pinned };
    let mut unpinned = usize::from(!pinned);
    let mut out = vec![entry];
    for (i, e) in list.iter().enumerate() {
        if Some(i) == existing {
            continue;
        }
        if !e.pinned {
            unpinned += 1;
            if unpinned > MAX_UNPINNED {
                continue;
            }
        }
        out.push(e.clone());
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(text: &str, at: i64, pinned: bool) -> FilterHistoryEntry {
        FilterHistoryEntry { text: text.into(), at, pinned }
    }

    #[test]
    fn removes_whitespace_outside_strings_only() {
        assert_eq!(normalize_filter(" { \"a\" : \"x  y\" ,\n \"b\": 1 } "), "{\"a\":\"x  y\",\"b\":1}");
    }

    #[test]
    fn respects_escaped_quotes() {
        assert_eq!(normalize_filter("{ \"a\": \"q \\\" z\" }"), "{\"a\":\"q \\\" z\"}");
    }

    #[test]
    fn newest_first() {
        let out = push_filter(&[e("{\"a\":1}", 1, false)], "{\"b\":2}", 2).unwrap();
        assert_eq!(out.iter().map(|x| x.text.as_str()).collect::<Vec<_>>(), ["{\"b\":2}", "{\"a\":1}"]);
        assert_eq!(out[0], e("{\"b\":2}", 2, false));
    }

    #[test]
    fn dedupes_whitespace_insensitively() {
        let out = push_filter(&[e("{\"a\":1}", 1, false), e("{\"b\":2}", 2, false)], "{ \"b\" : 2 }", 5).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].at, 5);
        assert_eq!(out[1].text, "{\"a\":1}");
    }

    #[test]
    fn keeps_pinned_flag() {
        let out = push_filter(&[e("{\"a\":1}", 1, true)], "{ \"a\": 1 }", 9).unwrap();
        assert_eq!(out.len(), 1);
        assert!(out[0].pinned);
        assert_eq!(out[0].at, 9);
    }

    #[test]
    fn literal_differences_not_deduped() {
        assert_eq!(push_filter(&[e("{\"a\":\"x y\"}", 1, false)], "{\"a\":\"x  y\"}", 2).unwrap().len(), 2);
    }

    #[test]
    fn ignores_empty_filters() {
        let list = [e("{\"a\":1}", 1, false)];
        assert_eq!(push_filter(&list, "", 2), None);
        assert_eq!(push_filter(&list, "  ", 2), None);
        assert_eq!(push_filter(&list, "{ }", 2), None);
    }

    #[test]
    fn caps_unpinned_at_ten() {
        let mut list = vec![];
        for i in 0..12 {
            list = push_filter(&list, &format!("{{\"a\":{i}}}"), i).unwrap();
        }
        assert_eq!(list.len(), 10);
        assert_eq!(list[0].text, "{\"a\":11}");
        assert_eq!(list[9].text, "{\"a\":2}");
    }

    #[test]
    fn keeps_all_pinned_beyond_cap() {
        let mut list: Vec<_> = (0..3).map(|i| e(&format!("{{\"p\":{i}}}"), i, true)).collect();
        for i in 0..12 {
            list = push_filter(&list, &format!("{{\"a\":{i}}}"), 100 + i).unwrap();
        }
        assert_eq!(list.iter().filter(|x| x.pinned).count(), 3);
        assert_eq!(list.iter().filter(|x| !x.pinned).count(), 10);
    }
}

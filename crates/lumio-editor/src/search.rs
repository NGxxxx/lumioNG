//! Find / replace for the search panel (CodeMirror `@codemirror/search` semantics, minus regex):
//! case-insensitive by default with a case toggle, optional whole-word, `\n` `\r` `\t` `\\`
//! escapes in the query (CodeMirror's default non-`literal` mode), find next/previous with
//! wrap-around, replace next and replace all (one undo step).

use std::ops::Range;

use crate::buffer::{Buffer, EditKind, Selection};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchQuery {
    pub search: String,
    pub replace: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
}

/// CodeMirror's `unquote` for non-literal queries.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.peek() {
                Some('n') => {
                    out.push('\n');
                    it.next();
                }
                Some('r') => {
                    out.push('\r');
                    it.next();
                }
                Some('t') => {
                    out.push('\t');
                    it.next();
                }
                Some('\\') => {
                    out.push('\\');
                    it.next();
                }
                _ => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn fold(c: char) -> char {
    // Single-char lowercase mapping keeps offsets 1:1 (multi-char foldings like `İ` keep the
    // first char — fine for code search).
    c.to_lowercase().next().unwrap_or(c)
}

impl SearchQuery {
    pub fn new(search: &str) -> Self {
        Self { search: search.into(), ..Default::default() }
    }
    pub fn is_valid(&self) -> bool {
        !self.search.is_empty()
    }
    fn needle(&self) -> Vec<char> {
        let n: Vec<char> = unescape(&self.search).chars().collect();
        if self.case_sensitive {
            n
        } else {
            n.into_iter().map(fold).collect()
        }
    }

    /// All non-overlapping matches as char ranges, in document order.
    pub fn find_all(&self, buf: &Buffer) -> Vec<Range<usize>> {
        let hay = self.haystack(buf);
        let needle = self.needle();
        let mut out = Vec::new();
        if needle.is_empty() {
            return out;
        }
        let mut i = 0;
        while i + needle.len() <= hay.len() {
            if self.matches_at(&hay, &needle, i) {
                out.push(i..i + needle.len());
                i += needle.len();
            } else {
                i += 1;
            }
        }
        out
    }

    fn haystack(&self, buf: &Buffer) -> Vec<char> {
        let it = buf.rope().chars();
        if self.case_sensitive {
            it.collect()
        } else {
            it.map(fold).collect()
        }
    }

    fn matches_at(&self, hay: &[char], needle: &[char], i: usize) -> bool {
        if hay[i..i + needle.len()] != *needle {
            return false;
        }
        if self.whole_word {
            let before_ok = i == 0 || !is_word(hay[i - 1]);
            let after = i + needle.len();
            let after_ok = after >= hay.len() || !is_word(hay[after]);
            return before_ok && after_ok;
        }
        true
    }

    /// First match starting at or after `from`, wrapping to the document start.
    pub fn next_match(&self, buf: &Buffer, from: usize) -> Option<Range<usize>> {
        let hay = self.haystack(buf);
        let needle = self.needle();
        if needle.is_empty() || needle.len() > hay.len() {
            return None;
        }
        let last = hay.len() - needle.len();
        let from = from.min(last + 1);
        (from..=last).chain(0..from.min(last + 1)).find(|&i| self.matches_at(&hay, &needle, i)).map(|i| i..i + needle.len())
    }

    /// Last match ending at or before `to`, wrapping to the document end.
    pub fn prev_match(&self, buf: &Buffer, to: usize) -> Option<Range<usize>> {
        let hay = self.haystack(buf);
        let needle = self.needle();
        if needle.is_empty() || needle.len() > hay.len() {
            return None;
        }
        let last = hay.len() - needle.len();
        // Candidate starts whose match ends at or before `to`.
        let head_end = (to >= needle.len()).then(|| (to - needle.len()).min(last));
        let tail_start = head_end.map_or(0, |u| u + 1);
        let head = head_end.into_iter().flat_map(|u| (0..=u).rev());
        let tail = (tail_start..=last).rev();
        head.chain(tail).find(|&i| self.matches_at(&hay, &needle, i)).map(|i| i..i + needle.len())
    }
}

/// F3 / Enter in the search field: select the next match after the selection. False if none.
pub fn find_next(buf: &mut Buffer, q: &SearchQuery) -> bool {
    let start = buf.selection().to();
    // Do not re-find an empty-width position; start after the current selection.
    match q.next_match(buf, start) {
        Some(r) => {
            buf.set_selection(r.start, r.end);
            true
        }
        None => false,
    }
}

/// Shift-Enter in the search field: select the previous match before the selection.
pub fn find_previous(buf: &mut Buffer, q: &SearchQuery) -> bool {
    let end = buf.selection().from();
    match q.prev_match(buf, end) {
        Some(r) => {
            buf.set_selection(r.start, r.end);
            true
        }
        None => false,
    }
}

/// "replace": if the selection is exactly a match, replace it, then select the next match;
/// otherwise just move to the next match (CodeMirror `replaceNext`).
pub fn replace_next(buf: &mut Buffer, q: &SearchQuery) -> bool {
    let sel = buf.selection();
    let is_match = !sel.is_empty()
        && q.next_match(buf, sel.from()).is_some_and(|r| r.start == sel.from() && r.end == sel.to());
    if !is_match {
        return find_next(buf, q);
    }
    let rep = unescape(&q.replace);
    buf.replace(sel.from(), sel.to(), &rep, EditKind::Other);
    let after = sel.from() + rep.chars().count();
    if let Some(r) = q.next_match(buf, after) {
        buf.set_selection(r.start, r.end);
    }
    true
}

/// "replace all": one undo step. Returns the number of replacements.
pub fn replace_all(buf: &mut Buffer, q: &SearchQuery) -> usize {
    let matches = q.find_all(buf);
    if matches.is_empty() {
        return 0;
    }
    let rep = unescape(&q.replace);
    let rep_len = rep.chars().count();
    // Caret after the last replacement, in post-edit coordinates.
    let last = matches.last().expect("non-empty");
    let shift: isize = (rep_len as isize - (last.end - last.start) as isize) * (matches.len() as isize - 1);
    let caret = (last.start as isize + shift) as usize + rep_len;
    let n = matches.len();
    let changes = matches.into_iter().map(|r| (r.start, r.end, rep.clone())).collect();
    buf.apply_changes(changes, Selection::caret(caret));
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_all_case_and_word() {
        let b = Buffer::new("Find find FIND finder");
        let mut q = SearchQuery::new("find");
        assert_eq!(q.find_all(&b), vec![0..4, 5..9, 10..14, 15..19]);
        q.case_sensitive = true;
        assert_eq!(q.find_all(&b), vec![5..9, 15..19]);
        q.case_sensitive = false;
        q.whole_word = true;
        assert_eq!(q.find_all(&b), vec![0..4, 5..9, 10..14]);
    }

    #[test]
    fn vietnamese_case_insensitive_char_offsets() {
        let b = Buffer::new("Đường đường ĐƯỜNG");
        let q = SearchQuery::new("đường");
        assert_eq!(q.find_all(&b), vec![0..5, 6..11, 12..17]);
    }

    #[test]
    fn next_and_previous_wrap() {
        let mut b = Buffer::new("ab ab ab");
        let q = SearchQuery::new("ab");
        b.set_cursor(0);
        assert!(find_next(&mut b, &q));
        assert_eq!(b.selection(), Selection::new(0, 2));
        assert!(find_next(&mut b, &q));
        assert_eq!(b.selection(), Selection::new(3, 5));
        find_next(&mut b, &q);
        assert!(find_next(&mut b, &q));
        assert_eq!(b.selection(), Selection::new(0, 2), "wraps to the start");
        assert!(find_previous(&mut b, &q));
        assert_eq!(b.selection(), Selection::new(6, 8), "wraps to the end");
        assert!(find_previous(&mut b, &q));
        assert_eq!(b.selection(), Selection::new(3, 5));
        assert!(!find_next(&mut b, &SearchQuery::new("zz")));
        assert!(!find_next(&mut b, &SearchQuery::new("")));
    }

    #[test]
    fn escapes_in_query() {
        let b = Buffer::new("a\nb\\c");
        assert_eq!(SearchQuery::new("a\\nb").find_all(&b), vec![0..3]);
        assert_eq!(SearchQuery::new("\\\\").find_all(&b), vec![3..4]);
    }

    #[test]
    fn replace_next_replaces_current_then_selects_next() {
        let mut b = Buffer::new("x = 1; x = 2;");
        let q = SearchQuery { search: "x".into(), replace: "yy".into(), ..Default::default() };
        b.set_cursor(0);
        assert!(replace_next(&mut b, &q), "first call only selects");
        assert_eq!(b.text(), "x = 1; x = 2;");
        assert_eq!(b.selection(), Selection::new(0, 1));
        replace_next(&mut b, &q);
        assert_eq!(b.text(), "yy = 1; x = 2;");
        assert_eq!(b.selection(), Selection::new(8, 9));
        replace_next(&mut b, &q);
        assert_eq!(b.text(), "yy = 1; yy = 2;");
    }

    #[test]
    fn replace_all_is_one_undo_step() {
        let mut b = Buffer::new("a.b.a.b");
        let q = SearchQuery { search: "a".into(), replace: "ơi".into(), ..Default::default() };
        assert_eq!(replace_all(&mut b, &q), 2);
        assert_eq!(b.text(), "ơi.b.ơi.b");
        assert_eq!(b.selection(), Selection::caret(7));
        b.undo();
        assert_eq!(b.text(), "a.b.a.b");
        assert_eq!(replace_all(&mut b, &SearchQuery::new("zzz")), 0);
    }
}

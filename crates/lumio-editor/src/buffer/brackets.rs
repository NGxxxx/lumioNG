//! Bracket pairs: auto-close partners and matching (CodeMirror `closeBrackets` / `bracketMatching`).

use super::Buffer;

/// How far bracket matching scans (CodeMirror `bracketMatching` default `maxScanDistance`).
const MAX_BRACKET_SCAN: usize = 10_000;

pub(super) fn closing_of(c: char) -> Option<char> {
    match c {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        '"' => Some('"'),
        '\'' => Some('\''),
        '`' => Some('`'),
        _ => None,
    }
}

pub(super) fn is_open_bracket(c: char) -> bool {
    matches!(c, '(' | '[' | '{')
}
pub(super) fn is_close_bracket(c: char) -> bool {
    matches!(c, ')' | ']' | '}')
}
pub(super) fn bracket_partner(c: char) -> Option<char> {
    match c {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        ')' => Some('('),
        ']' => Some('['),
        '}' => Some('{'),
        _ => None,
    }
}

/// Result of [`Buffer::matching_bracket`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BracketMatch {
    /// Position of the bracket next to the caret.
    pub at: usize,
    /// Position of its partner, `None` when unmatched (CodeMirror marks it as non-matching).
    pub partner: Option<usize>,
}

impl Buffer {
    /// Bracket next to the caret (the one before it first, then after) and its partner.
    /// Plain-text scan (does not skip brackets inside strings/comments).
    pub fn matching_bracket(&self) -> Option<BracketMatch> {
        let p = self.sel.head;
        let candidates = [p.checked_sub(1), Some(p)];
        for at in candidates.into_iter().flatten() {
            let Some(c) = self.char_at(at) else { continue };
            if bracket_partner(c).is_some() {
                return Some(BracketMatch { at, partner: self.find_partner(at) });
            }
        }
        None
    }

    /// Partner of the bracket at `at`, scanning at most [`MAX_BRACKET_SCAN`] chars.
    pub fn find_partner(&self, at: usize) -> Option<usize> {
        let c = self.char_at(at)?;
        let partner = bracket_partner(c)?;
        let mut depth = 0usize;
        if is_open_bracket(c) {
            let end = (at + 1 + MAX_BRACKET_SCAN).min(self.len_chars());
            for (i, ch) in self.rope.chars_at(at + 1).take(end - at - 1).enumerate() {
                if ch == c {
                    depth += 1;
                } else if ch == partner {
                    if depth == 0 {
                        return Some(at + 1 + i);
                    }
                    depth -= 1;
                }
            }
        } else {
            let start = at.saturating_sub(MAX_BRACKET_SCAN);
            let mut i = at;
            while i > start {
                i -= 1;
                let ch = self.rope.char(i);
                if ch == c {
                    depth += 1;
                } else if ch == partner {
                    if depth == 0 {
                        return Some(i);
                    }
                    depth -= 1;
                }
            }
        }
        None
    }

    /// Mod-Shift-\: jump to the partner bracket, landing on the same side of it as the caret
    /// was of the original bracket. ASSUMPTION: CodeMirror's exact landing side was not verified.
    pub fn cursor_matching_bracket(&mut self, extend: bool) {
        if let Some(BracketMatch { at, partner: Some(q) }) = self.matching_bracket() {
            let p = if at < self.sel.head { q + 1 } else { q };
            self.move_to(p, extend);
        }
    }
}

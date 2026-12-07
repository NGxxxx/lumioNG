//! Text model: a `ropey` rope plus one selection (anchor/head), undo/redo with grouping of
//! consecutive typing, auto-indent, bracket auto-close and bracket matching.
//!
//! All positions are **char offsets** (Unicode scalar values), never bytes, so Vietnamese text
//! (`ệ`, `ữ`, …) is one position per character. Line breaks are normalised to `\n` on the way in
//! (as CodeMirror does), so rope lines match tree-sitter rows exactly.

use ropey::Rope;

/// Indentation unit (CodeMirror default: two spaces).
pub const INDENT_UNIT: &str = "  ";
/// How far bracket matching scans (CodeMirror `bracketMatching` default `maxScanDistance`).
const MAX_BRACKET_SCAN: usize = 10_000;

/// A selection range in char offsets. `anchor` stays put, `head` is where the caret is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    pub fn caret(pos: usize) -> Self {
        Self { anchor: pos, head: pos }
    }
    pub fn new(anchor: usize, head: usize) -> Self {
        Self { anchor, head }
    }
    pub fn from(&self) -> usize {
        self.anchor.min(self.head)
    }
    pub fn to(&self) -> usize {
        self.anchor.max(self.head)
    }
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
}

/// tree-sitter style point: zero-based row and **byte** column within the row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct BytePoint {
    pub row: usize,
    pub column: usize,
}

/// One applied text change, described in both char and byte coordinates so the highlighter can
/// feed it to `tree_sitter::Tree::edit` without re-deriving anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextEdit {
    pub start_char: usize,
    pub old_end_char: usize,
    pub new_end_char: usize,
    pub start_byte: usize,
    pub old_end_byte: usize,
    pub new_end_byte: usize,
    pub start_point: BytePoint,
    pub old_end_point: BytePoint,
    pub new_end_point: BytePoint,
}

/// What kind of edit produced a change; drives undo grouping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditKind {
    /// Plain character typing: adjacent typing merges into one undo step.
    Typing,
    /// Backspace: adjacent backspaces merge.
    DeleteBackward,
    /// Delete key: repeated deletes at the same spot merge.
    DeleteForward,
    /// Anything else (paste, newline, indent, programmatic replace): always its own step.
    Other,
}

#[derive(Clone, Debug)]
struct Change {
    at: usize,
    removed: String,
    inserted: String,
}

#[derive(Clone, Debug)]
struct UndoGroup {
    kind: EditKind,
    changes: Vec<Change>,
    sel_before: Selection,
    sel_after: Selection,
}

/// Character class used for word movement (CodeMirror "groups").
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CharClass {
    Word,
    Space,
    Newline,
    Other,
}

fn class_of(c: char) -> CharClass {
    if c == '\n' {
        CharClass::Newline
    } else if c.is_whitespace() {
        CharClass::Space
    } else if c.is_alphanumeric() || c == '_' || c == '$' {
        CharClass::Word
    } else {
        CharClass::Other
    }
}

/// Normalise `\r\n` and lone `\r` to `\n`.
pub fn normalize_newlines(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains('\r') {
        std::borrow::Cow::Owned(s.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

fn closing_of(c: char) -> Option<char> {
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

fn is_open_bracket(c: char) -> bool {
    matches!(c, '(' | '[' | '{')
}
fn is_close_bracket(c: char) -> bool {
    matches!(c, ')' | ']' | '}')
}
fn bracket_partner(c: char) -> Option<char> {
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

#[derive(Debug, Default)]
pub struct Buffer {
    rope: Rope,
    sel: Selection,
    undo: Vec<UndoGroup>,
    redo: Vec<UndoGroup>,
    /// When true the next edit opens a new undo group even if it could merge.
    group_broken: bool,
    /// Goal column for vertical movement (CodeMirror keeps it across up/down presses).
    goal_col: Option<usize>,
    pending: Vec<TextEdit>,
    version: u64,
}

impl Buffer {
    pub fn new(text: &str) -> Self {
        Self { rope: Rope::from_str(&normalize_newlines(text)), ..Default::default() }
    }

    // ---- read access -----------------------------------------------------------------------

    pub fn rope(&self) -> &Rope {
        &self.rope
    }
    pub fn text(&self) -> String {
        self.rope.to_string()
    }
    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }
    /// Number of lines (an empty document has one line; a trailing `\n` opens a new empty line).
    pub fn line_count(&self) -> usize {
        self.rope.len_lines()
    }
    /// Text of a line without its line break.
    pub fn line_text(&self, line: usize) -> String {
        let mut s = self.rope.line(line).to_string();
        if s.ends_with('\n') {
            s.pop();
        }
        s
    }
    /// Length of a line in chars, without its line break.
    pub fn line_len(&self, line: usize) -> usize {
        let l = self.rope.line(line);
        let n = l.len_chars();
        if n > 0 && l.char(n - 1) == '\n' {
            n - 1
        } else {
            n
        }
    }
    pub fn line_start(&self, line: usize) -> usize {
        self.rope.line_to_char(line)
    }
    pub fn line_end(&self, line: usize) -> usize {
        self.line_start(line) + self.line_len(line)
    }
    pub fn slice(&self, from: usize, to: usize) -> String {
        self.rope.slice(from..to).to_string()
    }
    pub fn char_at(&self, pos: usize) -> Option<char> {
        self.rope.get_char(pos)
    }
    pub fn selection(&self) -> Selection {
        self.sel
    }
    pub fn selected_text(&self) -> String {
        self.slice(self.sel.from(), self.sel.to())
    }
    /// Incremented on every text change (not on selection-only changes).
    pub fn version(&self) -> u64 {
        self.version
    }
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Char offset → (line, column), both zero-based, column in chars.
    pub fn char_to_line_col(&self, pos: usize) -> (usize, usize) {
        let pos = pos.min(self.len_chars());
        let line = self.rope.char_to_line(pos);
        (line, pos - self.rope.line_to_char(line))
    }
    /// (line, column) → char offset; both are clamped to the document / line.
    pub fn line_col_to_char(&self, line: usize, col: usize) -> usize {
        let line = line.min(self.line_count() - 1);
        self.line_start(line) + col.min(self.line_len(line))
    }

    /// Takes the edits applied since the last call (for the highlighter).
    pub fn take_edits(&mut self) -> Vec<TextEdit> {
        std::mem::take(&mut self.pending)
    }

    // ---- selection & movement --------------------------------------------------------------

    /// Sets the selection (clamped). Breaks undo grouping, like CodeMirror does on cursor moves.
    pub fn set_selection(&mut self, anchor: usize, head: usize) {
        let n = self.len_chars();
        self.sel = Selection::new(anchor.min(n), head.min(n));
        self.group_broken = true;
        self.goal_col = None;
    }
    pub fn set_cursor(&mut self, pos: usize) {
        self.set_selection(pos, pos);
    }
    pub fn select_all(&mut self) {
        self.set_selection(0, self.len_chars());
    }
    /// Moves the head to `pos`; `extend` keeps the anchor (shift-selection).
    pub fn move_to(&mut self, pos: usize, extend: bool) {
        let anchor = if extend { self.sel.anchor } else { pos };
        self.set_selection(anchor, pos);
    }

    pub fn move_left(&mut self, extend: bool) {
        // Collapsing a selection without shift lands on its start, like CodeMirror.
        if !extend && !self.sel.is_empty() {
            return self.set_cursor(self.sel.from());
        }
        let p = self.sel.head.saturating_sub(1);
        self.move_to(p, extend);
    }
    pub fn move_right(&mut self, extend: bool) {
        if !extend && !self.sel.is_empty() {
            return self.set_cursor(self.sel.to());
        }
        let p = (self.sel.head + 1).min(self.len_chars());
        self.move_to(p, extend);
    }

    /// Vertical movement by `lines` (negative = up), keeping the goal column.
    pub fn move_vertical(&mut self, lines: isize, extend: bool) {
        let (line, col) = self.char_to_line_col(self.sel.head);
        let goal = self.goal_col.unwrap_or(col);
        let target = line as isize + lines;
        let pos = if target < 0 {
            0
        } else if target as usize >= self.line_count() {
            self.len_chars()
        } else {
            self.line_col_to_char(target as usize, goal)
        };
        self.move_to(pos, extend);
        self.goal_col = Some(goal);
    }

    /// Home: to the first non-space char of the line, or to column 0 if already there
    /// (CodeMirror `cursorLineBoundaryBackward`).
    pub fn move_line_start(&mut self, extend: bool) {
        let (line, col) = self.char_to_line_col(self.sel.head);
        let text = self.line_text(line);
        let indent = text.chars().take_while(|c| *c == ' ' || *c == '\t').count();
        let target_col = if col == indent { 0 } else { indent };
        let p = self.line_start(line) + target_col;
        self.move_to(p, extend);
    }
    pub fn move_line_end(&mut self, extend: bool) {
        let line = self.rope.char_to_line(self.sel.head);
        let p = self.line_end(line);
        self.move_to(p, extend);
    }
    pub fn move_doc_start(&mut self, extend: bool) {
        self.move_to(0, extend);
    }
    pub fn move_doc_end(&mut self, extend: bool) {
        self.move_to(self.len_chars(), extend);
    }

    /// Start of the previous word group (CodeMirror `cursorGroupBackward` semantics: skip spaces,
    /// then one run of the same class; a line break is its own stop).
    pub fn word_left_of(&self, pos: usize) -> usize {
        let mut p = pos;
        while p > 0 && class_of(self.rope.char(p - 1)) == CharClass::Space {
            p -= 1;
        }
        if p == 0 {
            return 0;
        }
        let cls = class_of(self.rope.char(p - 1));
        if cls == CharClass::Newline {
            return if p == pos { p - 1 } else { p };
        }
        while p > 0 && class_of(self.rope.char(p - 1)) == cls {
            p -= 1;
        }
        p
    }
    /// End of the next word group.
    pub fn word_right_of(&self, pos: usize) -> usize {
        let n = self.len_chars();
        let mut p = pos;
        while p < n && class_of(self.rope.char(p)) == CharClass::Space {
            p += 1;
        }
        if p == n {
            return n;
        }
        let cls = class_of(self.rope.char(p));
        if cls == CharClass::Newline {
            return if p == pos { p + 1 } else { p };
        }
        while p < n && class_of(self.rope.char(p)) == cls {
            p += 1;
        }
        p
    }
    pub fn move_word_left(&mut self, extend: bool) {
        let p = self.word_left_of(self.sel.head);
        self.move_to(p, extend);
    }
    pub fn move_word_right(&mut self, extend: bool) {
        let p = self.word_right_of(self.sel.head);
        self.move_to(p, extend);
    }
    /// The word around `pos` (for double-click). Returns `(from, to)`; empty if not on a word.
    pub fn word_at(&self, pos: usize) -> (usize, usize) {
        let n = self.len_chars();
        let pick = if pos < n && class_of(self.rope.char(pos)) == CharClass::Word {
            Some(pos)
        } else if pos > 0 && class_of(self.rope.char(pos - 1)) == CharClass::Word {
            Some(pos - 1)
        } else {
            None
        };
        let Some(i) = pick else { return (pos, pos) };
        let mut a = i;
        while a > 0 && class_of(self.rope.char(a - 1)) == CharClass::Word {
            a -= 1;
        }
        let mut b = i;
        while b < n && class_of(self.rope.char(b)) == CharClass::Word {
            b += 1;
        }
        (a, b)
    }
    /// Selects the whole line(s) of the selection including the trailing break (CodeMirror `selectLine`).
    pub fn select_line(&mut self) {
        let (l1, l2) = self.selected_lines();
        let end = if l2 + 1 < self.line_count() { self.line_start(l2 + 1) } else { self.len_chars() };
        self.set_selection(self.line_start(l1), end);
    }

    /// First and last line touched by the selection. A selection ending at column 0 of a line
    /// does not include that line (CodeMirror behaviour for line-wise commands).
    pub fn selected_lines(&self) -> (usize, usize) {
        let l1 = self.rope.char_to_line(self.sel.from());
        let mut l2 = self.rope.char_to_line(self.sel.to());
        if l2 > l1 && self.sel.to() == self.line_start(l2) {
            l2 -= 1;
        }
        (l1, l2)
    }

    // ---- editing primitives ----------------------------------------------------------------

    fn point_of(&self, char_pos: usize) -> (usize, BytePoint) {
        let byte = self.rope.char_to_byte(char_pos);
        let row = self.rope.byte_to_line(byte);
        (byte, BytePoint { row, column: byte - self.rope.line_to_byte(row) })
    }

    /// Applies one change to the rope and queues the matching [`TextEdit`]. No undo bookkeeping.
    fn apply_raw(&mut self, at: usize, remove_len: usize, insert: &str) {
        let (start_byte, start_point) = self.point_of(at);
        let (old_end_byte, old_end_point) = self.point_of(at + remove_len);
        if remove_len > 0 {
            self.rope.remove(at..at + remove_len);
        }
        if !insert.is_empty() {
            self.rope.insert(at, insert);
        }
        let new_end_char = at + insert.chars().count();
        let (new_end_byte, new_end_point) = self.point_of(new_end_char);
        self.pending.push(TextEdit {
            start_char: at,
            old_end_char: at + remove_len,
            new_end_char,
            start_byte,
            old_end_byte,
            new_end_byte,
            start_point,
            old_end_point,
            new_end_point,
        });
        self.version += 1;
    }

    /// Records a change for undo, merging into the previous group when allowed.
    fn push_undo(&mut self, kind: EditKind, change: Change, sel_before: Selection) {
        self.redo.clear();
        let mergeable = !self.group_broken
            && kind != EditKind::Other
            && self.undo.last().is_some_and(|g| {
                g.kind == kind
                    && g.changes.len() == 1
                    && {
                        let last = &g.changes[0];
                        match kind {
                            EditKind::Typing => {
                                change.removed.is_empty()
                                    && last.removed.is_empty()
                                    && change.at == last.at + last.inserted.chars().count()
                            }
                            EditKind::DeleteBackward => {
                                change.inserted.is_empty()
                                    && change.at + change.removed.chars().count() == last.at
                            }
                            EditKind::DeleteForward => change.inserted.is_empty() && change.at == last.at,
                            EditKind::Other => false,
                        }
                    }
            });
        if mergeable {
            let g = self.undo.last_mut().expect("checked above");
            let last = &mut g.changes[0];
            match kind {
                EditKind::Typing => last.inserted.push_str(&change.inserted),
                EditKind::DeleteBackward => {
                    last.removed.insert_str(0, &change.removed);
                    last.at = change.at;
                }
                EditKind::DeleteForward => last.removed.push_str(&change.removed),
                EditKind::Other => unreachable!(),
            }
            g.sel_after = self.sel;
        } else {
            self.undo.push(UndoGroup { kind, changes: vec![change], sel_before, sel_after: self.sel });
        }
        self.group_broken = false;
    }

    /// Replaces `[from, to)` with `text` and puts the caret at `caret` (absolute, after the edit).
    pub fn replace_with_caret(&mut self, from: usize, to: usize, text: &str, caret: usize, kind: EditKind) {
        let text = normalize_newlines(text);
        let n = self.len_chars();
        let (from, to) = (from.min(n), to.min(n).max(from.min(n)));
        let sel_before = self.sel;
        let removed = self.slice(from, to);
        self.apply_raw(from, to - from, &text);
        self.sel = Selection::caret(caret.min(self.len_chars()));
        self.goal_col = None;
        self.push_undo(kind, Change { at: from, removed, inserted: text.into_owned() }, sel_before);
    }

    /// Replaces `[from, to)` with `text`, caret after the inserted text.
    pub fn replace(&mut self, from: usize, to: usize, text: &str, kind: EditKind) {
        let caret = from + normalize_newlines(text).chars().count();
        self.replace_with_caret(from, to, text, caret, kind);
    }

    /// Replaces the whole document (one undo step), caret at the end — the external `value` push.
    pub fn set_text(&mut self, text: &str) {
        let n = self.len_chars();
        self.replace(0, n, text, EditKind::Other);
    }

    /// Several changes as ONE undo step. `changes` are `(from, to, insert)` in ORIGINAL document
    /// coordinates, non-overlapping; they are applied back to front.
    pub fn apply_changes(&mut self, mut changes: Vec<(usize, usize, String)>, new_sel: Selection) {
        if changes.is_empty() {
            return;
        }
        changes.sort_by_key(|c| c.0);
        let sel_before = self.sel;
        let mut recorded = Vec::with_capacity(changes.len());
        for (from, to, ins) in changes.into_iter().rev() {
            let ins = normalize_newlines(&ins).into_owned();
            let removed = self.slice(from, to);
            self.apply_raw(from, to - from, &ins);
            recorded.push(Change { at: from, removed, inserted: ins });
        }
        let n = self.len_chars();
        self.sel = Selection::new(new_sel.anchor.min(n), new_sel.head.min(n));
        self.goal_col = None;
        self.redo.clear();
        self.undo.push(UndoGroup { kind: EditKind::Other, changes: recorded, sel_before, sel_after: self.sel });
        self.group_broken = true;
    }

    /// Undo one group. Returns false if nothing to undo.
    pub fn undo(&mut self) -> bool {
        let Some(g) = self.undo.pop() else { return false };
        // `changes` are stored in application order; revert in reverse.
        for c in g.changes.iter().rev() {
            self.apply_raw(c.at, c.inserted.chars().count(), &c.removed);
        }
        self.sel = g.sel_before;
        self.redo.push(g);
        self.group_broken = true;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(g) = self.redo.pop() else { return false };
        for c in &g.changes {
            self.apply_raw(c.at, c.removed.chars().count(), &c.inserted);
        }
        self.sel = g.sel_after;
        self.undo.push(g);
        self.group_broken = true;
        true
    }

    /// Forces the next edit into a new undo group.
    pub fn break_undo_group(&mut self) {
        self.group_broken = true;
    }

    // ---- editing commands ------------------------------------------------------------------

    /// Inserts `text` over the selection (paste / IME commit / programmatic). One undo step.
    pub fn insert_text(&mut self, text: &str) {
        let (from, to) = (self.sel.from(), self.sel.to());
        self.replace(from, to, text, EditKind::Other);
    }

    /// Types one character with bracket handling (CodeMirror `closeBrackets`):
    /// - an opening bracket/quote inserts its pair when the next char is whitespace, a closing
    ///   bracket, `:`/`;`/`,`, or the end of the line; with a selection it wraps the selection;
    /// - a closing bracket/quote steps over an identical next char.
    pub fn type_char(&mut self, c: char) {
        let sel = self.sel;
        let next = self.char_at(sel.head);
        if sel.is_empty() && (is_close_bracket(c) || matches!(c, '"' | '\'' | '`')) && next == Some(c) {
            // Step over (quotes too: `"|"` + `"` moves past the closing quote).
            self.set_cursor(sel.head + 1);
            self.group_broken = false; // typing over a closer keeps the typing group going
            return;
        }
        if let Some(close) = closing_of(c) {
            if !sel.is_empty() {
                let inner = self.selected_text();
                let (from, to) = (sel.from(), sel.to());
                let wrapped = format!("{c}{inner}{close}");
                let inner_len = inner.chars().count();
                let sel_before = self.sel;
                self.apply_raw(from, to - from, &wrapped);
                self.sel = Selection::new(from + 1, from + 1 + inner_len);
                self.push_undo(EditKind::Other, Change { at: from, removed: inner, inserted: wrapped }, sel_before);
                return;
            }
            let next_ok = match next {
                None => true,
                Some(n) => n.is_whitespace() || is_close_bracket(n) || matches!(n, ':' | ';' | ',' | '>'),
            };
            // A quote right after a word char is an apostrophe / closing quote, not an opener.
            let prev = if sel.head > 0 { self.char_at(sel.head - 1) } else { None };
            let quote_after_word = matches!(c, '"' | '\'' | '`') && prev.is_some_and(|p| class_of(p) == CharClass::Word);
            if next_ok && !quote_after_word {
                let pair = format!("{c}{close}");
                self.replace_with_caret(sel.head, sel.head, &pair, sel.head + 1, EditKind::Typing);
                // The pair is not a plain run of typing: close the group so the next char starts fresh.
                self.group_broken = true;
                return;
            }
        }
        let mut s = [0u8; 4];
        let (from, to) = (sel.from(), sel.to());
        let kind = if sel.is_empty() { EditKind::Typing } else { EditKind::Other };
        self.replace(from, to, c.encode_utf8(&mut s), kind);
    }

    /// Backspace: deletes the selection; else an empty bracket pair around the caret
    /// (`deleteBracketPair`); else back to the previous indent stop inside leading whitespace;
    /// else one char.
    pub fn backspace(&mut self) {
        let sel = self.sel;
        if !sel.is_empty() {
            return self.replace(sel.from(), sel.to(), "", EditKind::Other);
        }
        let p = sel.head;
        if p == 0 {
            return;
        }
        let prev = self.rope.char(p - 1);
        if let (Some(close), Some(next)) = (closing_of(prev), self.char_at(p)) {
            if close == next {
                return self.replace(p - 1, p + 1, "", EditKind::DeleteBackward);
            }
        }
        let (line, col) = self.char_to_line_col(p);
        let before: String = self.line_text(line).chars().take(col).collect();
        if col > 0 && before.chars().all(|c| c == ' ') {
            let unit = INDENT_UNIT.len();
            let target = (col - 1) / unit * unit;
            return self.replace(p - (col - target), p, "", EditKind::DeleteBackward);
        }
        self.replace(p - 1, p, "", EditKind::DeleteBackward);
    }

    pub fn delete_forward(&mut self) {
        let sel = self.sel;
        if !sel.is_empty() {
            return self.replace(sel.from(), sel.to(), "", EditKind::Other);
        }
        if sel.head < self.len_chars() {
            self.replace_with_caret(sel.head, sel.head + 1, "", sel.head, EditKind::DeleteForward);
        }
    }

    /// Ctrl-Backspace: delete to the start of the word group (or the selection).
    pub fn delete_word_backward(&mut self) {
        if !self.sel.is_empty() {
            return self.backspace();
        }
        let p = self.sel.head;
        let to = self.word_left_of(p);
        if to < p {
            self.replace(to, p, "", EditKind::Other);
        }
    }
    pub fn delete_word_forward(&mut self) {
        if !self.sel.is_empty() {
            return self.delete_forward();
        }
        let p = self.sel.head;
        let to = self.word_right_of(p);
        if to > p {
            self.replace_with_caret(p, to, "", p, EditKind::Other);
        }
    }

    /// Leading whitespace of a line.
    pub fn line_indent(&self, line: usize) -> String {
        self.line_text(line).chars().take_while(|c| *c == ' ' || *c == '\t').collect()
    }

    /// Enter: newline copying the line's indent, one unit more after an opening bracket; between
    /// a bracket pair (`{|}`) the closing bracket goes on its own line (CodeMirror
    /// `insertNewlineAndIndent`). Trailing spaces before the caret are dropped, like CodeMirror.
    pub fn newline(&mut self) {
        let (from, to) = (self.sel.from(), self.sel.to());
        let (line, _) = self.char_to_line_col(from);
        let indent = self.line_indent(line);
        // Drop whitespace before the caret on this line (but not into the indentation itself).
        let line_start = self.line_start(line);
        let mut cut = from;
        while cut > line_start + indent.chars().count() && matches!(self.rope.char(cut - 1), ' ' | '\t') {
            cut -= 1;
        }
        let prev = if cut > line_start { Some(self.rope.char(cut - 1)) } else { None };
        let next = self.char_at(to);
        let opens = prev.is_some_and(is_open_bracket);
        let text;
        let caret;
        if opens && next.is_some_and(|n| prev.and_then(bracket_partner) == Some(n)) {
            let inner = format!("{indent}{INDENT_UNIT}");
            text = format!("\n{inner}\n{indent}");
            caret = cut + 1 + inner.chars().count();
        } else if opens {
            text = format!("\n{indent}{INDENT_UNIT}");
            caret = cut + text.chars().count();
        } else {
            text = format!("\n{indent}");
            caret = cut + text.chars().count();
        }
        self.replace_with_caret(cut, to, &text, caret, EditKind::Other);
    }

    /// Mod-Enter: new empty line below the current one, caret on it (`insertBlankLine`).
    pub fn insert_blank_line(&mut self) {
        let line = self.rope.char_to_line(self.sel.head);
        let end = self.line_end(line);
        let indent = self.line_indent(line);
        let text = format!("\n{indent}");
        self.replace(end, end, &text, EditKind::Other);
    }

    /// Mod-]: indent every selected line by one unit.
    pub fn indent_more(&mut self) {
        let (l1, l2) = self.selected_lines();
        let unit = INDENT_UNIT.chars().count();
        let changes: Vec<_> = (l1..=l2)
            .map(|l| {
                let s = self.line_start(l);
                (s, s, INDENT_UNIT.to_string())
            })
            .collect();
        let sel = self.sel;
        // Every position at or after the start of an indented line moves right by one unit per
        // indented line at or before it.
        let shift = |p: usize| {
            let lp = self.rope.char_to_line(p);
            if lp < l1 {
                p
            } else {
                p + unit * (lp.min(l2) - l1 + 1)
            }
        };
        let new_sel = Selection::new(shift(sel.anchor), shift(sel.head));
        self.apply_changes(changes, new_sel);
    }

    /// Tab: with a selection, indent every selected line ([`Self::indent_more`]); without one,
    /// insert spaces up to the next multiple of the indent unit (soft tab, never a `\t`).
    pub fn insert_tab(&mut self) {
        if !self.sel.is_empty() {
            return self.indent_more();
        }
        let unit = INDENT_UNIT.chars().count();
        let (_, col) = self.char_to_line_col(self.sel.head);
        let n = unit - col % unit;
        let at = self.sel.head;
        self.replace(at, at, &" ".repeat(n), EditKind::Other);
    }

    /// Mod-[: remove up to one unit of indentation from every selected line.
    pub fn indent_less(&mut self) {
        let (l1, l2) = self.selected_lines();
        let unit = INDENT_UNIT.chars().count();
        let mut changes = Vec::new();
        let mut removed_per_line = Vec::new();
        for l in l1..=l2 {
            let n = self.line_indent(l).chars().take(unit).count();
            removed_per_line.push((l, n));
            if n > 0 {
                let s = self.line_start(l);
                changes.push((s, s + n, String::new()));
            }
        }
        let map = |p: usize| {
            let mut out = p;
            for &(l, n) in &removed_per_line {
                let s = self.line_start(l);
                if p >= s + n {
                    out -= n;
                } else if p > s {
                    out -= p - s;
                }
            }
            out
        };
        let new_sel = Selection::new(map(self.sel.anchor), map(self.sel.head));
        self.apply_changes(changes, new_sel);
    }

    /// Mod-/: toggle `//` line comments on the selected lines (CodeMirror `toggleLineComment`):
    /// if every non-blank line is commented, remove `// ` (or `//`); otherwise add `// ` at the
    /// smallest indentation.
    pub fn toggle_line_comment(&mut self) {
        let (l1, l2) = self.selected_lines();
        let lines: Vec<(usize, String)> = (l1..=l2).map(|l| (l, self.line_text(l))).collect();
        let non_blank: Vec<&(usize, String)> = lines.iter().filter(|(_, t)| !t.trim().is_empty()).collect();
        if non_blank.is_empty() {
            return;
        }
        let all_commented = non_blank.iter().all(|(_, t)| t.trim_start().starts_with("//"));
        let mut changes = Vec::new();
        if all_commented {
            for (l, t) in &non_blank {
                let ind = t.chars().take_while(|c| *c == ' ' || *c == '\t').count();
                let rest: String = t.chars().skip(ind + 2).collect();
                let len = if rest.starts_with(' ') { 3 } else { 2 };
                let s = self.line_start(*l) + ind;
                changes.push((s, s + len, String::new()));
            }
        } else {
            let min_ind = non_blank
                .iter()
                .map(|(_, t)| t.chars().take_while(|c| *c == ' ' || *c == '\t').count())
                .min()
                .unwrap_or(0);
            for (l, _) in &non_blank {
                let s = self.line_start(*l) + min_ind;
                changes.push((s, s, "// ".to_string()));
            }
        }
        // Map the selection through the changes (changes are sorted, original coordinates).
        let map = |p: usize| {
            let mut delta: isize = 0;
            for (from, to, ins) in &changes {
                if *from < p || (*from == p && !ins.is_empty() && p != self.sel.from()) {
                    let removed = (*to).min(p.max(*from)) - from;
                    delta += ins.chars().count() as isize - removed as isize;
                }
            }
            (p as isize + delta).max(0) as usize
        };
        let new_sel = Selection::new(map(self.sel.anchor), map(self.sel.head));
        self.apply_changes(changes, new_sel);
    }

    /// Mod-Shift-k: delete the selected lines.
    pub fn delete_line(&mut self) {
        let (l1, l2) = self.selected_lines();
        let mut from = self.line_start(l1);
        let to = if l2 + 1 < self.line_count() {
            self.line_start(l2 + 1)
        } else {
            // Last line: also eat the preceding break.
            from = from.saturating_sub(if l1 > 0 { 1 } else { 0 });
            self.len_chars()
        };
        let (_, col) = self.char_to_line_col(self.sel.head);
        self.replace(from, to, "", EditKind::Other);
        let line = l1.min(self.line_count() - 1);
        let p = self.line_col_to_char(line, col);
        self.set_caret_after_edit(p);
    }

    /// Repositions the caret right after an edit and keeps the undo group's `sel_after` in sync.
    fn set_caret_after_edit(&mut self, p: usize) {
        self.sel = Selection::caret(p);
        if let Some(g) = self.undo.last_mut() {
            g.sel_after = self.sel;
        }
    }

    /// Alt-Up / Alt-Down: move the selected lines up (`-1`) or down (`+1`).
    pub fn move_lines(&mut self, dir: isize) {
        let (l1, l2) = self.selected_lines();
        if (dir < 0 && l1 == 0) || (dir > 0 && l2 + 1 >= self.line_count()) {
            return;
        }
        let block_from = self.line_start(l1);
        let block_to = self.line_end(l2);
        let block = self.slice(block_from, block_to);
        let sel = self.sel;
        if dir < 0 {
            let other_from = self.line_start(l1 - 1);
            let other = self.slice(other_from, block_from - 1);
            let new = format!("{block}\n{other}");
            let shift = other.chars().count() + 1;
            self.apply_changes(
                vec![(other_from, block_to, new)],
                Selection::new(sel.anchor - shift, sel.head - shift),
            );
        } else {
            let other_to = self.line_end(l2 + 1);
            let other = self.slice(block_to + 1, other_to);
            let new = format!("{other}\n{block}");
            let shift = other.chars().count() + 1;
            self.apply_changes(
                vec![(block_from, other_to, new)],
                Selection::new(sel.anchor + shift, sel.head + shift),
            );
        }
    }

    /// Shift-Alt-Up / Shift-Alt-Down: duplicate the selected lines above/below.
    pub fn copy_lines(&mut self, dir: isize) {
        let (l1, l2) = self.selected_lines();
        let from = self.line_start(l1);
        let to = self.line_end(l2);
        let block = self.slice(from, to);
        let sel = self.sel;
        let shift = block.chars().count() + 1;
        if dir < 0 {
            // Insert copy below the block; the caret stays on the upper (original) copy.
            self.apply_changes(vec![(to, to, format!("\n{block}"))], sel);
        } else {
            self.apply_changes(
                vec![(to, to, format!("\n{block}"))],
                Selection::new(sel.anchor + shift, sel.head + shift),
            );
        }
    }

    // ---- brackets --------------------------------------------------------------------------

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

#[cfg(test)]
mod tests {
    use super::*;

    fn buf(s: &str) -> Buffer {
        // `|` marks the caret; `[`…`]` is not used to keep bracket tests unambiguous.
        let pos = s.chars().position(|c| c == '|');
        let text: String = s.chars().filter(|c| *c != '|').collect();
        let mut b = Buffer::new(&text);
        if let Some(p) = pos {
            b.set_cursor(p);
        }
        b
    }
    fn show(b: &Buffer) -> String {
        let mut t: Vec<char> = b.text().chars().collect();
        let s = b.selection();
        if s.is_empty() {
            t.insert(s.head, '|');
        } else {
            t.insert(s.to(), '>');
            t.insert(s.from(), '<');
        }
        t.into_iter().collect()
    }

    #[test]
    fn insert_delete_multibyte_vietnamese() {
        let mut b = buf("Tiếng Việt|");
        b.insert_text(" có dấu");
        assert_eq!(b.text(), "Tiếng Việt có dấu");
        assert_eq!(b.len_chars(), 17);
        b.backspace();
        assert_eq!(b.text(), "Tiếng Việt có dấ");
        b.set_cursor(3); // after "Tiế"
        b.delete_forward();
        assert_eq!(b.text(), "Tiếg Việt có dấ");
        b.move_left(false);
        b.backspace();
        assert_eq!(show(&b), "T|ếg Việt có dấ");
    }

    #[test]
    fn edits_report_bytes_and_points() {
        let mut b = buf("ệ\nab|");
        b.insert_text("ữ");
        let e = b.take_edits();
        assert_eq!(e.len(), 1);
        let e = e[0];
        // "ệ" = 3 bytes, "\n" = 1, "ab" = 2 → byte 6, row 1 col 2.
        assert_eq!((e.start_char, e.old_end_char, e.new_end_char), (4, 4, 5));
        assert_eq!((e.start_byte, e.old_end_byte, e.new_end_byte), (6, 6, 9));
        assert_eq!(e.start_point, BytePoint { row: 1, column: 2 });
        assert_eq!(e.new_end_point, BytePoint { row: 1, column: 5 });
        assert!(b.take_edits().is_empty());
    }

    #[test]
    fn newline_normalisation() {
        let mut b = Buffer::new("a\r\nb\rc");
        assert_eq!(b.text(), "a\nb\nc");
        assert_eq!(b.line_count(), 3);
        b.set_cursor(b.len_chars());
        b.insert_text("\r\nd");
        assert_eq!(b.text(), "a\nb\nc\nd");
    }

    #[test]
    fn line_col_conversion() {
        let b = buf("ab\nđẹp\n\nx");
        assert_eq!(b.line_count(), 4);
        assert_eq!(b.char_to_line_col(0), (0, 0));
        assert_eq!(b.char_to_line_col(3), (1, 0));
        assert_eq!(b.char_to_line_col(5), (1, 2));
        assert_eq!(b.char_to_line_col(7), (2, 0));
        assert_eq!(b.char_to_line_col(99), (3, 1));
        assert_eq!(b.line_col_to_char(1, 2), 5);
        assert_eq!(b.line_col_to_char(1, 99), 6, "column clamps to line length");
        assert_eq!(b.line_col_to_char(99, 0), 8, "line clamps to last line");
        assert_eq!(b.line_text(1), "đẹp");
        assert_eq!(b.line_len(2), 0);
    }

    #[test]
    fn selection_and_movement() {
        let mut b = buf("hello wor|ld");
        b.move_left(true);
        b.move_left(true);
        assert_eq!(b.selected_text(), "or");
        b.move_right(false);
        assert_eq!(show(&b), "hello wor|ld", "collapses to selection end");
        b.move_line_start(false);
        assert_eq!(b.selection().head, 0);
        b.move_line_end(true);
        assert_eq!(b.selected_text(), "hello world");
    }

    #[test]
    fn home_toggles_between_indent_and_column_zero() {
        let mut b = buf("    foo|");
        b.move_line_start(false);
        assert_eq!(b.selection().head, 4);
        b.move_line_start(false);
        assert_eq!(b.selection().head, 0);
        b.move_line_start(false);
        assert_eq!(b.selection().head, 4);
    }

    #[test]
    fn vertical_movement_keeps_goal_column() {
        let mut b = buf("abcdef|\nab\nabcdefgh");
        b.move_vertical(1, false);
        assert_eq!(b.char_to_line_col(b.selection().head), (1, 2));
        b.move_vertical(1, false);
        assert_eq!(b.char_to_line_col(b.selection().head), (2, 6));
        b.move_vertical(5, false);
        assert_eq!(b.selection().head, b.len_chars());
        b.move_vertical(-10, false);
        assert_eq!(b.selection().head, 0);
    }

    #[test]
    fn word_movement() {
        let mut b = buf("|db.users.find({ age: 1 })");
        b.move_word_right(false);
        assert_eq!(b.selection().head, 2); // "db"
        b.move_word_right(false);
        assert_eq!(b.selection().head, 3); // "."
        b.move_word_right(false);
        assert_eq!(b.selection().head, 8); // "users"
        b.set_cursor(b.len_chars());
        b.move_word_left(false);
        assert_eq!(b.selection().head, b.len_chars() - 2, "skips space then the closing brackets");
        let b2 = buf("café_ngon trời");
        assert_eq!(b2.word_right_of(0), 9);
        assert_eq!(b2.word_at(11), (10, 14));
        assert_eq!(b2.word_left_of(14), 10);
    }

    #[test]
    fn word_movement_stops_at_line_breaks() {
        let b = buf("ab  \n  cd");
        assert_eq!(b.word_right_of(2), 4, "skip spaces, stop before the break");
        assert_eq!(b.word_right_of(4), 5, "the break itself is one step");
        assert_eq!(b.word_left_of(7), 5);
        assert_eq!(b.word_left_of(5), 4);
    }

    #[test]
    fn typing_groups_into_one_undo_step() {
        let mut b = buf("|");
        for c in "hello".chars() {
            b.type_char(c);
        }
        b.type_char(' ');
        b.type_char('x');
        assert_eq!(b.text(), "hello x");
        assert!(b.undo());
        assert_eq!(b.text(), "");
        assert!(!b.undo());
        assert!(b.redo());
        assert_eq!(show(&b), "hello x|");
    }

    #[test]
    fn cursor_move_breaks_typing_group() {
        let mut b = buf("|");
        b.type_char('a');
        b.type_char('b');
        b.move_left(false);
        b.move_right(false);
        b.type_char('c');
        assert_eq!(b.text(), "abc");
        b.undo();
        assert_eq!(b.text(), "ab");
        b.undo();
        assert_eq!(b.text(), "");
    }

    #[test]
    fn backspaces_group_and_undo_restores_selection() {
        let mut b = buf("abcdef|");
        b.backspace();
        b.backspace();
        b.backspace();
        assert_eq!(b.text(), "abc");
        b.undo();
        assert_eq!(show(&b), "abcdef|");
        let mut b = buf("abcdef");
        b.set_selection(1, 4);
        b.insert_text("Z");
        assert_eq!(b.text(), "aZef");
        b.undo();
        assert_eq!(b.text(), "abcdef");
        assert_eq!(b.selection(), Selection::new(1, 4));
    }

    #[test]
    fn delete_forward_groups() {
        let mut b = buf("|abcd");
        b.delete_forward();
        b.delete_forward();
        assert_eq!(show(&b), "|cd");
        b.undo();
        assert_eq!(b.text(), "abcd");
    }

    #[test]
    fn new_edit_clears_redo() {
        let mut b = buf("|");
        b.insert_text("a");
        b.undo();
        assert!(b.can_redo());
        b.insert_text("b");
        assert!(!b.can_redo());
    }

    #[test]
    fn newline_copies_indent_and_indents_after_bracket() {
        let mut b = buf("  foo|");
        b.newline();
        assert_eq!(show(&b), "  foo\n  |");
        let mut b = buf("db.c.find(|");
        b.newline();
        assert_eq!(show(&b), "db.c.find(\n  |");
        let mut b = buf("  x = [|");
        b.newline();
        assert_eq!(show(&b), "  x = [\n    |");
    }

    #[test]
    fn newline_between_brackets_splits_pair() {
        let mut b = buf("find({|})");
        b.newline();
        assert_eq!(show(&b), "find({\n  |\n})");
        b.undo();
        assert_eq!(show(&b), "find({|})");
    }

    #[test]
    fn newline_drops_trailing_spaces_before_caret() {
        let mut b = buf("  a   |");
        b.newline();
        assert_eq!(show(&b), "  a\n  |");
    }

    #[test]
    fn auto_close_brackets_and_quotes() {
        let mut b = buf("|");
        b.type_char('(');
        assert_eq!(show(&b), "(|)");
        b.type_char('{');
        assert_eq!(show(&b), "({|})");
        b.type_char('"');
        assert_eq!(show(&b), "({\"|\"})");
        b.type_char('a');
        b.type_char('"');
        assert_eq!(show(&b), "({\"a\"|})", "steps over the closing quote");
        b.type_char('}');
        b.type_char(')');
        assert_eq!(show(&b), "({\"a\"})|");
    }

    #[test]
    fn no_auto_close_before_word_or_after_word_quote() {
        let mut b = buf("|abc");
        b.type_char('(');
        assert_eq!(show(&b), "(|abc");
        let mut b = buf("don|");
        b.type_char('\'');
        assert_eq!(show(&b), "don'|");
    }

    #[test]
    fn bracket_wraps_selection() {
        let mut b = buf("x = abc");
        b.set_selection(4, 7);
        b.type_char('[');
        assert_eq!(b.text(), "x = [abc]");
        assert_eq!(b.selected_text(), "abc");
    }

    #[test]
    fn backspace_deletes_empty_pair_and_indent_units() {
        let mut b = buf("f(|)");
        b.backspace();
        assert_eq!(show(&b), "f|");
        let mut b = buf("     |x");
        b.backspace();
        assert_eq!(show(&b), "    |x", "to previous indent stop");
        b.backspace();
        assert_eq!(show(&b), "  |x");
    }

    #[test]
    fn word_deletion() {
        let mut b = buf("db.users|");
        b.delete_word_backward();
        assert_eq!(show(&b), "db.|");
        let mut b = buf("|foo bar");
        b.delete_word_forward();
        assert_eq!(show(&b), "| bar");
    }

    #[test]
    fn matching_bracket_before_and_after_caret() {
        let b = buf("f({ a: [1] })|");
        assert_eq!(b.matching_bracket(), Some(BracketMatch { at: 12, partner: Some(1) }));
        let b = buf("f|({ a: [1] })");
        assert_eq!(b.matching_bracket(), Some(BracketMatch { at: 1, partner: Some(12) }));
        let b = buf("f({ a: [1] |");
        assert_eq!(b.matching_bracket(), None);
        let b = buf("(|");
        assert_eq!(b.matching_bracket(), Some(BracketMatch { at: 0, partner: None }));
        let mut b = buf("|(ab)");
        b.cursor_matching_bracket(false);
        assert_eq!(b.selection().head, 3, "before `(` -> before `)`");
        let mut b = buf("(ab)|");
        b.cursor_matching_bracket(false);
        assert_eq!(b.selection().head, 1, "after `)` -> after `(`");
    }

    #[test]
    fn indent_more_and_less() {
        let mut b = buf("a\nb\nc");
        b.set_selection(0, 3); // lines 0..=1
        b.indent_more();
        assert_eq!(b.text(), "  a\n  b\nc");
        assert_eq!(b.selected_text(), "  a\n  b".chars().skip(2).collect::<String>());
        b.indent_less();
        assert_eq!(b.text(), "a\nb\nc");
        b.undo();
        assert_eq!(b.text(), "  a\n  b\nc");
    }

    #[test]
    fn tab_inserts_to_next_stop_or_indents_selection() {
        let mut b = buf("a|b");
        b.insert_tab();
        assert_eq!(show(&b), "a |b", "col 1 -> next stop at 2");
        b.insert_tab();
        assert_eq!(show(&b), "a   |b");
        let mut b = buf("x\ny");
        b.set_selection(0, 3);
        b.insert_tab();
        assert_eq!(b.text(), "  x\n  y", "selection indents whole lines");
        b.undo();
        assert_eq!(b.text(), "x\ny");
    }

    #[test]
    fn toggle_comment_adds_and_removes() {
        let mut b = buf("  a|\n    b");
        b.set_selection(0, b.len_chars());
        b.toggle_line_comment();
        assert_eq!(b.text(), "  // a\n  //   b");
        b.toggle_line_comment();
        assert_eq!(b.text(), "  a\n    b");
        let mut b = buf("x|");
        b.toggle_line_comment();
        assert_eq!(show(&b), "// x|");
        b.toggle_line_comment();
        assert_eq!(show(&b), "x|");
    }

    #[test]
    fn delete_move_copy_lines() {
        let mut b = buf("one\ntw|o\nthree");
        b.delete_line();
        assert_eq!(b.text(), "one\nthree");
        assert_eq!(b.char_to_line_col(b.selection().head), (1, 2));
        let mut b = buf("one\ntwo|");
        b.delete_line();
        assert_eq!(b.text(), "one");

        let mut b = buf("one\ntw|o\nthree");
        b.move_lines(-1);
        assert_eq!(show(&b), "tw|o\none\nthree");
        b.move_lines(1);
        b.move_lines(1);
        assert_eq!(show(&b), "one\nthree\ntw|o");
        b.move_lines(1);
        assert_eq!(b.text(), "one\nthree\ntwo", "no-op at the end");

        let mut b = buf("a|b\nc");
        b.copy_lines(1);
        assert_eq!(show(&b), "ab\na|b\nc");
        let mut b = buf("a|b\nc");
        b.copy_lines(-1);
        assert_eq!(show(&b), "a|b\nab\nc");
    }

    #[test]
    fn select_line_and_all() {
        let mut b = buf("ab\nc|d\nef");
        b.select_line();
        assert_eq!(b.selected_text(), "cd\n");
        b.select_all();
        assert_eq!(b.selected_text(), "ab\ncd\nef");
    }

    #[test]
    fn insert_blank_line_below() {
        let mut b = buf("  a|bc\nd");
        b.insert_blank_line();
        assert_eq!(show(&b), "  abc\n  |\nd");
    }

    #[test]
    fn set_text_is_one_undo_step() {
        let mut b = buf("old|");
        b.set_text("new text");
        assert_eq!(b.text(), "new text");
        b.undo();
        assert_eq!(b.text(), "old");
    }

    #[test]
    fn undo_redo_emit_edits_for_highlighter() {
        let mut b = buf("|");
        b.insert_text("abc");
        b.take_edits();
        b.undo();
        let e = b.take_edits();
        assert_eq!(e.len(), 1);
        assert_eq!((e[0].start_byte, e[0].old_end_byte, e[0].new_end_byte), (0, 3, 0));
    }
}

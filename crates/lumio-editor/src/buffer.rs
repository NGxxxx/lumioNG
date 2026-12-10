//! Text model: a `ropey` rope plus one selection (anchor/head), undo/redo with grouping of
//! consecutive typing, auto-indent, bracket auto-close and bracket matching.
//!
//! All positions are **char offsets** (Unicode scalar values), never bytes, so Vietnamese text
//! (`ệ`, `ữ`, …) is one position per character. Line breaks are normalised to `\n` on the way in
//! (as CodeMirror does), so rope lines match tree-sitter rows exactly.

use ropey::Rope;

mod brackets;
mod commands;

pub use brackets::BracketMatch;

/// Indentation unit (CodeMirror default: two spaces).
pub const INDENT_UNIT: &str = "  ";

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

impl UndoGroup {
    fn bytes(&self) -> usize {
        self.changes.iter().map(|c| c.removed.len() + c.inserted.len()).sum()
    }
}

/// Undo history bounds: the oldest groups drop past either one (the newest is always kept).
pub const UNDO_MAX_GROUPS: usize = 500;
pub const UNDO_MAX_BYTES: usize = 8 << 20;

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


#[derive(Debug, Default)]
pub struct Buffer {
    rope: Rope,
    sel: Selection,
    undo: Vec<UndoGroup>,
    redo: Vec<UndoGroup>,
    /// Text bytes held by `undo` (see [`UNDO_MAX_BYTES`]).
    undo_bytes: usize,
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
            self.undo_bytes += change.removed.len() + change.inserted.len();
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
            self.push_group(UndoGroup { kind, changes: vec![change], sel_before, sel_after: self.sel });
        }
        self.group_broken = false;
        self.trim_undo();
    }

    fn push_group(&mut self, g: UndoGroup) {
        self.undo_bytes += g.bytes();
        self.undo.push(g);
    }

    /// Drops the oldest undo groups past [`UNDO_MAX_GROUPS`] / [`UNDO_MAX_BYTES`], keeping the newest.
    fn trim_undo(&mut self) {
        let mut drop = 0;
        while self.undo.len() - drop > 1 && (self.undo.len() - drop > UNDO_MAX_GROUPS || self.undo_bytes > UNDO_MAX_BYTES) {
            self.undo_bytes -= self.undo[drop].bytes();
            drop += 1;
        }
        self.undo.drain(..drop);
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
    /// Only the span between the common prefix and suffix is changed, so undo keeps just that.
    pub fn set_text(&mut self, text: &str) {
        let text = normalize_newlines(text);
        let n = self.len_chars();
        let (mut pre_c, mut pre_b) = (0, 0);
        for (a, b) in self.rope.chars().zip(text.chars()) {
            if a != b {
                break;
            }
            pre_c += 1;
            pre_b += b.len_utf8();
        }
        let (mut suf_c, mut suf_b) = (0, 0);
        let mut old = self.rope.chars_at(n);
        for b in text[pre_b..].chars().rev() {
            if suf_c == n - pre_c || old.prev() != Some(b) {
                break;
            }
            suf_c += 1;
            suf_b += b.len_utf8();
        }
        let caret = pre_c + text[pre_b..].chars().count();
        self.replace_with_caret(pre_c, n - suf_c, &text[pre_b..text.len() - suf_b], caret, EditKind::Other);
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
        self.push_group(UndoGroup { kind: EditKind::Other, changes: recorded, sel_before, sel_after: self.sel });
        self.group_broken = true;
        self.trim_undo();
    }

    /// Undo one group. Returns false if nothing to undo.
    pub fn undo(&mut self) -> bool {
        let Some(g) = self.undo.pop() else { return false };
        self.undo_bytes -= g.bytes();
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
        self.push_group(g);
        self.group_broken = true;
        true
    }
}

#[cfg(test)]
mod tests;

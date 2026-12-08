//! Editing commands bound to keys: typing with auto-close, deletion, indentation, comments and
//! line operations. Each is one undo step (typing and deletes may merge, see [`EditKind`]).

use super::brackets::{bracket_partner, closing_of, is_close_bracket, is_open_bracket};
use super::{class_of, Buffer, Change, CharClass, EditKind, Selection, INDENT_UNIT};

impl Buffer {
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
}

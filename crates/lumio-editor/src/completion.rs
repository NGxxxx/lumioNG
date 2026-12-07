//! Completion popup model: the list from a completion source, prefix filtering, the selected row,
//! and accepting an item — including CodeMirror-style snippets such as `find(${})`, which put the
//! caret between the parentheses (what `QueryTab.svelte`'s `toCM` builds for method and cursor
//! completions).
//!
//! The completion SOURCES (`queryComplete` / `pipelineComplete` ports) live in the app; they plug
//! in through [`CompletionSource`] and this module only holds and applies their result.

use std::ops::Range;

use crate::buffer::{Buffer, EditKind};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionItem {
    /// Shown in the popup and matched against the typed prefix.
    pub label: String,
    /// Secondary text shown after the label (CodeMirror `detail`).
    pub detail: Option<String>,
    /// Text inserted instead of `label` (`None` inserts `label`).
    pub apply: Option<String>,
    /// `apply` is a snippet template (`find(${})`, see [`expand_snippet`]).
    pub snippet: bool,
}

impl CompletionItem {
    pub fn plain(label: &str) -> Self {
        Self { label: label.into(), detail: None, apply: None, snippet: false }
    }
    /// A method completion: inserts `label(` + `)` with the caret inside, like `toCM`.
    pub fn method(label: &str, detail: Option<&str>) -> Self {
        Self { label: label.into(), detail: detail.map(Into::into), apply: Some(format!("{label}(${{}})")), snippet: true }
    }
}

/// What a source found: the items and the char range they replace (CodeMirror `from`/`to`).
/// `to` is usually the caret; text typed while the popup is open extends the range.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompletionResult {
    pub from: usize,
    pub to: usize,
    pub items: Vec<CompletionItem>,
}

/// Host-provided completion source. `text` is the whole document, `caret` a CHAR offset into it,
/// `explicit` is true for Ctrl+Space (false when triggered by typing a word character).
/// `None` (or no items) means nothing to offer; the popup stays closed.
///
/// Closures `Fn(&str, usize, bool) -> Option<CompletionResult>` implement it.
pub trait CompletionSource {
    fn complete(&self, text: &str, caret: usize, explicit: bool) -> Option<CompletionResult>;
}

impl<F: Fn(&str, usize, bool) -> Option<CompletionResult>> CompletionSource for F {
    fn complete(&self, text: &str, caret: usize, explicit: bool) -> Option<CompletionResult> {
        self(text, caret, explicit)
    }
}

/// Expands a CodeMirror snippet template. Supports `${}` / `#{}` (empty field) and `${name}` /
/// `#{name}` (field pre-filled with `name`); `\{` and `\}` are literal braces. Returns the text
/// and the char range of the FIRST field (empty range = caret position); without fields, the
/// range is the end of the text.
pub fn expand_snippet(template: &str) -> (String, Range<usize>) {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::new();
    let mut out_len = 0usize;
    let mut first: Option<Range<usize>> = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && i + 1 < chars.len() && matches!(chars[i + 1], '{' | '}') {
            out.push(chars[i + 1]);
            out_len += 1;
            i += 2;
            continue;
        }
        if (c == '$' || c == '#') && i + 1 < chars.len() && chars[i + 1] == '{' {
            if let Some(close) = chars[i + 2..].iter().position(|&x| x == '}') {
                let name: String = chars[i + 2..i + 2 + close].iter().collect();
                // CodeMirror allows `${1:name}`; keep only the name part.
                let name = match name.split_once(':') {
                    Some((idx, rest)) if idx.chars().all(|d| d.is_ascii_digit()) => rest.to_string(),
                    _ if name.chars().all(|d| d.is_ascii_digit()) => String::new(),
                    _ => name,
                };
                let start = out_len;
                out.push_str(&name);
                out_len += name.chars().count();
                if first.is_none() {
                    first = Some(start..out_len);
                }
                i += 2 + close + 1;
                continue;
            }
        }
        out.push(c);
        out_len += 1;
        i += 1;
    }
    let field = first.unwrap_or(out_len..out_len);
    (out, field)
}

/// CodeMirror `validFor: /^[\w$.]*$/` from QueryTab: the popup stays open (and is only
/// re-filtered) while the typed text since `from` matches.
pub fn valid_for(typed: &str) -> bool {
    typed.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$' || c == '.')
}

/// Popup state. Closed by default.
#[derive(Clone, Debug, Default)]
pub struct Completion {
    open: bool,
    /// Char offset where the completed word starts (the source's `from`).
    from: usize,
    /// Chars after the caret that the source asked to replace too (its `to` past the caret).
    extra_to: usize,
    items: Vec<CompletionItem>,
    /// Indices into `items` that match the current prefix.
    filtered: Vec<usize>,
    selected: usize,
    /// Bumped whenever the visible list or the selection changes (the view re-pushes on change).
    revision: u64,
}

/// Rows moved by PageUp/PageDown (ASSUMPTION: CodeMirror derives it from the popup height; a
/// fixed page keeps the model pure).
pub const PAGE_SIZE: usize = 8;

impl Completion {
    pub fn is_open(&self) -> bool {
        self.open
    }
    pub fn from(&self) -> usize {
        self.from
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    /// Opens with a source result; `caret` is where the caret was when the source ran.
    pub fn open_result(&mut self, r: CompletionResult, caret: usize, prefix: &str) {
        self.open(r.from, r.items, prefix);
        self.extra_to = r.to.saturating_sub(caret);
    }
    /// Opens with a source result. Items not matching `prefix` are hidden; an empty filtered list
    /// leaves the popup closed.
    pub fn open(&mut self, from: usize, items: Vec<CompletionItem>, prefix: &str) {
        self.revision += 1;
        self.extra_to = 0;
        self.from = from;
        self.items = items;
        self.open = true;
        self.set_prefix(prefix);
    }
    /// Re-filters by the text typed since `from` (case-insensitive prefix match, the same rule
    /// as `queryComplete.ts`'s filter). Keeps the selection on the same item when it survives.
    pub fn set_prefix(&mut self, prefix: &str) {
        if !valid_for(prefix) {
            return self.close();
        }
        self.revision += 1;
        let keep = self.filtered.get(self.selected).copied();
        let p = prefix.to_lowercase();
        self.filtered =
            (0..self.items.len()).filter(|&i| self.items[i].label.to_lowercase().starts_with(&p)).collect();
        self.selected = keep.and_then(|k| self.filtered.iter().position(|&i| i == k)).unwrap_or(0);
        if self.filtered.is_empty() {
            self.open = false;
        }
    }
    pub fn close(&mut self) {
        if self.open || !self.items.is_empty() {
            self.revision += 1;
        }
        self.open = false;
        self.extra_to = 0;
        self.filtered.clear();
        self.items.clear();
        self.selected = 0;
    }
    /// The visible items, in order.
    pub fn visible(&self) -> impl Iterator<Item = &CompletionItem> {
        self.filtered.iter().map(|&i| &self.items[i])
    }
    pub fn visible_len(&self) -> usize {
        self.filtered.len()
    }
    pub fn selected_index(&self) -> usize {
        self.selected
    }
    pub fn selected_item(&self) -> Option<&CompletionItem> {
        self.filtered.get(self.selected).map(|&i| &self.items[i])
    }
    /// Arrow keys: wraps around at both ends (CodeMirror behaviour).
    pub fn move_selection(&mut self, delta: isize) {
        let n = self.filtered.len() as isize;
        if n == 0 {
            return;
        }
        self.selected = (self.selected as isize + delta).rem_euclid(n) as usize;
        self.revision += 1;
    }
    /// PageUp/PageDown: moves by [`PAGE_SIZE`], clamped (no wrap).
    pub fn move_page(&mut self, pages: isize) {
        let n = self.filtered.len();
        if n == 0 {
            return;
        }
        let t = self.selected as isize + pages * PAGE_SIZE as isize;
        self.selected = t.clamp(0, n as isize - 1) as usize;
        self.revision += 1;
    }
    /// Sets the selected row directly (mouse hover/click).
    pub fn select(&mut self, index: usize) {
        if index < self.filtered.len() {
            self.selected = index;
            self.revision += 1;
        }
    }

    /// Inserts the selected item, replacing `[from, caret + extra_to)`, and closes the popup. Snippets put
    /// the caret on their first field. Returns false when nothing was applied.
    pub fn accept(&mut self, buf: &mut Buffer) -> bool {
        let Some(item) = self.selected_item().cloned() else { return false };
        let to = (buf.selection().head.max(self.from) + self.extra_to).min(buf.len_chars());
        let insert = item.apply.as_deref().unwrap_or(&item.label);
        let (text, field) = if item.snippet {
            expand_snippet(insert)
        } else {
            let n = insert.chars().count();
            (insert.to_string(), n..n)
        };
        let from = self.from;
        buf.replace_with_caret(from, to, &text, from + field.end, EditKind::Other);
        if !field.is_empty() {
            // A pre-filled field is selected so typing replaces it.
            buf.set_selection(from + field.start, from + field.end);
        }
        self.close();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::Selection;

    #[test]
    fn snippet_expansion() {
        assert_eq!(expand_snippet("find(${})"), ("find()".into(), 5..5));
        assert_eq!(expand_snippet("sort(${spec})"), ("sort(spec)".into(), 5..9));
        assert_eq!(expand_snippet("x(#{1:a}, ${2:b})"), ("x(a, b)".into(), 2..3));
        assert_eq!(expand_snippet("plain"), ("plain".into(), 5..5));
        assert_eq!(expand_snippet("o(\\{${}\\})"), ("o({})".into(), 3..3));
        assert_eq!(expand_snippet("tìm(${})"), ("tìm()".into(), 4..4), "char offsets, not bytes");
    }

    fn items() -> Vec<CompletionItem> {
        vec![
            CompletionItem::method("find", Some("cursor")),
            CompletionItem::method("findOne", None),
            CompletionItem::method("aggregate", None),
            CompletionItem::plain("users"),
        ]
    }

    #[test]
    fn filter_and_select() {
        let mut c = Completion::default();
        c.open(10, items(), "fi");
        assert!(c.is_open());
        let labels: Vec<_> = c.visible().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["find", "findOne"]);
        c.move_selection(1);
        assert_eq!(c.selected_item().unwrap().label, "findOne");
        c.move_selection(1);
        assert_eq!(c.selected_index(), 0, "wraps");
        c.move_selection(-1);
        assert_eq!(c.selected_index(), 1, "wraps backwards");
        c.set_prefix("FINDO");
        assert_eq!(c.visible_len(), 1);
        assert_eq!(c.selected_item().unwrap().label, "findOne", "selection follows the item");
        c.set_prefix("zzz");
        assert!(!c.is_open(), "no match closes");
    }

    #[test]
    fn invalid_typed_text_closes() {
        let mut c = Completion::default();
        c.open(0, items(), "");
        assert_eq!(c.visible_len(), 4);
        c.set_prefix("find(");
        assert!(!c.is_open());
        assert!(valid_for("db.users$x_1"));
    }

    #[test]
    fn page_moves_clamp() {
        let mut c = Completion::default();
        let many: Vec<_> = (0..20).map(|i| CompletionItem::plain(&format!("f{i:02}"))).collect();
        c.open(0, many, "");
        c.move_page(1);
        assert_eq!(c.selected_index(), PAGE_SIZE);
        c.move_page(5);
        assert_eq!(c.selected_index(), 19);
        c.move_page(-10);
        assert_eq!(c.selected_index(), 0);
    }

    #[test]
    fn accept_method_snippet_puts_caret_inside() {
        let mut b = Buffer::new("db.users.fi");
        b.set_cursor(11);
        let mut c = Completion::default();
        c.open(9, items(), "fi");
        assert!(c.accept(&mut b));
        assert_eq!(b.text(), "db.users.find()");
        assert_eq!(b.selection(), Selection::caret(14));
        assert!(!c.is_open());
        b.undo();
        assert_eq!(b.text(), "db.users.fi");
    }

    #[test]
    fn accept_plain_and_named_field() {
        let mut b = Buffer::new("db.us");
        b.set_cursor(5);
        let mut c = Completion::default();
        c.open(3, items(), "us");
        c.accept(&mut b);
        assert_eq!(b.text(), "db.users");
        assert_eq!(b.selection(), Selection::caret(8));

        let mut b = Buffer::new("x.");
        b.set_cursor(2);
        let mut c = Completion::default();
        c.open(
            2,
            vec![CompletionItem { label: "sort".into(), detail: None, apply: Some("sort(${spec})".into()), snippet: true }],
            "",
        );
        c.accept(&mut b);
        assert_eq!(b.text(), "x.sort(spec)");
        assert_eq!(b.selected_text(), "spec");
    }

    #[test]
    fn apply_text_and_replace_range_past_caret() {
        // Caret inside `fi|nd`; the source replaces the whole word [3, 7).
        let mut b = Buffer::new("db.find(");
        b.set_cursor(5);
        let mut c = Completion::default();
        let item = CompletionItem { label: "findOne".into(), detail: None, apply: Some("findOne".into()), snippet: false };
        c.open_result(CompletionResult { from: 3, to: 7, items: vec![item] }, 5, "fi");
        assert!(c.accept(&mut b));
        assert_eq!(b.text(), "db.findOne(");
        assert_eq!(b.selection(), Selection::caret(10));
    }

    #[test]
    fn closures_are_sources() {
        let src = |text: &str, caret: usize, _explicit: bool| {
            Some(CompletionResult { from: caret, to: caret, items: vec![CompletionItem::plain(text)] })
        };
        let r = src.complete("ab", 2, true).unwrap();
        assert_eq!((r.from, r.items[0].label.as_str()), (2, "ab"));
    }

    #[test]
    fn revision_tracks_visible_changes() {
        let mut c = Completion::default();
        let r0 = c.revision();
        c.open(0, items(), "");
        let r1 = c.revision();
        assert!(r1 > r0);
        c.move_selection(1);
        assert!(c.revision() > r1);
        let r2 = c.revision();
        c.close();
        assert!(c.revision() > r2);
        let r3 = c.revision();
        c.close();
        assert_eq!(c.revision(), r3, "closing a closed popup changes nothing");
    }
}

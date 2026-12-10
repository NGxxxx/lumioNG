//! Toolkit-independent editor state machine: buffer + highlighter + completion + search, driven
//! by [`EditorAction`]s, producing per-line views for rendering. The Slint glue
//! (`widget.rs`) only converts events in and [`LineView`]s out.

use std::ops::Range;

use crate::buffer::{Buffer, TextEdit};
use crate::completion::{Completion, CompletionSource};
use crate::highlight::Highlighter;
use crate::keymap::{map_key, EditorAction, Key, KeyContext, Modifiers};
use crate::search::{self, SearchQuery};
use crate::theme::EditorTheme;

/// Commands the editor cannot run itself; the host (QueryTab) handles them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostCommand {
    Run,
    RunSelection,
    Explain,
    /// js-beautify in the legacy app; the host formats and calls `set_text`.
    Format,
}

/// Search panel buttons / keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchCommand {
    Next,
    Previous,
    Replace,
    ReplaceAll,
}

/// What an action did, so the view layer can refresh only what is needed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Effects {
    /// The document text changed (host `onChange`).
    pub text_changed: bool,
    /// The selection changed (host `onSelectionChange`).
    pub selection_changed: bool,
    /// Edits applied, in order (for structural row add/remove notifications).
    pub edits: Vec<TextEdit>,
    /// Rows whose content/colours may have changed (final coordinates).
    pub dirty_rows: Vec<Range<usize>>,
    /// Put this text on the clipboard.
    pub copy: Option<String>,
    /// Read the clipboard and call [`EditorCore::insert_committed`] with it.
    pub paste: bool,
    /// Open the search panel (prefilled with `EditorCore::search`); `open_replace` focuses the
    /// replace field instead of the search field.
    pub open_search: bool,
    pub open_replace: bool,
    /// Search matches changed (query edited, panel opened/closed): every visible row's marks.
    pub search_changed: bool,
    /// The completion source was asked for a result (explicit Ctrl-Space or typing a word char).
    pub request_completion: bool,
    pub host: Option<HostCommand>,
}

/// One line ready to draw. Columns are char columns.
#[derive(Clone, Debug, PartialEq)]
pub struct LineView {
    pub number: usize,
    /// Consecutive runs covering the whole line: (text, start column, 0xRRGGBB).
    pub runs: Vec<(String, usize, u32)>,
    /// Selected columns on this line; `end` may be `len + 1` when the line break is selected.
    pub selection: Option<(usize, usize)>,
    pub caret: Option<usize>,
    /// Columns of matched (or unmatched) brackets on this line.
    pub brackets: Vec<usize>,
    /// Search matches on this line: (column, length, is the selected match). A match spanning
    /// lines is clipped per line.
    pub marks: Vec<(usize, usize, bool)>,
    pub len: usize,
}

pub struct EditorCore {
    pub buffer: Buffer,
    pub highlighter: Highlighter,
    pub completion: Completion,
    pub search: SearchQuery,
    /// The search panel is open: matches are highlighted.
    pub search_open: bool,
    /// All matches of `search` while the panel is open (char ranges, document order).
    matches: Vec<Range<usize>>,
    pub theme: EditorTheme,
    pub readonly: bool,
    /// Lines moved by PageUp/PageDown (the view sets it from its height).
    pub page_lines: usize,
    /// The last key was Escape (Escape-then-Tab moves focus; see `keymap`).
    after_escape: bool,
    completion_source: Option<Box<dyn CompletionSource>>,
    /// Columns a line view keeps (the horizontally visible part plus a margin; all by default):
    /// a 1 MB line is not shaped whole each time its row is drawn (r456).
    pub col_window: Range<usize>,
}

impl EditorCore {
    pub fn new(text: &str, theme: EditorTheme) -> Self {
        let buffer = Buffer::new(text);
        let mut highlighter = Highlighter::new();
        highlighter.parse_full(buffer.rope());
        Self {
            buffer,
            highlighter,
            completion: Completion::default(),
            search: SearchQuery::default(),
            search_open: false,
            matches: Vec::new(),
            theme,
            readonly: false,
            page_lines: 20,
            after_escape: false,
            completion_source: None,
            col_window: 0..usize::MAX,
        }
    }

    pub fn key_context(&self) -> KeyContext {
        KeyContext {
            completion_open: self.completion.is_open(),
            readonly: self.readonly,
            after_escape: self.after_escape,
        }
    }

    /// Maps and executes a key. Returns `None` when the key is not handled (let it propagate).
    pub fn handle_key(&mut self, key: Key, mods: Modifiers) -> Option<Effects> {
        let ctx = self.key_context();
        self.after_escape = key == Key::Escape;
        let action = map_key(key, mods, ctx)?;
        Some(self.execute(action))
    }

    /// Text that arrived outside the keymap: IME commit or clipboard paste.
    pub fn insert_committed(&mut self, text: &str) -> Effects {
        if self.readonly || text.is_empty() {
            return Effects::default();
        }
        self.run(|c| c.buffer.insert_text(text))
    }

    /// Runs a buffer mutation and collects effects (edits, dirty rows, selection change).
    fn run(&mut self, f: impl FnOnce(&mut Self)) -> Effects {
        let sel_before = self.buffer.selection();
        let version_before = self.buffer.version();
        f(self);
        self.finish(sel_before, version_before)
    }

    fn finish(&mut self, sel_before: crate::buffer::Selection, version_before: u64) -> Effects {
        let edits = self.buffer.take_edits();
        let mut fx = Effects {
            text_changed: self.buffer.version() != version_before,
            selection_changed: self.buffer.selection() != sel_before,
            ..Default::default()
        };
        if !edits.is_empty() {
            // Cheap tree shift now; the expensive reparse is deferred (see `reparse`).
            fx.dirty_rows = self.highlighter.edit(&edits);
            fx.edits = edits;
        }
        if self.completion.is_open() {
            self.refresh_completion_prefix();
        }
        if fx.text_changed && self.search_open {
            self.refresh_matches();
        }
        fx
    }

    // ---- search panel --------------------------------------------------------------------

    /// Opens the panel. A non-empty single-line selection becomes the query (CodeMirror).
    pub fn open_search(&mut self, replace: bool) -> Effects {
        let sel = self.buffer.selected_text();
        if !sel.is_empty() && !sel.contains('\n') {
            self.search.search = sel;
        }
        self.search_open = true;
        self.refresh_matches();
        Effects { open_search: true, open_replace: replace, search_changed: true, ..Default::default() }
    }

    pub fn close_search(&mut self) -> Effects {
        self.search_open = false;
        self.matches.clear();
        Effects { search_changed: true, ..Default::default() }
    }

    /// The panel's fields changed.
    pub fn set_search_query(&mut self, q: SearchQuery) -> Effects {
        if q == self.search {
            return Effects::default();
        }
        self.search = q;
        self.refresh_matches();
        Effects { search_changed: true, ..Default::default() }
    }

    pub fn search_command(&mut self, cmd: SearchCommand) -> Effects {
        if self.readonly && matches!(cmd, SearchCommand::Replace | SearchCommand::ReplaceAll) {
            return Effects::default();
        }
        let q = self.search.clone();
        let mut fx = self.run(|c| match cmd {
            SearchCommand::Next => {
                search::find_next(&mut c.buffer, &q);
            }
            SearchCommand::Previous => {
                search::find_previous(&mut c.buffer, &q);
            }
            SearchCommand::Replace => {
                search::replace_next(&mut c.buffer, &q);
            }
            SearchCommand::ReplaceAll => {
                search::replace_all(&mut c.buffer, &q);
            }
        });
        fx.search_changed = fx.text_changed;
        fx
    }

    fn refresh_matches(&mut self) {
        self.matches = if self.search_open && self.search.is_valid() { self.search.find_all(&self.buffer) } else { Vec::new() };
    }

    pub fn matches(&self) -> &[Range<usize>] {
        &self.matches
    }

    /// `(current, count)` for the panel: `current` is the 1-based index of the match equal to the
    /// selection, 0 when the selection is not a match.
    pub fn search_status(&self) -> (usize, usize) {
        let sel = self.buffer.selection();
        let cur = self.matches.binary_search_by_key(&sel.from(), |r| r.start).ok().filter(|&i| self.matches[i].end == sel.to());
        (cur.map_or(0, |i| i + 1), self.matches.len())
    }

    fn refresh_completion_prefix(&mut self) {
        let head = self.buffer.selection().head;
        let from = self.completion.from();
        if head < from {
            self.completion.close();
        } else {
            let typed = self.buffer.slice(from, head);
            self.completion.set_prefix(&typed);
        }
    }

    /// Snapshot for an off-thread reparse (see [`Highlighter::begin_reparse`]).
    pub fn begin_reparse(&mut self) -> Option<crate::highlight::ReparseJob> {
        self.highlighter.begin_reparse(self.buffer.rope())
    }

    /// Installs a background reparse result; returns rows whose colours changed.
    pub fn finish_reparse(&mut self, res: crate::highlight::ReparseResult) -> Vec<Range<usize>> {
        self.highlighter.finish_reparse(res)
    }

    /// Deferred incremental reparse; returns rows whose colours changed.
    pub fn reparse(&mut self) -> Vec<Range<usize>> {
        if self.highlighter.is_stale() {
            self.highlighter.reparse(self.buffer.rope())
        } else {
            Vec::new()
        }
    }

    /// Replaces the whole text (external value push / Format result / Clear).
    pub fn set_text(&mut self, text: &str) -> Effects {
        self.run(|c| c.buffer.set_text(text))
    }

    /// Plugs in the host's completion source (QueryTab: `queryComplete` / `pipelineComplete`).
    pub fn set_completion_source(&mut self, source: Option<Box<dyn CompletionSource>>) {
        self.completion_source = source;
        self.completion.close();
    }

    /// Asks the source for completions at the caret and opens (or closes) the popup.
    /// Returns true when the popup is open afterwards.
    pub fn request_completion(&mut self, explicit: bool) -> bool {
        let Some(src) = &self.completion_source else { return false };
        let caret = self.buffer.selection().head;
        let text = self.buffer.text();
        match src.complete(&text, caret, explicit) {
            Some(r) if !r.items.is_empty() => {
                let from = r.from.min(caret);
                let prefix = self.buffer.slice(from, caret);
                self.completion.open_result(r, caret, &prefix);
            }
            _ => self.completion.close(),
        }
        self.completion.is_open()
    }

    pub fn execute(&mut self, action: EditorAction) -> Effects {
        let explicit = action == EditorAction::StartCompletion;
        let fx = self.execute_inner(action);
        if fx.request_completion {
            self.request_completion(explicit);
        }
        fx
    }

    fn execute_inner(&mut self, action: EditorAction) -> Effects {
        use EditorAction::*;
        let page = self.page_lines.max(1) as isize;
        match action {
            MoveLeft { extend } => self.run(|c| c.buffer.move_left(extend)),
            MoveRight { extend } => self.run(|c| c.buffer.move_right(extend)),
            MoveUp { extend } => self.run(|c| c.buffer.move_vertical(-1, extend)),
            MoveDown { extend } => self.run(|c| c.buffer.move_vertical(1, extend)),
            WordLeft { extend } => self.run(|c| c.buffer.move_word_left(extend)),
            WordRight { extend } => self.run(|c| c.buffer.move_word_right(extend)),
            LineStart { extend } => self.run(|c| c.buffer.move_line_start(extend)),
            LineEnd { extend } => self.run(|c| c.buffer.move_line_end(extend)),
            DocStart { extend } => self.run(|c| c.buffer.move_doc_start(extend)),
            DocEnd { extend } => self.run(|c| c.buffer.move_doc_end(extend)),
            PageUp { extend } => self.run(|c| c.buffer.move_vertical(-page, extend)),
            PageDown { extend } => self.run(|c| c.buffer.move_vertical(page, extend)),
            CursorMatchingBracket { extend } => self.run(|c| c.buffer.cursor_matching_bracket(extend)),
            SelectAll => self.run(|c| c.buffer.select_all()),
            SelectLine => self.run(|c| c.buffer.select_line()),
            SimplifySelection => self.run(|c| {
                let h = c.buffer.selection().head;
                c.buffer.set_cursor(h);
            }),
            InsertText(t) => {
                let word = t.chars().all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '$' || ch == '.');
                let mut fx = self.run(|c| {
                    let mut chars = t.chars();
                    match (chars.next(), chars.next()) {
                        (Some(ch), None) => c.buffer.type_char(ch),
                        _ => c.buffer.insert_text(&t),
                    }
                });
                // activateOnTyping: the host decides whether its source has anything to offer.
                fx.request_completion = word && !self.completion.is_open();
                fx
            }
            Newline => self.run(|c| c.buffer.newline()),
            InsertBlankLine => self.run(|c| c.buffer.insert_blank_line()),
            Backspace => self.run(|c| c.buffer.backspace()),
            DeleteForward => self.run(|c| c.buffer.delete_forward()),
            DeleteWordBackward => self.run(|c| c.buffer.delete_word_backward()),
            DeleteWordForward => self.run(|c| c.buffer.delete_word_forward()),
            IndentMore => self.run(|c| c.buffer.indent_more()),
            IndentLess => self.run(|c| c.buffer.indent_less()),
            InsertTab => self.run(|c| c.buffer.insert_tab()),
            ToggleComment => self.run(|c| c.buffer.toggle_line_comment()),
            DeleteLine => self.run(|c| c.buffer.delete_line()),
            MoveLineUp => self.run(|c| c.buffer.move_lines(-1)),
            MoveLineDown => self.run(|c| c.buffer.move_lines(1)),
            CopyLineUp => self.run(|c| c.buffer.copy_lines(-1)),
            CopyLineDown => self.run(|c| c.buffer.copy_lines(1)),
            Undo => self.run(|c| {
                c.buffer.undo();
            }),
            Redo => self.run(|c| {
                c.buffer.redo();
            }),
            Copy => {
                let sel = self.buffer.selected_text();
                Effects { copy: (!sel.is_empty()).then_some(sel), ..Default::default() }
            }
            Cut => {
                let sel = self.buffer.selected_text();
                if sel.is_empty() {
                    return Effects::default();
                }
                let mut fx = self.run(|c| {
                    let s = c.buffer.selection();
                    c.buffer.replace(s.from(), s.to(), "", crate::buffer::EditKind::Other);
                });
                fx.copy = Some(sel);
                fx
            }
            Paste => Effects { paste: true, ..Default::default() },
            OpenSearch => self.open_search(false),
            OpenReplace => self.open_search(true),
            FindNext => self.search_command(SearchCommand::Next),
            FindPrevious => self.search_command(SearchCommand::Previous),
            StartCompletion => Effects { request_completion: true, ..Default::default() },
            CompletionUp => self.completion_nav(|c| c.move_selection(-1)),
            CompletionDown => self.completion_nav(|c| c.move_selection(1)),
            CompletionPageUp => self.completion_nav(|c| c.move_page(-1)),
            CompletionPageDown => self.completion_nav(|c| c.move_page(1)),
            CloseCompletion => self.completion_nav(|c| c.close()),
            AcceptCompletion => self.run(|c| {
                let mut comp = std::mem::take(&mut c.completion);
                comp.accept(&mut c.buffer);
                c.completion = comp;
            }),
            Run => Effects { host: Some(HostCommand::Run), ..Default::default() },
            RunSelection => Effects { host: Some(HostCommand::RunSelection), ..Default::default() },
            Explain => Effects { host: Some(HostCommand::Explain), ..Default::default() },
            Format => Effects { host: Some(HostCommand::Format), ..Default::default() },
            Clear => self.set_text(""),
        }
    }

    fn completion_nav(&mut self, f: impl FnOnce(&mut Completion)) -> Effects {
        f(&mut self.completion);
        Effects::default()
    }

    // ---- pointer -------------------------------------------------------------------------

    /// Mouse press at (line, column); shift extends the selection.
    pub fn click(&mut self, line: usize, col: usize, extend: bool) -> Effects {
        self.completion.close();
        let p = self.buffer.line_col_to_char(line, col);
        self.run(|c| c.buffer.move_to(p, extend))
    }
    /// Mouse drag with the button held.
    pub fn drag(&mut self, line: usize, col: usize) -> Effects {
        let p = self.buffer.line_col_to_char(line, col);
        self.run(|c| c.buffer.move_to(p, true))
    }
    /// Double click: select the word.
    pub fn double_click(&mut self, line: usize, col: usize) -> Effects {
        let p = self.buffer.line_col_to_char(line, col);
        let (a, b) = self.buffer.word_at(p);
        self.run(|c| c.buffer.set_selection(a, b))
    }

    // ---- view ----------------------------------------------------------------------------

    /// Length in chars of the longest line (horizontal scroll extent).
    pub fn max_line_len(&self) -> usize {
        (0..self.buffer.line_count()).map(|l| self.buffer.line_len(l)).max().unwrap_or(0)
    }

    /// Rows a selection/caret/bracket decoration touches (to refresh when it moves).
    pub fn decoration_rows(&self) -> Range<usize> {
        let sel = self.buffer.selection();
        let mut a = self.buffer.rope().char_to_line(sel.from());
        let mut b = self.buffer.rope().char_to_line(sel.to());
        if let Some(m) = self.buffer.matching_bracket() {
            for p in std::iter::once(m.at).chain(m.partner) {
                let l = self.buffer.rope().char_to_line(p);
                a = a.min(l);
                b = b.max(l);
            }
        }
        a..b + 1
    }

    pub fn line_view(&self, line: usize) -> LineView {
        let b = &self.buffer;
        let text: Vec<char> = b.line_text(line).chars().collect();
        let len = text.len();
        let mut runs = Vec::new();
        let mut col = 0;
        let fg = self.theme.foreground;
        let (w0, w1) = (self.col_window.start, self.col_window.end);
        // A run cut to the column window (runs keep their real column).
        let mut push = |s: usize, e: usize, rgb: u32| {
            let (s, e) = (s.max(w0), e.min(w1));
            if e > s {
                runs.push((text[s..e].iter().collect::<String>(), s, rgb));
            }
        };
        for (r, kind) in self.highlighter.line_runs(b.rope(), line) {
            let (s, e) = (r.start.min(len), r.end.min(len));
            if s > col {
                push(col, s, fg);
            }
            if e > s.max(col) {
                let s = s.max(col);
                push(s, e, self.theme.token_color(kind));
                col = e;
            }
        }
        if col < len {
            push(col, len, fg);
        }
        let start = b.line_start(line);
        let sel = b.selection();
        let selection = if sel.is_empty() {
            None
        } else {
            let (from, to) = (sel.from(), sel.to());
            let line_end_incl = start + len + 1; // the break counts as one column
            if to <= start || from >= line_end_incl {
                None
            } else {
                let s = from.max(start) - start;
                let e = to.min(line_end_incl) - start;
                (e > s).then_some((s, e))
            }
        };
        let (cl, cc) = b.char_to_line_col(sel.head);
        let caret = (cl == line).then_some(cc);
        let mut brackets = Vec::new();
        if let Some(m) = b.matching_bracket() {
            for p in std::iter::once(m.at).chain(m.partner) {
                let (l, c) = b.char_to_line_col(p);
                if l == line {
                    brackets.push(c);
                }
            }
        }
        let mut marks = Vec::new();
        if !self.matches.is_empty() {
            let line_end = start + len + 1;
            let first = self.matches.partition_point(|r| r.end <= start);
            for r in self.matches[first..].iter().take_while(|r| r.start < line_end) {
                let (s, e) = (r.start.max(start) - start, r.end.min(line_end) - start);
                if e > s {
                    marks.push((s, e - s, r.start == sel.from() && r.end == sel.to()));
                }
            }
        }
        LineView { number: line + 1, runs, selection, caret, brackets, len, marks }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::completion::CompletionItem;

    fn core(text: &str) -> EditorCore {
        EditorCore::new(text, EditorTheme::light())
    }

    #[test]
    fn line_view_covers_line_with_colored_runs() {
        let c = core("db.users.find({ tên: 1 })");
        let v = c.line_view(0);
        let joined: String = v.runs.iter().map(|r| r.0.as_str()).collect();
        assert_eq!(joined, "db.users.find({ tên: 1 })");
        let t = EditorTheme::light();
        assert!(v.runs.contains(&("db.".into(), 0, t.foreground)));
        assert!(v.runs.contains(&("users".into(), 3, t.key)));
        assert!(v.runs.contains(&("tên".into(), 16, t.key)));
        assert_eq!(v.caret, Some(0));
        assert_eq!(v.number, 1);
    }

    #[test]
    fn a_column_window_cuts_runs_but_keeps_their_columns() {
        let mut c = core("db.users.find({ tên: 1 })");
        c.col_window = 5..16;
        let v = c.line_view(0);
        let t = EditorTheme::light();
        assert_eq!(v.runs.first(), Some(&("ers".to_string(), 5, t.key)));
        let joined: String = v.runs.iter().map(|r| r.0.as_str()).collect();
        assert_eq!(joined, "ers.find({ ");
        assert!(v.runs.iter().all(|r| r.1 >= 5 && r.1 + r.0.chars().count() <= 16));
        c.col_window = 100..200;
        assert!(c.line_view(0).runs.is_empty());
    }

    #[test]
    fn selection_spans_lines_with_break_column() {
        let mut c = core("ab\ncd\nef");
        c.buffer.set_selection(1, 4);
        assert_eq!(c.line_view(0).selection, Some((1, 3)), "includes the line break");
        assert_eq!(c.line_view(1).selection, Some((0, 1)));
        assert_eq!(c.line_view(2).selection, None);
        assert_eq!(c.decoration_rows(), 0..2);
    }

    #[test]
    fn keys_drive_buffer_and_report_effects() {
        let mut c = core("");
        let fx = c.handle_key(Key::Char('x'), Modifiers::NONE).unwrap();
        assert!(fx.text_changed && fx.selection_changed);
        assert!(fx.request_completion, "word char asks the source");
        assert_eq!(fx.dirty_rows, vec![0..1]);
        assert_eq!(c.buffer.text(), "x");
        c.handle_key(Key::Tab, Modifiers::NONE).unwrap();
        assert_eq!(c.buffer.text(), "x ", "Tab inserts to the next indent stop");
        c.handle_key(Key::Escape, Modifiers::NONE).unwrap();
        assert!(c.handle_key(Key::Tab, Modifiers::NONE).is_none(), "Escape then Tab: focus moves");
        c.handle_key(Key::Tab, Modifiers::NONE).unwrap();
        assert_eq!(c.buffer.text(), "x   ", "the escape hatch lasts one key");
        c.handle_key(Key::Tab, Modifiers::shift()).unwrap();
        assert_eq!(c.buffer.text(), "x   ", "Shift+Tab on an unindented line: no-op");
        c.set_text("x");
        let fx = c.handle_key(Key::F(9), Modifiers::NONE).unwrap();
        assert_eq!(fx.host, Some(HostCommand::Run));
        c.handle_key(Key::Char('a'), Modifiers::ctrl());
        let fx = c.handle_key(Key::Char('x'), Modifiers::ctrl()).unwrap();
        assert_eq!(fx.copy.as_deref(), Some("x"));
        assert_eq!(c.buffer.text(), "");
        let fx = c.handle_key(Key::Char('v'), Modifiers::ctrl()).unwrap();
        assert!(fx.paste);
        c.insert_committed("Việt");
        assert_eq!(c.buffer.text(), "Việt");
    }

    #[test]
    fn readonly_ignores_committed_text() {
        let mut c = core("a");
        c.readonly = true;
        assert!(!c.insert_committed("b").text_changed);
        assert_eq!(c.buffer.text(), "a");
    }

    /// A toy source: member names after a `.`, replacing the word being typed.
    fn member_source() -> Box<dyn CompletionSource> {
        Box::new(|text: &str, caret: usize, explicit: bool| {
            let chars: Vec<char> = text.chars().collect();
            let mut from = caret;
            while from > 0 && chars[from - 1].is_alphanumeric() {
                from -= 1;
            }
            if from == 0 || chars[from - 1] != '.' {
                return None;
            }
            let mut items = vec![CompletionItem::method("find", Some("cursor")), CompletionItem::method("findOne", None)];
            if explicit {
                items.push(CompletionItem::plain("explicitOnly"));
            }
            Some(crate::completion::CompletionResult { from, to: caret, items })
        })
    }

    #[test]
    fn completion_source_typing_and_explicit() {
        let mut c = core("db.users");
        c.set_completion_source(Some(member_source()));
        c.buffer.set_cursor(8);
        c.handle_key(Key::Char('x'), Modifiers::NONE);
        assert!(!c.completion.is_open(), "no item matches `usersx`");
        c.handle_key(Key::Backspace, Modifiers::NONE);
        c.handle_key(Key::Char('.'), Modifiers::NONE);
        assert!(c.completion.is_open(), "`.` is a word char for activateOnTyping; empty prefix lists all");
        c.handle_key(Key::Char('f'), Modifiers::NONE);
        c.handle_key(Key::Char('i'), Modifiers::NONE);
        assert_eq!(c.completion.visible_len(), 2);
        c.handle_key(Key::Tab, Modifiers::NONE);
        assert_eq!(c.buffer.text(), "db.users.find()", "Tab accepts; snippet puts the caret inside");
        assert_eq!(c.buffer.selection().head, 14);
        c.set_text("db.users.");
        c.buffer.set_cursor(9);
        c.handle_key(Key::Char(' '), Modifiers::ctrl());
        assert_eq!(c.completion.visible_len(), 3, "explicit request");
        c.handle_key(Key::Escape, Modifiers::NONE);
        assert!(!c.completion.is_open());
    }

    #[test]
    fn completion_flow_via_keys() {
        let mut c = core("db.users.");
        c.buffer.set_cursor(9);
        c.handle_key(Key::Char('f'), Modifiers::NONE);
        // Host answers the request:
        c.completion.open(9, vec![CompletionItem::method("find", None), CompletionItem::method("findOne", None)], "f");
        c.handle_key(Key::Char('i'), Modifiers::NONE);
        assert_eq!(c.completion.visible_len(), 2);
        c.handle_key(Key::Down, Modifiers::NONE);
        c.handle_key(Key::Enter, Modifiers::NONE);
        assert_eq!(c.buffer.text(), "db.users.findOne()");
        assert_eq!(c.buffer.selection().head, 17);
        assert!(!c.completion.is_open());
        // Typing a non-word char closes an open popup.
        c.completion.open(17, vec![CompletionItem::plain("x")], "");
        c.handle_key(Key::Char('{'), Modifiers::NONE);
        assert!(!c.completion.is_open());
    }

    #[test]
    fn pointer_click_drag_double_click() {
        let mut c = core("hello world\nsecond");
        c.click(0, 3, false);
        c.drag(1, 2);
        assert_eq!(c.buffer.selected_text(), "lo world\nse");
        c.double_click(0, 8);
        assert_eq!(c.buffer.selected_text(), "world");
        c.click(5, 99, false);
        assert_eq!(c.buffer.selection().head, c.buffer.len_chars(), "clamped");
    }

    #[test]
    fn brackets_reported_in_line_view() {
        let mut c = core("f(a,\n b)");
        c.buffer.set_cursor(2); // after "("
        assert_eq!(c.line_view(0).brackets, vec![1]);
        assert_eq!(c.line_view(1).brackets, vec![2]);
        assert_eq!(c.decoration_rows(), 0..2);
    }

    #[test]
    fn search_panel_flow() {
        let mut c = core("let a = 1;\nlet b = a;");
        c.buffer.set_selection(4, 5); // "a"
        let fx = c.handle_key(Key::Char('f'), Modifiers::ctrl()).unwrap();
        assert!(fx.open_search && !fx.open_replace && fx.search_changed);
        assert_eq!(c.search.search, "a", "selection prefills the query");
        assert_eq!(c.matches(), &[4..5, 19..20]);
        assert_eq!(c.search_status(), (1, 2));
        assert_eq!(c.line_view(0).marks, vec![(4, 1, true)]);
        assert_eq!(c.line_view(1).marks, vec![(8, 1, false)]);
        c.handle_key(Key::F(3), Modifiers::NONE);
        assert_eq!(c.search_status(), (2, 2));
        c.handle_key(Key::F(3), Modifiers::shift());
        assert_eq!(c.search_status(), (1, 2));
        let q = SearchQuery { search: "let".into(), replace: "var".into(), ..Default::default() };
        assert!(c.set_search_query(q.clone()).search_changed);
        assert!(!c.set_search_query(q).search_changed, "same query: nothing to redraw");
        let fx = c.search_command(SearchCommand::ReplaceAll);
        assert!(fx.text_changed && fx.search_changed);
        assert_eq!(c.buffer.text(), "var a = 1;\nvar b = a;");
        assert!(c.matches().is_empty(), "matches follow edits");
        c.readonly = true;
        c.set_search_query(SearchQuery { search: "a".into(), replace: "z".into(), ..Default::default() });
        assert!(!c.search_command(SearchCommand::ReplaceAll).text_changed, "read-only");
        assert!(c.handle_key(Key::Char('h'), Modifiers::ctrl()).unwrap().open_replace);
        c.close_search();
        assert!(c.line_view(0).marks.is_empty());
    }

    #[test]
    fn deferred_reparse_after_keys() {
        let mut c = core("let a = 1");
        c.buffer.set_cursor(9);
        c.handle_key(Key::Char('"'), Modifiers::NONE);
        assert!(c.highlighter.is_stale());
        c.reparse();
        assert!(!c.highlighter.is_stale());
        assert!(c.reparse().is_empty());
    }
}

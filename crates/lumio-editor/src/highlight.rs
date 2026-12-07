//! Syntax highlighting with `tree-sitter-javascript`: incremental reparse from [`TextEdit`]s and
//! per-line styled runs for rendering.
//!
//! The token classes mirror the tags styled by `cmTheme.ts` (CodeMirror/Lezer JavaScript):
//! property names (object keys and member names, including called methods such as `find` in
//! `db.users.find(...)`), strings and template strings, numbers, booleans, `null`, keywords,
//! brackets, called/declared function names, and `//` line comments. Anything else (plain
//! variables, operators, regexes, `/* */` comments — CodeMirror leaves those unstyled too) gets
//! no run and renders in the default foreground.

use std::ops::Range;

use ropey::Rope;
use tree_sitter::{InputEdit, Node, Parser, Point, Tree, TreeCursor};

use crate::buffer::TextEdit;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TokenKind {
    Property,
    String,
    Number,
    Bool,
    Null,
    Keyword,
    Bracket,
    Function,
    LineComment,
}

/// Styled runs of one line: **char-column** ranges within the line (not bytes), sorted and
/// non-overlapping. Columns not covered use the default foreground.
pub type LineRuns = Vec<(Range<usize>, TokenKind)>;

const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "case", "catch", "class", "const", "continue", "debugger",
    "default", "delete", "do", "else", "export", "extends", "finally", "for", "from", "function",
    "get", "if", "import", "in", "instanceof", "let", "new", "of", "return", "set", "static",
    "switch", "target", "throw", "try", "typeof", "var", "void", "while", "with", "yield",
];

enum Class {
    /// Style the whole node (clipped to the line) and do not descend.
    Token(TokenKind),
    /// Leave the node unstyled and do not descend.
    Plain,
    /// Look at the children.
    Descend,
}

/// `parent_kind`/`field` come from the walk (tree-sitter's `Node::parent` re-walks from the root,
/// which is O(width of the root) — far too slow on a 5k-statement script).
fn classify(node: Node, parent_kind: Option<&str>, field: Option<&str>, src: &Rope) -> Class {
    let kind = node.kind();
    if !node.is_named() {
        return match kind {
            "(" | ")" | "[" | "]" | "{" | "}" | "${" => Class::Token(TokenKind::Bracket),
            "`" => Class::Token(TokenKind::String),
            k if KEYWORDS.contains(&k) => Class::Token(TokenKind::Keyword),
            _ => Class::Plain,
        };
    }
    match kind {
        "string" => Class::Token(TokenKind::String),
        // Template strings: the literal parts are strings, `${ … }` contents are code.
        "template_string" => Class::Descend,
        "string_fragment" | "escape_sequence" => match parent_kind {
            Some("template_string") => Class::Token(TokenKind::String),
            _ => Class::Plain,
        },
        "number" => Class::Token(TokenKind::Number),
        "true" | "false" => Class::Token(TokenKind::Bool),
        "null" => Class::Token(TokenKind::Null),
        "comment" => {
            let b = node.start_byte();
            let is_line = b + 2 <= src.len_bytes() && src.byte(b) == b'/' && src.byte(b + 1) == b'/';
            if is_line {
                Class::Token(TokenKind::LineComment)
            } else {
                Class::Plain
            }
        }
        "regex" => Class::Plain,
        "property_identifier" | "shorthand_property_identifier" | "private_property_identifier" => {
            Class::Token(TokenKind::Property)
        }
        "identifier" => {
            let is_fn = matches!(
                (parent_kind, field),
                (Some("call_expression"), Some("function"))
                    | (
                        Some("function_declaration" | "function_expression" | "generator_function_declaration"),
                        Some("name")
                    )
            );
            if is_fn {
                Class::Token(TokenKind::Function)
            } else {
                Class::Plain
            }
        }
        _ => {
            if node.child_count() == 0 {
                Class::Plain
            } else {
                Class::Descend
            }
        }
    }
}

/// Owns the parser and the current syntax tree for one document.
pub struct Highlighter {
    parser: Parser,
    tree: Option<Tree>,
    stale: bool,
    /// A background reparse is running: its id and the edits applied since its snapshot (replayed
    /// onto its result so no work is thrown away).
    inflight: Option<(u64, Vec<InputEdit>)>,
    next_job: u64,
}

/// A snapshot for an off-thread reparse ([`Highlighter::begin_reparse`]). `Rope` clones are O(1)
/// and `Tree` clones are reference-counted, so taking one costs microseconds.
pub struct ReparseJob {
    id: u64,
    rope: Rope,
    old: Tree,
}

/// What [`ReparseJob::run`] produced, to hand back to [`Highlighter::finish_reparse`].
pub struct ReparseResult {
    id: u64,
    tree: Option<Tree>,
    /// Rows whose syntax changed, in the snapshot's coordinates.
    dirty: Vec<Range<usize>>,
    lines: usize,
}

impl ReparseJob {
    /// Runs the incremental parse with `parser` (any thread; the worker owns its own parser).
    pub fn run(self, parser: &mut Parser) -> ReparseResult {
        let lines = self.rope.len_lines();
        let tree = parse_rope(parser, &self.rope, Some(&self.old));
        let dirty = match &tree {
            Some(new) => self.old.changed_ranges(new).map(|r| r.start_point.row..r.end_point.row + 1).collect(),
            None => all_lines(&self.rope),
        };
        ReparseResult { id: self.id, tree, dirty, lines }
    }
}

type ReparseRequest = (ReparseJob, std::sync::mpsc::Sender<ReparseResult>);

/// Sends `job` to the shared background parser thread (one per process, started on first use,
/// with its own `Parser`); the result arrives on `reply`. If the thread is gone, the job runs
/// inline so a result always arrives.
pub fn submit_reparse(job: ReparseJob, reply: std::sync::mpsc::Sender<ReparseResult>) {
    static WORKER: std::sync::OnceLock<Option<std::sync::mpsc::Sender<ReparseRequest>>> = std::sync::OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<ReparseRequest>();
        std::thread::Builder::new()
            .name("lumio-editor-reparse".into())
            .spawn(move || {
                let mut parser = new_parser();
                for (job, reply) in rx {
                    // A closed reply channel means the editor is gone: nothing to do.
                    let _ = reply.send(job.run(&mut parser));
                }
            })
            .ok()
            .map(|_| tx)
    });
    let pending = match worker {
        Some(tx) => match tx.send((job, reply)) {
            Ok(()) => return,
            Err(std::sync::mpsc::SendError(req)) => req,
        },
        None => (job, reply),
    };
    let (job, reply) = pending;
    let _ = reply.send(job.run(&mut new_parser()));
}

/// A JavaScript parser (for a worker thread).
pub fn new_parser() -> Parser {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_javascript::LANGUAGE.into())
        .expect("tree-sitter-javascript grammar ABI is supported by tree-sitter 0.25");
    parser
}

impl Default for Highlighter {
    fn default() -> Self {
        Self::new()
    }
}

fn to_point(p: crate::buffer::BytePoint) -> Point {
    Point { row: p.row, column: p.column }
}

fn parse_rope(parser: &mut Parser, rope: &Rope, old: Option<&Tree>) -> Option<Tree> {
    let len = rope.len_bytes();
    let mut read = |byte: usize, _: Point| -> &[u8] {
        if byte >= len {
            return &[];
        }
        let (chunk, chunk_start, _, _) = rope.chunk_at_byte(byte);
        &chunk.as_bytes()[byte - chunk_start..]
    };
    parser.parse_with_options(&mut read, old, None)
}

impl Highlighter {
    pub fn new() -> Self {
        Self { parser: new_parser(), tree: None, stale: false, inflight: None, next_job: 0 }
    }

    /// Full (non-incremental) parse, e.g. after loading a document.
    pub fn parse_full(&mut self, rope: &Rope) {
        self.tree = parse_rope(&mut self.parser, rope, None);
        self.stale = false;
        self.inflight = None;
    }

    /// Applies buffer edits to the tree and reparses incrementally. `rope` is the text AFTER all
    /// `edits` (as returned by `Buffer::take_edits`, in order). Returns the line (row) ranges whose
    /// highlighting may have changed: the edited lines plus tree-sitter's `changed_ranges`.
    ///
    /// Equivalent to [`Self::edit`] followed by [`Self::reparse`]; a UI that must not block on a
    /// large document calls those two separately (see `reparse`).
    pub fn apply_edits(&mut self, edits: &[TextEdit], rope: &Rope) -> Vec<Range<usize>> {
        let mut dirty = self.edit(edits);
        dirty.extend(self.reparse(rope));
        merge_ranges(dirty, rope.len_lines())
    }

    /// Shifts the existing tree to match `edits` WITHOUT reparsing (microseconds). Until
    /// [`Self::reparse`] runs, [`Self::line_runs`] uses the shifted old tree: text outside the
    /// edits keeps correct colours, the edited spot may be briefly mis-coloured. Returns the edited
    /// rows in final-document coordinates.
    pub fn edit(&mut self, edits: &[TextEdit]) -> Vec<Range<usize>> {
        let mut dirty: Vec<Range<usize>> = Vec::new();
        for e in edits {
            let ie = InputEdit {
                start_byte: e.start_byte,
                old_end_byte: e.old_end_byte,
                new_end_byte: e.new_end_byte,
                start_position: to_point(e.start_point),
                old_end_position: to_point(e.old_end_point),
                new_end_position: to_point(e.new_end_point),
            };
            if let Some(tree) = self.tree.as_mut() {
                tree.edit(&ie);
            }
            if let Some((_, since)) = self.inflight.as_mut() {
                since.push(ie);
            }
            // Map rows recorded for earlier edits through this one (inserted/removed lines).
            let delta = e.new_end_point.row as isize - e.old_end_point.row as isize;
            if delta != 0 {
                for r in dirty.iter_mut() {
                    if r.start > e.old_end_point.row {
                        r.start = (r.start as isize + delta).max(0) as usize;
                        r.end = (r.end as isize + delta).max(0) as usize;
                    }
                }
            }
            dirty.push(e.start_point.row..e.new_end_point.row + 1);
        }
        if !edits.is_empty() {
            self.stale = true;
        }
        dirty
    }

    /// True when [`Self::edit`] ran since the last parse.
    pub fn is_stale(&self) -> bool {
        self.stale || self.tree.is_none()
    }

    /// Incremental reparse after [`Self::edit`] (no-op when not stale). Returns the rows whose
    /// syntax changed. Measured on a 5k-line script (release): ~25-30 ms, i.e. too slow for every
    /// keystroke on the UI thread — debounce it or run it on a worker (`Rope` clones are O(1)).
    pub fn reparse(&mut self, rope: &Rope) -> Vec<Range<usize>> {
        let Some(old) = self.tree.take() else {
            self.parse_full(rope);
            return all_lines(rope);
        };
        if !self.stale {
            self.tree = Some(old);
            return Vec::new();
        }
        self.stale = false;
        // A synchronous reparse supersedes a background one.
        self.inflight = None;
        match parse_rope(&mut self.parser, rope, Some(&old)) {
            Some(new) => {
                let dirty: Vec<Range<usize>> =
                    old.changed_ranges(&new).map(|r| r.start_point.row..r.end_point.row + 1).collect();
                self.tree = Some(new);
                merge_ranges(dirty, rope.len_lines())
            }
            None => all_lines(rope),
        }
    }

    /// Starts an off-thread reparse: a snapshot of the stale tree and `rope` (the current text).
    /// `None` when nothing is stale, there is no tree yet, or a job is already running.
    pub fn begin_reparse(&mut self, rope: &Rope) -> Option<ReparseJob> {
        if !self.stale || self.inflight.is_some() {
            return None;
        }
        let old = self.tree.clone()?;
        self.next_job += 1;
        self.inflight = Some((self.next_job, Vec::new()));
        self.stale = false;
        Some(ReparseJob { id: self.next_job, rope: rope.clone(), old })
    }

    /// A background reparse is running.
    pub fn is_reparsing(&self) -> bool {
        self.inflight.is_some()
    }

    /// Installs a background result. If the text changed since the snapshot, those edits are
    /// replayed onto the new tree (it stays stale and needs another pass); until then the old
    /// shifted tree kept colouring, so visible lines never lose their colours. A result
    /// superseded by a synchronous parse is ignored. Returns rows whose syntax changed (current
    /// coordinates).
    pub fn finish_reparse(&mut self, res: ReparseResult) -> Vec<Range<usize>> {
        let Some((id, since)) = self.inflight.take() else { return Vec::new() };
        if id != res.id {
            self.inflight = Some((id, since));
            return Vec::new();
        }
        let Some(mut tree) = res.tree else {
            // Parse failed (cancelled): keep the shifted tree, try again later.
            self.stale = true;
            return Vec::new();
        };
        let mut dirty = res.dirty;
        for e in &since {
            tree.edit(e);
            let delta = e.new_end_position.row as isize - e.old_end_position.row as isize;
            for r in dirty.iter_mut() {
                if delta != 0 && r.start > e.old_end_position.row {
                    r.start = (r.start as isize + delta).max(0) as usize;
                    r.end = (r.end as isize + delta).max(0) as usize;
                }
            }
            dirty.push(e.start_position.row..e.new_end_position.row + 1);
        }
        if !since.is_empty() {
            self.stale = true;
        }
        self.tree = Some(tree);
        let lines = (res.lines as isize + since.iter().map(|e| e.new_end_position.row as isize - e.old_end_position.row as isize).sum::<isize>()).max(1);
        merge_ranges(dirty, lines as usize)
    }

    pub fn tree(&self) -> Option<&Tree> {
        self.tree.as_ref()
    }

    /// Styled runs for one line of `rope` (which must be the text the tree was parsed from).
    pub fn line_runs(&self, rope: &Rope, line: usize) -> LineRuns {
        let Some(tree) = &self.tree else { return Vec::new() };
        if line >= rope.len_lines() {
            return Vec::new();
        }
        let lb = rope.line_to_byte(line);
        let le = if line + 1 < rope.len_lines() { rope.line_to_byte(line + 1) } else { rope.len_bytes() };
        let mut byte_runs: Vec<(Range<usize>, TokenKind)> = Vec::new();
        let mut cursor = tree.walk();
        visit(&mut cursor, None, rope, lb, le, &mut byte_runs);
        // Bytes → char columns within the line.
        let line_char0 = rope.line_to_char(line);
        byte_runs
            .into_iter()
            .filter_map(|(r, k)| {
                let s = rope.byte_to_char(r.start) - line_char0;
                let e = rope.byte_to_char(r.end) - line_char0;
                (s < e).then_some((s..e, k))
            })
            .collect()
    }
}

/// Depth-first walk restricted to nodes overlapping `[lb, le)`; pushes clipped byte runs in order.
fn visit(
    cursor: &mut TreeCursor,
    parent_kind: Option<&str>,
    src: &Rope,
    lb: usize,
    le: usize,
    out: &mut Vec<(Range<usize>, TokenKind)>,
) {
    let node = cursor.node();
    if node.end_byte() <= lb || node.start_byte() >= le {
        return;
    }
    match classify(node, parent_kind, cursor.field_name(), src) {
        Class::Token(k) => {
            let s = node.start_byte().max(lb);
            // Exclude the line's own `\n` from multi-line tokens.
            let e = node.end_byte().min(le);
            let e = if e == le && e > s && src.byte(e - 1) == b'\n' { e - 1 } else { e };
            if s < e {
                out.push((s..e, k));
            }
        }
        Class::Plain => {}
        Class::Descend => {
            // Jump straight to the first child reaching into the line (O(log n) on wide nodes).
            let kind = node.kind();
            if cursor.goto_first_child_for_byte(lb).is_some() {
                loop {
                    if cursor.node().start_byte() >= le {
                        break;
                    }
                    visit(cursor, Some(kind), src, lb, le, out);
                    if !cursor.goto_next_sibling() {
                        break;
                    }
                }
                cursor.goto_parent();
            }
        }
    }
}

// A one-element list of ranges is intended here (the whole document is dirty).
#[allow(clippy::single_range_in_vec_init)]
fn all_lines(rope: &Rope) -> Vec<Range<usize>> {
    vec![0..rope.len_lines()]
}

/// Sorts, clamps to `[0, max)`, and merges overlapping/adjacent ranges.
fn merge_ranges(mut v: Vec<Range<usize>>, max: usize) -> Vec<Range<usize>> {
    v.sort_by_key(|r| r.start);
    let mut out: Vec<Range<usize>> = Vec::new();
    for r in v {
        let r = r.start.min(max)..r.end.min(max);
        if r.is_empty() {
            continue;
        }
        match out.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::Buffer;

    fn runs_text(rope: &Rope, line: usize, h: &Highlighter) -> Vec<(String, TokenKind)> {
        let text: Vec<char> = rope.line(line).chars().collect();
        h.line_runs(rope, line).into_iter().map(|(r, k)| (text[r].iter().collect(), k)).collect()
    }

    fn hl(src: &str) -> (Rope, Highlighter) {
        let rope = Rope::from_str(src);
        let mut h = Highlighter::new();
        h.parse_full(&rope);
        (rope, h)
    }

    #[test]
    fn mongosh_query_tokens() {
        let (rope, h) = hl("db.users.find({ age: { $gt: 30 } }).sort({ name: 1 })");
        let runs = runs_text(&rope, 0, &h);
        use TokenKind::*;
        let expect: Vec<(&str, TokenKind)> = vec![
            ("users", Property),
            ("find", Property),
            ("(", Bracket),
            ("{", Bracket),
            ("age", Property),
            ("{", Bracket),
            ("$gt", Property),
            ("30", Number),
            ("}", Bracket),
            ("}", Bracket),
            (")", Bracket),
            ("sort", Property),
            ("(", Bracket),
            ("{", Bracket),
            ("name", Property),
            ("1", Number),
            ("}", Bracket),
            (")", Bracket),
        ];
        let got: Vec<(&str, TokenKind)> = runs.iter().map(|(s, k)| (s.as_str(), *k)).collect();
        assert_eq!(got, expect);
    }

    #[test]
    fn literals_keywords_functions_comments() {
        use TokenKind::*;
        let src = "const x = foo(\"a\", true, null) // hi\n/* block */ function bar() { return 'q' }";
        let (rope, h) = hl(src);
        let l0 = runs_text(&rope, 0, &h);
        assert!(l0.contains(&("const".into(), Keyword)));
        assert!(l0.contains(&("foo".into(), Function)));
        assert!(l0.contains(&("\"a\"".into(), String)));
        assert!(l0.contains(&("true".into(), Bool)));
        assert!(l0.contains(&("null".into(), Null)));
        assert!(l0.contains(&("// hi".into(), LineComment)));
        assert!(!l0.iter().any(|(s, _)| s == "x"), "plain variables are unstyled");
        let l1 = runs_text(&rope, 1, &h);
        assert!(!l1.iter().any(|(s, _)| s.contains("block")), "block comments unstyled like CodeMirror");
        assert!(l1.contains(&("function".into(), Keyword)));
        assert!(l1.contains(&("bar".into(), Function)));
        assert!(l1.contains(&("return".into(), Keyword)));
        assert!(l1.contains(&("'q'".into(), String)));
    }

    #[test]
    fn template_string_parts_and_substitution() {
        use TokenKind::*;
        let (rope, h) = hl("`a ${b.c} d`");
        let runs = runs_text(&rope, 0, &h);
        assert_eq!(runs.first(), Some(&("`".into(), String)));
        assert!(runs.contains(&("${".into(), Bracket)));
        assert!(runs.contains(&("c".into(), Property)));
        assert_eq!(runs.last(), Some(&("`".into(), String)));
    }

    #[test]
    fn runs_are_char_columns_with_vietnamese() {
        let (rope, h) = hl("db.c.find({ tên: \"Nguyễn Văn A\", tuổi: 30 })");
        let runs = h.line_runs(&rope, 0);
        let text: Vec<char> = rope.line(0).chars().collect();
        let s: Vec<(std::string::String, TokenKind)> =
            runs.iter().map(|(r, k)| (text[r.clone()].iter().collect(), *k)).collect();
        assert!(s.contains(&("tên".into(), TokenKind::Property)));
        assert!(s.contains(&("\"Nguyễn Văn A\"".into(), TokenKind::String)));
        assert!(s.contains(&("tuổi".into(), TokenKind::Property)));
        assert!(s.contains(&("30".into(), TokenKind::Number)));
        // sorted, non-overlapping
        assert!(runs.windows(2).all(|w| w[0].0.end <= w[1].0.start));
    }

    #[test]
    fn multiline_string_token_is_clipped_per_line() {
        let (rope, h) = hl("x = `line1\nline2`;");
        let l0 = runs_text(&rope, 0, &h);
        let l1 = runs_text(&rope, 1, &h);
        assert!(l0.iter().all(|(s, _)| !s.contains('\n')));
        assert!(l0.contains(&("line1".into(), TokenKind::String)));
        assert!(l1.contains(&("line2".into(), TokenKind::String)));
    }

    #[test]
    fn incremental_reparse_matches_full_parse() {
        let mut b = Buffer::new("db.users.find({ age: 1 })\nlet a = 2\n");
        let mut h = Highlighter::new();
        h.parse_full(b.rope());
        // Open a string: everything after it changes highlighting.
        b.set_cursor(15);
        b.insert_text("\"");
        let edits = b.take_edits();
        let dirty = h.apply_edits(&edits, b.rope());
        assert!(dirty.iter().any(|r| r.contains(&0)));
        let mut fresh = Highlighter::new();
        fresh.parse_full(b.rope());
        for line in 0..b.line_count() {
            assert_eq!(h.line_runs(b.rope(), line), fresh.line_runs(b.rope(), line), "line {line}");
        }
        // Several edits at once (indent, comment) are applied in order.
        b.select_all();
        b.toggle_line_comment();
        b.indent_more();
        let edits = b.take_edits();
        assert!(edits.len() > 2);
        h.apply_edits(&edits, b.rope());
        let mut fresh = Highlighter::new();
        fresh.parse_full(b.rope());
        for line in 0..b.line_count() {
            assert_eq!(h.line_runs(b.rope(), line), fresh.line_runs(b.rope(), line), "line {line}");
        }
    }

    #[test]
    fn dirty_ranges_cover_lines_whose_style_changed() {
        let mut b = Buffer::new("a\n/* x\nb\nc */\nd");
        let mut h = Highlighter::new();
        h.parse_full(b.rope());
        // Turn `/*` into `//`: lines 2 and 3 stop being a comment.
        b.set_selection(3, 4);
        b.insert_text("/");
        let dirty = h.apply_edits(&b.take_edits(), b.rope());
        assert!(dirty.iter().any(|r| r.contains(&1)));
        assert!(dirty.iter().any(|r| r.contains(&3)), "changed_ranges must reach line 3: {dirty:?}");
    }

    #[test]
    fn deferred_reparse_keeps_untouched_lines_correct() {
        let mut b = Buffer::new("let a = 1\nlet b = \"x\"\nfoo(2)\n");
        let mut h = Highlighter::new();
        h.parse_full(b.rope());
        let before_l2 = h.line_runs(b.rope(), 2);
        b.set_cursor(0);
        b.insert_text("x\ny\n");
        let dirty = h.edit(&b.take_edits());
        assert_eq!(dirty, vec![0..3]);
        assert!(h.is_stale());
        // Old line 2 (`foo(2)`) is now line 4 and still coloured right by the shifted tree.
        assert_eq!(h.line_runs(b.rope(), 4), before_l2);
        h.reparse(b.rope());
        assert!(!h.is_stale());
        let mut fresh = Highlighter::new();
        fresh.parse_full(b.rope());
        for line in 0..b.line_count() {
            assert_eq!(h.line_runs(b.rope(), line), fresh.line_runs(b.rope(), line));
        }
    }

    #[test]
    fn edit_rows_are_mapped_through_later_edits() {
        let mut b = Buffer::new("a\nb\nc\nd");
        let mut h = Highlighter::new();
        h.parse_full(b.rope());
        // Two changes in one step, applied back to front: line 3 edited, then two lines inserted at the top.
        b.apply_changes(
            vec![(0, 0, "x\ny\n".into()), (6, 7, "D".into())],
            crate::buffer::Selection::caret(0),
        );
        assert_eq!(b.text(), "x\ny\na\nb\nc\nD");
        let dirty = h.edit(&b.take_edits());
        assert!(dirty.contains(&(5..6)), "line 3 moved to 5: {dirty:?}");
    }

    #[test]
    fn background_reparse_matches_sync_and_replays_late_edits() {
        let src = "let a = 1;\nlet b = \"x\";\n";
        let mut b = Buffer::new(src);
        let mut h = Highlighter::new();
        h.parse_full(b.rope());
        // Edit, snapshot, run on another thread.
        b.set_cursor(8);
        b.insert_text("\"s");
        h.edit(&b.take_edits());
        let job = h.begin_reparse(b.rope()).unwrap();
        assert!(h.begin_reparse(b.rope()).is_none(), "one job at a time");
        let res = std::thread::spawn(move || job.run(&mut new_parser())).join().unwrap();
        // More typing while the worker ran: closes the string.
        b.set_cursor(10);
        b.insert_text("\"");
        h.edit(&b.take_edits());
        h.finish_reparse(res);
        assert!(h.is_stale(), "late edits replayed: needs another pass");
        let job = h.begin_reparse(b.rope()).unwrap();
        let res = job.run(&mut new_parser());
        h.finish_reparse(res);
        assert!(!h.is_stale());
        let mut full = Highlighter::new();
        full.parse_full(b.rope());
        for l in 0..b.line_count() {
            assert_eq!(runs_text(b.rope(), l, &h), runs_text(b.rope(), l, &full), "line {l}");
        }
        // A sync reparse supersedes a running job; its late result is ignored.
        b.insert_text("x");
        h.edit(&b.take_edits());
        let job = h.begin_reparse(b.rope()).unwrap();
        b.insert_text("y");
        h.edit(&b.take_edits());
        h.reparse(b.rope());
        assert!(h.finish_reparse(job.run(&mut new_parser())).is_empty());
        assert!(!h.is_stale());
    }

    #[test]
    fn merge_ranges_works() {
        assert_eq!(merge_ranges(vec![5..7, 0..2, 1..3, 7..8, 20..30], 25), vec![0..3, 5..8, 20..25]);
    }

    /// Performance smoke test: a 5k-line script, one keystroke in the middle, incremental reparse
    /// plus runs for a 60-line viewport. Prints timings (run with `--nocapture`); asserts only a
    /// generous bound so it never flakes on a loaded machine.
    #[test]
    fn perf_5k_lines_incremental() {
        let line = "db.orders.aggregate([{ $match: { status: \"A\", total: { $gt: 100 } } }, { $group: { _id: \"$cust\", n: { $sum: 1 } } }]);\n";
        let src: std::string::String = line.repeat(5000);
        let mut b = Buffer::new(&src);
        let mut h = Highlighter::new();
        let t0 = std::time::Instant::now();
        h.parse_full(b.rope());
        let full = t0.elapsed();
        // Two edit sites: inside a string value (stays valid) and between `(` and `[` (a syntax
        // error, which exercises tree-sitter's error recovery).
        let mut report = std::string::String::new();
        let mut worst = std::time::Duration::ZERO;
        for (name, col) in [("valid", 34usize), ("error", 20usize)] {
            let mid = b.line_start(2500) + col;
            b.set_cursor(mid);
            let (mut parse_w, mut runs_w) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
            for c in "abc".chars() {
                b.type_char(c);
                let edits = b.take_edits();
                let t = std::time::Instant::now();
                h.apply_edits(&edits, b.rope());
                let tp = t.elapsed();
                let t = std::time::Instant::now();
                for l in 2470..2530 {
                    std::hint::black_box(h.line_runs(b.rope(), l));
                }
                let tr = t.elapsed();
                parse_w = parse_w.max(tp);
                runs_w = runs_w.max(tr);
                worst = worst.max(tp + tr);
            }
            report += &format!(" [{name}: reparse {parse_w:?}, 60 lines of runs {runs_w:?}]");
            b.undo();
            h.apply_edits(&b.take_edits(), b.rope());
        }
        eprintln!("5k lines: full parse {full:?};{report}");
        assert!(worst < std::time::Duration::from_millis(250));
    }
}

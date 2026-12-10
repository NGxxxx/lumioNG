//! Slint glue for `ui/code_editor.slint`: a lazy line model over [`EditorCore`], event wiring
//! (keys, IME commits, pointer), clipboard, and a debounced incremental reparse.
//!
//! The glue never names a Slint-generated type (see the crate docs): the `*Row` aliases below are
//! the anonymous-struct tuples (fields in alphabetical order), the host implements [`EditorView`]
//! (Rust → Slint) and forwards its callbacks to the `EditorWidget` input methods (Slint → Rust);
//! [`crate::attach_code_editor!`] generates both.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::{Rc, Weak};
use std::sync::mpsc;
use std::time::Duration;

use slint::platform::Key as SKey;
use slint::{Color, Model, ModelNotify, ModelRc, ModelTracker, SharedString, VecModel};

use crate::completion::CompletionSource;
use crate::editor::{Effects, EditorCore, HostCommand, SearchCommand};
use crate::search::SearchQuery;
use crate::keymap::{EditorAction, Key, Modifiers};
use crate::theme::EditorTheme;

/// `{col: int, color: color, text: string}` — one coloured run of a line.
pub type RunRow = (i32, Color, SharedString);
/// `{col: int, current: bool, len: int}` — one search match on a line.
pub type MarkRow = (i32, bool, i32);
/// `{bracket-a, bracket-b, caret, marks, number, runs, sel-end, sel-start}` — one line.
pub type LineRow = (i32, i32, i32, ModelRc<MarkRow>, i32, ModelRc<RunRow>, i32, i32);
/// `{caret-col, caret-line, has-selection, line-count, max-line-len, read-only}`.
pub type ViewRow = (i32, i32, bool, i32, i32, bool);
/// `{bg, bracket, fg, gutter-border, gutter-fg, match, match-current, selection}`.
pub type ColorsRow = (Color, Color, Color, Color, Color, Color, Color, Color);
/// `{accent, border, field-bg, field-border, menu-hover, muted, panel}`.
pub type ChromeRow = (Color, Color, Color, Color, Color, Color, Color);
/// `{detail, label}` — one completion popup row.
pub type CompletionItemRow = (SharedString, SharedString);
/// `{col, items, line, open, selected}` — the completion popup.
pub type CompletionRow = (i32, ModelRc<CompletionItemRow>, i32, bool, i32);
/// `{count, current, open}` — the search panel.
pub type SearchRow = (i32, i32, bool);

/// Rows shown by the completion popup (its window over the filtered list).
pub const COMPLETION_ROWS: usize = crate::completion::PAGE_SIZE;

/// Rust → Slint half of the host binding: implemented by the host for its own generated component
/// (usually by [`crate::attach_code_editor!`]). Every method maps 1:1 to a property or public
/// function of `CodeEditor` that the host forwards. Implementations hold a `slint::Weak` and do
/// nothing once the component is gone.
pub trait EditorView {
    /// `lines` (set once; the model notifies its own changes).
    fn set_lines(&self, lines: ModelRc<LineRow>);
    fn set_view(&self, view: ViewRow);
    fn set_colors(&self, colors: ColorsRow, chrome: ChromeRow);
    fn set_completion(&self, completion: CompletionRow);
    fn set_search(&self, search: SearchRow);
    /// `open-search(text, replace)`: prefill and focus the panel's search (or replace) field.
    fn open_search(&self, text: SharedString, replace: bool);
    /// `visible-lines` (out property; PageUp/PageDown step).
    fn visible_lines(&self) -> i32;
    fn focus(&self);
    fn copy_text(&self, text: SharedString);
    fn paste_text(&self);
    fn scroll_to_caret(&self);
}

/// Above this many inserted/removed rows in one change, the line model is reset instead of
/// notified row by row.
const BIG_CHANGE_ROWS: usize = 200;

/// How long typing must pause before the incremental reparse starts. The parse itself runs on a
/// background thread (it costs ~25-50 ms on a 5k-line script); the pause only batches keystrokes.
pub const REPARSE_DEBOUNCE: Duration = Duration::from_millis(20);

/// How often the UI thread checks for a finished background reparse while one is running.
const REPARSE_POLL: Duration = Duration::from_millis(4);

/// `0xRRGGBB` → opaque colour.
pub fn color(rgb: u32) -> Color {
    Color::from_rgb_u8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// `0xRRGGBBAA` → colour with alpha.
pub fn color_rgba(rgba: u32) -> Color {
    Color::from_argb_u8(rgba as u8, (rgba >> 24) as u8, (rgba >> 16) as u8, (rgba >> 8) as u8)
}

/// The colour tuples for a theme.
pub fn theme_rows(t: &EditorTheme) -> (ColorsRow, ChromeRow) {
    let colors = (
        color(t.background),
        color_rgba(t.bracket_match),
        color(t.foreground),
        color(t.gutter_border),
        color(t.gutter_foreground),
        color_rgba(t.search_match),
        color_rgba(t.search_match_current),
        color(t.selection),
    );
    let chrome = (
        color(t.accent),
        color(t.border),
        color(t.field_background),
        color(t.field_border),
        color(t.menu_hover),
        color(t.gutter_foreground),
        color(t.panel),
    );
    (colors, chrome)
}

/// Converts the `text` of a Slint `KeyEvent` to a toolkit-independent [`Key`].
/// Special keys are the private-use code points of `slint::platform::Key`.
pub fn key_from_slint(text: &str) -> Option<Key> {
    let mut chars = text.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None; // multi-char text: treat as committed text, not a key
    }
    let k = |sk: SKey| char::from(sk);
    let key = if c == k(SKey::Backspace) {
        Key::Backspace
    } else if c == k(SKey::Tab) || c == k(SKey::Backtab) {
        Key::Tab
    } else if c == k(SKey::Return) || c == '\r' {
        Key::Enter
    } else if c == k(SKey::Escape) {
        Key::Escape
    } else if c == k(SKey::Delete) {
        Key::Delete
    } else if c == k(SKey::UpArrow) {
        Key::Up
    } else if c == k(SKey::DownArrow) {
        Key::Down
    } else if c == k(SKey::LeftArrow) {
        Key::Left
    } else if c == k(SKey::RightArrow) {
        Key::Right
    } else if c == k(SKey::Home) {
        Key::Home
    } else if c == k(SKey::End) {
        Key::End
    } else if c == k(SKey::PageUp) {
        Key::PageUp
    } else if c == k(SKey::PageDown) {
        Key::PageDown
    } else if (k(SKey::F1)..=k(SKey::F24)).contains(&c) {
        Key::F((c as u32 - k(SKey::F1) as u32 + 1) as u8)
    } else if c.is_control() || ('\u{F700}'..='\u{F8FF}').contains(&c) {
        return None; // other control / special keys (Insert, ScrollLock, modifiers…)
    } else {
        Key::Char(c)
    };
    Some(key)
}

/// Columns kept around the first visible one; the view is a few hundred columns wide at most.
const COL_WINDOW: usize = 1024;
const COL_MARGIN: usize = 256;

/// The column window for a view whose first visible column is `first`, or `None` when `current`
/// still covers it with room to spare.
fn col_window_for(first: usize, current: &std::ops::Range<usize>) -> Option<std::ops::Range<usize>> {
    let fits = first >= current.start + if current.start == 0 { 0 } else { COL_MARGIN / 2 }
        && first.saturating_add(COL_WINDOW - COL_MARGIN) <= current.end;
    if fits {
        return None;
    }
    let start = first.saturating_sub(COL_MARGIN);
    Some(start..start + COL_WINDOW)
}

/// Lazy model: `row_data` builds a row only when the ListView instantiates it (visible rows).
pub struct LineModel {
    core: Rc<RefCell<EditorCore>>,
    notify: ModelNotify,
}

impl Model for LineModel {
    type Data = LineRow;
    fn row_count(&self) -> usize {
        self.core.borrow().buffer.line_count()
    }
    fn row_data(&self, row: usize) -> Option<LineRow> {
        let core = self.core.borrow();
        if row >= core.buffer.line_count() {
            return None;
        }
        let v = core.line_view(row);
        let runs: Vec<RunRow> =
            v.runs.into_iter().map(|(text, col, rgb)| (col as i32, color(rgb), SharedString::from(text))).collect();
        let (s, e) = v.selection.map_or((0, 0), |(s, e)| (s as i32, e as i32));
        let marks = if v.marks.is_empty() {
            ModelRc::default()
        } else {
            let m: Vec<MarkRow> = v.marks.into_iter().map(|(c, l, cur)| (c as i32, cur, l as i32)).collect();
            ModelRc::new(VecModel::from(m))
        };
        Some((
            v.brackets.first().map_or(-1, |&c| c as i32),
            v.brackets.get(1).map_or(-1, |&c| c as i32),
            v.caret.map_or(-1, |c| c as i32),
            marks,
            v.number as i32,
            ModelRc::new(VecModel::from(runs)),
            e,
            s,
        ))
    }
    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

type HostHandler = Box<dyn Fn(HostCommand)>;
type ChangeHandler = Box<dyn Fn(&EditorCore)>;

/// Controller binding an [`EditorCore`] to a host's `CodeEditor` through an [`EditorView`].
pub struct EditorWidget {
    pub core: Rc<RefCell<EditorCore>>,
    model: Rc<LineModel>,
    view: Box<dyn EditorView>,
    reparse_timer: slint::Timer,
    /// Polls `reparse_rx` while a background reparse runs.
    reparse_poll: slint::Timer,
    reparse_tx: mpsc::Sender<crate::highlight::ReparseResult>,
    reparse_rx: mpsc::Receiver<crate::highlight::ReparseResult>,
    weak_self: Weak<Self>,
    /// Rows holding caret/selection/bracket decorations at the last refresh.
    decor: Cell<(usize, usize)>,
    on_host: RefCell<Option<HostHandler>>,
    on_change: RefCell<Option<ChangeHandler>>,
    /// Completion popup window: first visible row, last pushed revision and selection.
    completion_first: Cell<usize>,
    completion_pushed: Cell<(u64, usize)>,
    search_pushed: Cell<SearchRow>,
    /// Longest line (chars) for the horizontal scroll extent: grows with the edited rows and is
    /// recomputed only on big changes (a full scan costs ~20 ms per keystroke on 5k lines in a
    /// debug build), so a shortened or deleted longest line leaves extra scroll room until then.
    max_len: Cell<usize>,
}

impl EditorWidget {
    /// Creates the controller and pushes the initial state into `view`. The host must still
    /// forward its callbacks to [`Self::key_event`], [`Self::text_committed`], [`Self::pointer`],
    /// [`Self::command`] and [`Self::search_changed`] (the macro does it).
    pub fn new(view: Box<dyn EditorView>, text: &str, theme: EditorTheme) -> Rc<Self> {
        let core = Rc::new(RefCell::new(EditorCore::new(text, theme)));
        core.borrow_mut().col_window = 0..COL_WINDOW;
        let model = Rc::new(LineModel { core: core.clone(), notify: ModelNotify::default() });
        view.set_lines(ModelRc::from(model.clone()));
        let (colors, chrome) = theme_rows(&theme);
        view.set_colors(colors, chrome);
        let (reparse_tx, reparse_rx) = mpsc::channel();
        let w = Rc::new_cyclic(|weak_self| Self {
            core,
            model,
            view,
            reparse_timer: slint::Timer::default(),
            reparse_poll: slint::Timer::default(),
            reparse_tx,
            reparse_rx,
            weak_self: weak_self.clone(),
            decor: Cell::new((0, 1)),
            on_host: RefCell::new(None),
            on_change: RefCell::new(None),
            completion_first: Cell::new(0),
            completion_pushed: Cell::new((u64::MAX, 0)),
            search_pushed: Cell::new((0, 0, false)),
            max_len: Cell::new(0),
        });
        w.max_len.set(w.core.borrow().max_line_len());
        w.sync_view(false);
        w
    }

    // ---- Slint → Rust (host forwards its callbacks here) ---------------------------------

    /// `key` callback: returns true when the key was handled (the TextInput must not insert it).
    pub fn key_event(&self, text: &str, ctrl: bool, shift: bool, alt: bool, meta: bool) -> bool {
        self.key(text, Modifiers { ctrl, shift, alt, meta })
    }

    /// `text-committed` callback: IME commit or clipboard paste.
    pub fn text_committed(&self, text: &str) {
        let fx = self.core.borrow_mut().insert_committed(text);
        self.apply(fx);
    }

    /// `pointer` callback. kind: 0 press, 1 drag, 2 double-click.
    pub fn pointer(&self, line: i32, col: i32, kind: i32, shift: bool) {
        let (line, col) = (line.max(0) as usize, col.max(0) as usize);
        let fx = {
            let mut c = self.core.borrow_mut();
            match kind {
                0 => c.click(line, col, shift),
                1 => c.drag(line, col),
                _ => c.double_click(line, col),
            }
        };
        self.apply(fx);
    }

    /// `command` callback: actions from the widget's own UI (popup, panels, menus).
    pub fn command(&self, name: &str, arg: i32) {
        match name {
            "completion-click" => {
                let index = self.completion_first.get() + arg.max(0) as usize;
                let fx = {
                    let mut c = self.core.borrow_mut();
                    c.completion.select(index);
                    c.execute(EditorAction::AcceptCompletion)
                };
                self.apply(fx);
                self.view.focus();
            }
            "search-next" | "search-prev" | "search-replace" | "search-replace-all" => {
                let cmd = match name {
                    "search-next" => SearchCommand::Next,
                    "search-prev" => SearchCommand::Previous,
                    "search-replace" => SearchCommand::Replace,
                    _ => SearchCommand::ReplaceAll,
                };
                let fx = self.core.borrow_mut().search_command(cmd);
                self.apply(fx);
            }
            "search-close" => {
                let fx = self.core.borrow_mut().close_search();
                self.apply(fx);
                self.view.focus();
            }
            "menu-cut" | "menu-copy" | "menu-paste" | "menu-select-all" | "menu-run" | "menu-run-selection"
            | "menu-explain" | "menu-format" => {
                let action = match name {
                    "menu-cut" => EditorAction::Cut,
                    "menu-copy" => EditorAction::Copy,
                    "menu-paste" => EditorAction::Paste,
                    "menu-select-all" => EditorAction::SelectAll,
                    "menu-run" => EditorAction::Run,
                    "menu-run-selection" => EditorAction::RunSelection,
                    "menu-explain" => EditorAction::Explain,
                    _ => EditorAction::Format,
                };
                let fx = {
                    let mut c = self.core.borrow_mut();
                    if c.readonly && action.is_edit() {
                        return;
                    }
                    c.execute(action)
                };
                self.view.focus();
                self.apply(fx);
            }
            // First visible column after a horizontal scroll: long lines keep a window of columns
            // around it, moved (and the rows rebuilt) only when the view nears its edge.
            "h-view" => {
                let first = arg.max(0) as usize;
                let w = self.core.borrow().col_window.clone();
                if let Some(next) = col_window_for(first, &w) {
                    self.core.borrow_mut().col_window = next;
                    self.model.notify.reset();
                }
            }
            "completion-scroll" => {
                let n = self.core.borrow().completion.visible_len();
                let max = n.saturating_sub(COMPLETION_ROWS) as isize;
                let first = (self.completion_first.get() as isize + arg as isize).clamp(0, max.max(0));
                self.completion_first.set(first as usize);
                self.push_completion(true);
            }
            _ => {}
        }
    }

    /// `search-changed` callback: the panel's fields or toggles changed.
    pub fn search_changed(&self, text: &str, replace: &str, case_sensitive: bool, whole_word: bool) {
        let q = SearchQuery { search: text.into(), replace: replace.into(), case_sensitive, whole_word };
        let fx = self.core.borrow_mut().set_search_query(q);
        self.apply(fx);
    }

    // ---- host API ------------------------------------------------------------------------

    /// Plugs in the completion source (`None` removes it). Called synchronously on the UI thread
    /// when the user types a word character or presses Ctrl+Space.
    pub fn set_completion_source(&self, source: Option<Box<dyn CompletionSource>>) {
        self.core.borrow_mut().set_completion_source(source);
        self.push_completion(false);
    }

    pub fn set_theme(&self, theme: EditorTheme) {
        self.core.borrow_mut().theme = theme;
        let (colors, chrome) = theme_rows(&theme);
        self.view.set_colors(colors, chrome);
        self.model.notify.reset();
    }

    /// Host commands (Run, RunSelection, Explain, Format).
    pub fn on_host_command(&self, f: impl Fn(HostCommand) + 'static) {
        *self.on_host.borrow_mut() = Some(Box::new(f));
    }
    /// Called after every text or selection change (host `onChange` / `onSelectionChange`).
    pub fn on_change(&self, f: impl Fn(&EditorCore) + 'static) {
        *self.on_change.borrow_mut() = Some(Box::new(f));
    }

    pub fn text(&self) -> String {
        self.core.borrow().buffer.text()
    }

    /// External value push (only call on a real difference, like CodeEditor.svelte's `$effect`).
    pub fn set_text(&self, text: &str) {
        let fx = self.core.borrow_mut().set_text(text);
        self.apply(fx);
        self.max_len.set(self.core.borrow().max_line_len());
        self.sync_view(false);
    }

    pub fn focus(&self) {
        self.view.focus();
    }

    /// Pushes the whole state (lines model, colours, view, search, completion) to the view again.
    /// For hosts that show several widgets in one view and gate each widget's pushes to the one
    /// on screen: call it on the widget that just became visible.
    pub fn repush(&self) {
        self.view.set_lines(ModelRc::from(self.model.clone()));
        let (colors, chrome) = theme_rows(&self.core.borrow().theme);
        self.view.set_colors(colors, chrome);
        self.sync_view(false);
        self.search_pushed.set((-1, -1, false));
        self.push_search();
        self.push_completion(true);
    }

    /// Replaces chars `from..to` with `text` (one undo step, like a paste) and puts the caret at
    /// char offset `caret`.
    pub fn replace_range(&self, from: usize, to: usize, text: &str, caret: usize) {
        self.core.borrow_mut().buffer.set_selection(from, to);
        self.text_committed(text);
        let (line, col) = self.core.borrow().buffer.char_to_line_col(caret);
        self.pointer(line as i32, col as i32, 0, false);
    }

    /// Read-only: edits are dropped (navigation, selection, copy and search still work), the
    /// background is muted and the caret does not blink.
    pub fn set_read_only(&self, read_only: bool) {
        {
            let mut c = self.core.borrow_mut();
            c.readonly = read_only;
            c.completion.close();
        }
        self.sync_view(false);
        self.push_completion(false);
    }

    fn key(&self, text: &str, mut mods: Modifiers) -> bool {
        // Some platforms report Shift+Tab as Backtab; make the Shift explicit for the keymap.
        if text.starts_with(char::from(SKey::Backtab)) {
            mods.shift = true;
        }
        self.core.borrow_mut().page_lines = self.view.visible_lines().max(1) as usize;
        let fx = match key_from_slint(text) {
            Some(key) => self.core.borrow_mut().handle_key(key, mods),
            // Multi-char text without shortcuts (some layouts / compose sequences).
            None if !text.is_empty() && !mods.ctrl && !mods.alt && !text.chars().any(char::is_control) => {
                let fx = self.core.borrow_mut().insert_committed(text);
                Some(fx)
            }
            None => None,
        };
        match fx {
            Some(fx) => {
                self.apply(fx);
                true
            }
            None => false,
        }
    }

    /// Pushes effects to the view. Never called with the core borrowed.
    fn apply(&self, fx: Effects) {
        let row_count = self.model.row_count();
        let structural = fx
            .edits
            .iter()
            .any(|e| e.old_end_point.row != e.new_end_point.row || e.start_point.row != e.new_end_point.row);
        // Many inserted/removed rows at once (set_text, big paste): a reset is cheaper for the
        // ListView than row_added/row_removed bookkeeping.
        let big = fx.edits.iter().map(|e| e.old_end_point.row.abs_diff(e.new_end_point.row)).sum::<usize>()
            > BIG_CHANGE_ROWS;
        if big {
            self.model.notify.reset();
        }
        for e in fx.edits.iter().filter(|_| !big) {
            let start = e.start_point.row;
            let removed = e.old_end_point.row - start;
            let added = e.new_end_point.row - start;
            if removed > 0 {
                self.model.notify.row_removed(start + 1, removed);
            }
            if added > 0 {
                self.model.notify.row_added(start + 1, added);
            }
        }
        if fx.search_changed && !big {
            // Marks may change on any row: let the ListView re-read the rows it shows.
            self.model.notify.reset();
        }
        let mut dirty: Vec<Range<usize>> = fx.dirty_rows.clone();
        let (old_a, old_b) = self.decor.get();
        if structural {
            // Old decoration rows may have shifted; refresh a superset.
            dirty.push(old_a.saturating_sub(1)..old_b + 1);
        } else {
            dirty.push(old_a..old_b);
        }
        let new_decor = self.core.borrow().decoration_rows();
        self.decor.set((new_decor.start, new_decor.end));
        dirty.push(new_decor);
        self.refresh_rows(&dirty, row_count.max(self.model.row_count()));

        if !fx.edits.is_empty() {
            self.schedule_reparse();
            let c = self.core.borrow();
            if big {
                self.max_len.set(c.max_line_len());
            } else {
                let grown = fx.dirty_rows.iter().flat_map(|r| r.clone()).filter(|&l| l < c.buffer.line_count());
                self.max_len.set(grown.map(|l| c.buffer.line_len(l)).fold(self.max_len.get(), usize::max));
            }
        }
        if fx.text_changed || fx.selection_changed {
            self.sync_view(true);
            if let Some(f) = self.on_change.borrow().as_ref() {
                f(&self.core.borrow());
            }
        }
        if let Some(text) = &fx.copy {
            self.view.copy_text(SharedString::from(text.as_str()));
        }
        if fx.paste {
            // Re-enters through `text-committed`; no borrow is held here.
            self.view.paste_text();
        }
        if let Some(cmd) = fx.host {
            if let Some(f) = self.on_host.borrow().as_ref() {
                f(cmd);
            }
        }
        if fx.open_search {
            let text = SharedString::from(self.core.borrow().search.search.as_str());
            self.push_search();
            self.view.open_search(text, fx.open_replace);
        }
        self.push_search();
        self.push_completion(false);
    }

    fn push_search(&self) {
        let row: SearchRow = {
            let c = self.core.borrow();
            let (current, count) = c.search_status();
            (count as i32, current as i32, c.search_open)
        };
        if row != self.search_pushed.get() {
            self.search_pushed.set(row);
            self.view.set_search(row);
        }
    }

    /// Pushes the popup when the completion state changed (or `force`), keeping the selected
    /// row inside the visible window.
    fn push_completion(&self, force: bool) {
        let c = self.core.borrow();
        let comp = &c.completion;
        let (rev, sel) = (comp.revision(), comp.selected_index());
        let (last_rev, last_sel) = self.completion_pushed.get();
        if !force && rev == last_rev {
            return;
        }
        self.completion_pushed.set((rev, sel));
        if !comp.is_open() {
            self.completion_first.set(0);
            self.view.set_completion((0, ModelRc::default(), 0, false, 0));
            return;
        }
        let n = comp.visible_len();
        let mut first = self.completion_first.get().min(n.saturating_sub(COMPLETION_ROWS));
        // Follow the selection when it moved (wheel scrolling leaves it alone).
        let follow = !(force && sel == last_sel);
        if follow && sel < first {
            first = sel;
        } else if follow && sel >= first + COMPLETION_ROWS {
            first = sel + 1 - COMPLETION_ROWS;
        }
        self.completion_first.set(first);
        let items: Vec<CompletionItemRow> = comp
            .visible()
            .skip(first)
            .take(COMPLETION_ROWS)
            .map(|i| (SharedString::from(i.detail.as_deref().unwrap_or("")), SharedString::from(i.label.as_str())))
            .collect();
        let (line, col) = c.buffer.char_to_line_col(comp.from());
        let selected = sel as i32 - first as i32;
        self.view.set_completion((col as i32, ModelRc::new(VecModel::from(items)), line as i32, true, selected));
    }

    fn refresh_rows(&self, ranges: &[Range<usize>], max: usize) {
        let n = self.model.row_count().min(max);
        let mut done = std::collections::BTreeSet::new();
        for r in ranges {
            for row in r.start.min(n)..r.end.min(n) {
                if done.insert(row) {
                    self.model.notify.row_changed(row);
                }
            }
        }
    }

    fn sync_view(&self, scroll: bool) {
        let row: ViewRow = {
            let c = self.core.borrow();
            let sel = c.buffer.selection();
            let (l, col) = c.buffer.char_to_line_col(sel.head);
            let max = self.max_len.get() as i32;
            (col as i32, l as i32, !sel.is_empty(), c.buffer.line_count() as i32, max, c.readonly)
        };
        self.view.set_view(row);
        if scroll {
            self.view.scroll_to_caret();
        }
    }

    fn schedule_reparse(&self) {
        let weak = self.weak_self.clone();
        // `start` restarts a running timer: the reparse starts once typing pauses.
        self.reparse_timer.start(slint::TimerMode::SingleShot, REPARSE_DEBOUNCE, move || {
            if let Some(w) = weak.upgrade() {
                w.start_background_reparse();
            }
        });
    }

    /// Snapshots the rope + stale tree and hands them to the worker thread (microseconds on the
    /// UI thread). While it runs, rows keep the colours of the shifted old tree.
    fn start_background_reparse(&self) {
        let Some(job) = self.core.borrow_mut().begin_reparse() else { return };
        crate::highlight::submit_reparse(job, self.reparse_tx.clone());
        let weak = self.weak_self.clone();
        self.reparse_poll.start(slint::TimerMode::Repeated, REPARSE_POLL, move || {
            if let Some(w) = weak.upgrade() {
                w.poll_reparse();
            }
        });
    }

    /// Installs a finished background result (replaying edits typed meanwhile) and refreshes
    /// the rows whose colours changed.
    fn poll_reparse(&self) {
        while let Ok(res) = self.reparse_rx.try_recv() {
            let rows = self.core.borrow_mut().finish_reparse(res);
            self.refresh_rows(&rows, usize::MAX);
        }
        let (running, stale) = {
            let c = self.core.borrow();
            (c.highlighter.is_reparsing(), c.highlighter.is_stale())
        };
        if !running {
            self.reparse_poll.stop();
            if stale {
                self.schedule_reparse();
            }
        }
    }

    /// Finishes any pending reparse now, on the calling thread (tests; also useful before
    /// serializing views). Waits for a running background job first.
    pub fn flush_reparse(&self) {
        self.reparse_timer.stop();
        if self.core.borrow().highlighter.is_reparsing() {
            if let Ok(res) = self.reparse_rx.recv_timeout(Duration::from_secs(10)) {
                let rows = self.core.borrow_mut().finish_reparse(res);
                self.refresh_rows(&rows, usize::MAX);
            }
            self.reparse_poll.stop();
        }
        let rows = self.core.borrow_mut().reparse();
        self.refresh_rows(&rows, usize::MAX);
    }

    /// Timings of the UI-thread part of a background reparse (perf tests): (snapshot + submit,
    /// wait for the worker, install). Returns `None` when nothing was stale.
    #[doc(hidden)]
    pub fn measure_background_reparse(&self) -> Option<(Duration, Duration, Duration)> {
        self.reparse_timer.stop();
        let t = std::time::Instant::now();
        let job = self.core.borrow_mut().begin_reparse()?;
        crate::highlight::submit_reparse(job, self.reparse_tx.clone());
        let submit = t.elapsed();
        let t = std::time::Instant::now();
        let res = self.reparse_rx.recv_timeout(Duration::from_secs(10)).ok()?;
        let worker = t.elapsed();
        let t = std::time::Instant::now();
        let rows = self.core.borrow_mut().finish_reparse(res);
        self.refresh_rows(&rows, usize::MAX);
        Some((submit, worker, t.elapsed()))
    }
}

/// Binds a host component that forwards `CodeEditor`'s interface with the `editor-` prefix (see
/// `demo/editor_demo.slint` and the crate docs) and returns the `Rc<EditorWidget>`.
///
/// `attach_code_editor!(&ui, HostComponent, "initial text", EditorTheme::dark())`
///
/// Hosts with another naming (e.g. two editors in one component) implement
/// [`EditorView`] by hand and forward their callbacks to the `EditorWidget` input methods.
#[macro_export]
macro_rules! attach_code_editor {
    ($ui:expr, $host:ty, $text:expr, $theme:expr) => {{
        struct __LumioEditorView($crate::__private::slint::Weak<$host>);
        impl $crate::widget::EditorView for __LumioEditorView {
            fn set_lines(&self, v: $crate::__private::slint::ModelRc<$crate::widget::LineRow>) {
                if let Some(ui) = self.0.upgrade() {
                    ui.set_editor_lines(v);
                }
            }
            fn set_view(&self, v: $crate::widget::ViewRow) {
                if let Some(ui) = self.0.upgrade() {
                    ui.set_editor_view(v);
                }
            }
            fn set_colors(&self, c: $crate::widget::ColorsRow, k: $crate::widget::ChromeRow) {
                if let Some(ui) = self.0.upgrade() {
                    ui.set_editor_colors(c);
                    ui.set_editor_chrome(k);
                }
            }
            fn set_completion(&self, v: $crate::widget::CompletionRow) {
                if let Some(ui) = self.0.upgrade() {
                    ui.set_editor_completion(v);
                }
            }
            fn set_search(&self, v: $crate::widget::SearchRow) {
                if let Some(ui) = self.0.upgrade() {
                    ui.set_editor_search(v);
                }
            }
            fn open_search(&self, text: $crate::__private::slint::SharedString, replace: bool) {
                if let Some(ui) = self.0.upgrade() {
                    ui.invoke_editor_open_search(text, replace);
                }
            }
            fn visible_lines(&self) -> i32 {
                self.0.upgrade().map_or(20, |ui| ui.get_editor_visible_lines())
            }
            fn focus(&self) {
                if let Some(ui) = self.0.upgrade() {
                    ui.invoke_editor_focus();
                }
            }
            fn copy_text(&self, t: $crate::__private::slint::SharedString) {
                if let Some(ui) = self.0.upgrade() {
                    ui.invoke_editor_copy_text(t);
                }
            }
            fn paste_text(&self) {
                if let Some(ui) = self.0.upgrade() {
                    ui.invoke_editor_paste_text();
                }
            }
            fn scroll_to_caret(&self) {
                if let Some(ui) = self.0.upgrade() {
                    ui.invoke_editor_scroll_to_caret();
                }
            }
        }
        let ui: &$host = $ui;
        let view = __LumioEditorView($crate::__private::slint::ComponentHandle::as_weak(ui));
        let w = $crate::widget::EditorWidget::new(::std::boxed::Box::new(view), $text, $theme);
        let weak = ::std::rc::Rc::downgrade(&w);
        ui.on_editor_key(move |text, ctrl, shift, alt, meta| {
            weak.upgrade().is_some_and(|w| w.key_event(&text, ctrl, shift, alt, meta))
        });
        let weak = ::std::rc::Rc::downgrade(&w);
        ui.on_editor_text_committed(move |text| {
            if let Some(w) = weak.upgrade() {
                w.text_committed(&text);
            }
        });
        let weak = ::std::rc::Rc::downgrade(&w);
        ui.on_editor_pointer(move |line, col, kind, shift| {
            if let Some(w) = weak.upgrade() {
                w.pointer(line, col, kind, shift);
            }
        });
        let weak = ::std::rc::Rc::downgrade(&w);
        ui.on_editor_command(move |name, arg| {
            if let Some(w) = weak.upgrade() {
                w.command(&name, arg);
            }
        });
        let weak = ::std::rc::Rc::downgrade(&w);
        ui.on_editor_search_changed(move |text, replace, case_sensitive, whole_word| {
            if let Some(w) = weak.upgrade() {
                w.search_changed(&text, &replace, case_sensitive, whole_word);
            }
        });
        w
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_column_window_moves_only_near_its_edges() {
        let w = 0..COL_WINDOW;
        assert_eq!(col_window_for(0, &w), None);
        // The window keeps COL_WINDOW - COL_MARGIN columns from the first visible one.
        assert_eq!(col_window_for(COL_MARGIN, &w), None);
        let next = col_window_for(COL_MARGIN + 1, &w).unwrap();
        assert_eq!(next, 1..COL_WINDOW + 1);
        assert_eq!(col_window_for(next.start + COL_MARGIN, &next), None, "the view sits inside");
        let back = col_window_for(next.start + 1, &next).unwrap();
        assert_eq!(back.start, (next.start + 1).saturating_sub(COL_MARGIN), "scrolling back re-centres");
    }

    #[test]
    fn slint_key_text_mapping() {
        let s = |k: SKey| char::from(k).to_string();
        assert_eq!(key_from_slint(&s(SKey::LeftArrow)), Some(Key::Left));
        assert_eq!(key_from_slint(&s(SKey::Return)), Some(Key::Enter));
        assert_eq!(key_from_slint(&s(SKey::Backspace)), Some(Key::Backspace));
        assert_eq!(key_from_slint(&s(SKey::F9)), Some(Key::F(9)));
        assert_eq!(key_from_slint(&s(SKey::PageDown)), Some(Key::PageDown));
        assert_eq!(key_from_slint(&s(SKey::Insert)), None);
        assert_eq!(key_from_slint("ư"), Some(Key::Char('ư')));
        assert_eq!(key_from_slint("ab"), None);
        assert_eq!(key_from_slint(""), None);
    }

    #[test]
    fn rgba_colors() {
        let c = color_rgba(0x328c8252);
        assert_eq!((c.red(), c.green(), c.blue(), c.alpha()), (0x32, 0x8c, 0x82, 0x52));
    }
}

//! Key → [`EditorAction`] mapping, ported from what `CodeEditor.svelte` installs in CodeMirror:
//! its custom bindings (F9 run, Mod-F9 run selection, Mod-Shift-F9 explain, Mod-F8 format,
//! Mod-w clear, Mod-/ comment, Mod-f / Mod-r search, F3 find next), `closeBracketsKeymap`,
//! `completionKeymap`, `defaultKeymap` and `historyKeymap`, in that precedence order.
//!
//! "Mod" is [`Modifiers::ctrl`]: Slint already reports Cmd as `control` on macOS, so one table
//! covers every platform. Not ported (unused or tied to CodeMirror features we do not have):
//! syntax-tree selection (`Mod-i`), folding, multi-cursor and `Mod-u`/`Alt-u` selection history.
//!
//! Tab (HANDOFF ruling 10, a deliberate change from the legacy editor, which left Tab to focus
//! navigation): Tab indents ([`EditorAction::InsertTab`]), Shift+Tab outdents, Tab accepts an open
//! completion, and Escape followed by Tab/Shift+Tab is NOT handled so the toolkit moves focus
//! (CodeMirror's `indentWithTab` escape hatch). A read-only editor never captures Tab.

/// A key, independent of the UI toolkit (the widget glue converts Slint key text to this).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Backspace,
    Delete,
    Enter,
    Tab,
    Escape,
    /// Function key F1..F24.
    F(u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    /// "Mod": Ctrl, or Cmd on macOS.
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
}

impl Modifiers {
    pub const NONE: Modifiers = Modifiers { ctrl: false, shift: false, alt: false, meta: false };
    pub fn ctrl() -> Self {
        Self { ctrl: true, ..Self::NONE }
    }
    pub fn shift() -> Self {
        Self { shift: true, ..Self::NONE }
    }
    pub fn alt() -> Self {
        Self { alt: true, ..Self::NONE }
    }
    pub fn ctrl_shift() -> Self {
        Self { ctrl: true, shift: true, ..Self::NONE }
    }
}

/// Editor state that changes what a key does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyContext {
    /// The completion popup is showing (arrows/Enter/Escape/PageUp/PageDown go to it).
    pub completion_open: bool,
    /// Read-only editor: every document-changing action is dropped.
    pub readonly: bool,
    /// The previous key was Escape: Tab / Shift+Tab are left to focus navigation.
    pub after_escape: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorAction {
    // Movement (`extend` = keep the anchor, i.e. Shift held).
    MoveLeft { extend: bool },
    MoveRight { extend: bool },
    MoveUp { extend: bool },
    MoveDown { extend: bool },
    WordLeft { extend: bool },
    WordRight { extend: bool },
    LineStart { extend: bool },
    LineEnd { extend: bool },
    DocStart { extend: bool },
    DocEnd { extend: bool },
    PageUp { extend: bool },
    PageDown { extend: bool },
    CursorMatchingBracket { extend: bool },
    SelectAll,
    SelectLine,
    /// Escape without popup: collapse the selection to its head.
    SimplifySelection,
    // Editing.
    InsertText(String),
    Newline,
    InsertBlankLine,
    Backspace,
    DeleteForward,
    DeleteWordBackward,
    DeleteWordForward,
    IndentMore,
    IndentLess,
    /// Tab: indent the selected lines, or insert spaces to the next indent stop.
    InsertTab,
    ToggleComment,
    DeleteLine,
    MoveLineUp,
    MoveLineDown,
    CopyLineUp,
    CopyLineDown,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    // Search panel.
    OpenSearch,
    /// Ctrl+H: the search panel with the replace field focused (not in the legacy editor, whose
    /// panel always shows the replace row; added as the common shortcut).
    OpenReplace,
    FindNext,
    /// Shift+F3 (CodeMirror `searchKeymap`'s binding; the legacy editor only bound F3).
    FindPrevious,
    // Completion.
    StartCompletion,
    CompletionUp,
    CompletionDown,
    CompletionPageUp,
    CompletionPageDown,
    AcceptCompletion,
    CloseCompletion,
    // App commands wired by the host (QueryTab).
    Run,
    RunSelection,
    Explain,
    Format,
    Clear,
}

impl EditorAction {
    /// True for actions that change the document (blocked when read-only).
    pub fn is_edit(&self) -> bool {
        use EditorAction::*;
        matches!(
            self,
            InsertText(_)
                | Newline
                | InsertBlankLine
                | Backspace
                | DeleteForward
                | DeleteWordBackward
                | DeleteWordForward
                | IndentMore
                | IndentLess
                | InsertTab
                | ToggleComment
                | DeleteLine
                | MoveLineUp
                | MoveLineDown
                | CopyLineUp
                | CopyLineDown
                | Undo
                | Redo
                | Cut
                | Paste
                | AcceptCompletion
                | Format
                | Clear
        )
    }
}

/// Maps a key press to an action, or `None` when the editor should not handle it (the toolkit
/// then runs its default, e.g. focus navigation for Tab after Escape).
pub fn map_key(key: Key, m: Modifiers, ctx: KeyContext) -> Option<EditorAction> {
    let a = map_key_inner(key, m, ctx)?;
    if ctx.readonly && a.is_edit() {
        return None;
    }
    Some(a)
}

fn map_key_inner(key: Key, m: Modifiers, ctx: KeyContext) -> Option<EditorAction> {
    use EditorAction::*;
    let ext = m.shift;
    // Letters arrive upper-case with Shift; compare shortcuts case-insensitively.
    let key = match key {
        Key::Char(c) if m.ctrl || m.alt => Key::Char(c.to_ascii_lowercase()),
        k => k,
    };
    let (c, s, a) = (m.ctrl, m.shift, m.alt);

    // 1. CodeEditor.svelte's own bindings.
    match (key, c, s, a) {
        (Key::F(9), false, false, false) => return Some(Run),
        (Key::F(9), true, false, false) => return Some(RunSelection),
        (Key::F(9), true, true, false) => return Some(Explain),
        (Key::F(8), true, false, false) => return Some(Format),
        (Key::Char('w'), true, false, false) => return Some(Clear),
        (Key::Char('/'), true, false, false) => return Some(ToggleComment),
        (Key::Char('f'), true, false, false) | (Key::Char('r'), true, false, false) => return Some(OpenSearch),
        (Key::Char('h'), true, false, false) => return Some(OpenReplace),
        (Key::F(3), false, false, false) => return Some(FindNext),
        (Key::F(3), false, true, false) => return Some(FindPrevious),
        _ => {}
    }

    // 2. completionKeymap (only while the popup is open, except Ctrl-Space).
    if c && !a && key == Key::Char(' ') {
        return Some(StartCompletion);
    }
    if ctx.completion_open && !c && !a && !s {
        match key {
            Key::Up => return Some(CompletionUp),
            Key::Down => return Some(CompletionDown),
            Key::PageUp => return Some(CompletionPageUp),
            Key::PageDown => return Some(CompletionPageDown),
            Key::Enter | Key::Tab => return Some(AcceptCompletion),
            Key::Escape => return Some(CloseCompletion),
            _ => {}
        }
    }

    // 3. defaultKeymap + historyKeymap (+ closeBracketsKeymap's Backspace, which `Backspace` covers).
    let action = match key {
        Key::Left if c => WordLeft { extend: ext },
        Key::Right if c => WordRight { extend: ext },
        Key::Left => MoveLeft { extend: ext },
        Key::Right => MoveRight { extend: ext },
        Key::Up if a && s => CopyLineUp,
        Key::Down if a && s => CopyLineDown,
        Key::Up if a => MoveLineUp,
        Key::Down if a => MoveLineDown,
        Key::Up => MoveUp { extend: ext },
        Key::Down => MoveDown { extend: ext },
        Key::Home if c => DocStart { extend: ext },
        Key::End if c => DocEnd { extend: ext },
        Key::Home => LineStart { extend: ext },
        Key::End => LineEnd { extend: ext },
        Key::PageUp => PageUp { extend: ext },
        Key::PageDown => PageDown { extend: ext },
        Key::Backspace if c => DeleteWordBackward,
        Key::Delete if c => DeleteWordForward,
        Key::Backspace => Backspace,
        Key::Delete => DeleteForward,
        Key::Enter if c => InsertBlankLine,
        Key::Enter => Newline,
        Key::Escape => SimplifySelection,
        Key::Tab if c || a || ctx.after_escape => return None,
        Key::Tab if s => IndentLess,
        Key::Tab => InsertTab,
        Key::F(_) => return None,
        Key::Char(ch) if c => match (ch, s) {
            ('a', false) => SelectAll,
            ('z', false) => Undo,
            ('z', true) | ('y', false) => Redo,
            ('c', false) => Copy,
            ('x', false) => Cut,
            ('v', false) => Paste,
            ('k', true) => DeleteLine,
            ('[', false) => IndentLess,
            (']', false) => IndentMore,
            ('\\', true) | ('|', true) => CursorMatchingBracket { extend: false },
            _ => return None,
        },
        Key::Char('l') if a => SelectLine,
        Key::Char(_) if a => return None,
        Key::Char(ch) if !ch.is_control() => InsertText(ch.to_string()),
        Key::Char(_) => return None,
    };
    Some(action)
}

#[cfg(test)]
mod tests {
    use super::*;
    use EditorAction::*;

    fn k(key: Key, m: Modifiers) -> Option<EditorAction> {
        map_key(key, m, KeyContext::default())
    }

    #[test]
    fn host_bindings() {
        assert_eq!(k(Key::F(9), Modifiers::NONE), Some(Run));
        assert_eq!(k(Key::F(9), Modifiers::ctrl()), Some(RunSelection));
        assert_eq!(k(Key::F(9), Modifiers::ctrl_shift()), Some(Explain));
        assert_eq!(k(Key::F(8), Modifiers::ctrl()), Some(Format));
        assert_eq!(k(Key::Char('w'), Modifiers::ctrl()), Some(Clear));
        assert_eq!(k(Key::Char('/'), Modifiers::ctrl()), Some(ToggleComment));
        assert_eq!(k(Key::Char('f'), Modifiers::ctrl()), Some(OpenSearch));
        assert_eq!(k(Key::Char('r'), Modifiers::ctrl()), Some(OpenSearch));
        assert_eq!(k(Key::F(3), Modifiers::NONE), Some(FindNext));
        assert_eq!(k(Key::F(3), Modifiers::shift()), Some(FindPrevious));
        assert_eq!(k(Key::Char('h'), Modifiers::ctrl()), Some(OpenReplace));
    }

    #[test]
    fn typing_and_shift() {
        assert_eq!(k(Key::Char('a'), Modifiers::NONE), Some(InsertText("a".into())));
        assert_eq!(k(Key::Char('A'), Modifiers::shift()), Some(InsertText("A".into())));
        assert_eq!(k(Key::Char('ệ'), Modifiers::NONE), Some(InsertText("ệ".into())));
        assert_eq!(k(Key::Char(' '), Modifiers::NONE), Some(InsertText(" ".into())));
        assert_eq!(k(Key::Enter, Modifiers::shift()), Some(Newline));
        assert_eq!(k(Key::Tab, Modifiers::NONE), Some(InsertTab));
        assert_eq!(k(Key::Tab, Modifiers::shift()), Some(IndentLess));
        assert_eq!(k(Key::Tab, Modifiers::ctrl()), None, "Ctrl+Tab is left to the app");
        assert_eq!(k(Key::Char('q'), Modifiers::alt()), None);
    }

    #[test]
    fn movement_and_selection() {
        assert_eq!(k(Key::Left, Modifiers::shift()), Some(MoveLeft { extend: true }));
        assert_eq!(k(Key::Right, Modifiers::ctrl()), Some(WordRight { extend: false }));
        assert_eq!(k(Key::Right, Modifiers::ctrl_shift()), Some(WordRight { extend: true }));
        assert_eq!(k(Key::Home, Modifiers::ctrl()), Some(DocStart { extend: false }));
        assert_eq!(k(Key::End, Modifiers::shift()), Some(LineEnd { extend: true }));
        assert_eq!(k(Key::PageDown, Modifiers::NONE), Some(PageDown { extend: false }));
        assert_eq!(k(Key::Char('a'), Modifiers::ctrl()), Some(SelectAll));
        assert_eq!(k(Key::Char('l'), Modifiers::alt()), Some(SelectLine));
        assert_eq!(k(Key::Escape, Modifiers::NONE), Some(SimplifySelection));
        assert_eq!(k(Key::Char('|'), Modifiers::ctrl_shift()), Some(CursorMatchingBracket { extend: false }));
    }

    #[test]
    fn line_commands_and_history() {
        let alt_shift = Modifiers { alt: true, shift: true, ..Modifiers::NONE };
        assert_eq!(k(Key::Up, Modifiers::alt()), Some(MoveLineUp));
        assert_eq!(k(Key::Down, alt_shift), Some(CopyLineDown));
        assert_eq!(k(Key::Char('K'), Modifiers::ctrl_shift()), Some(DeleteLine));
        assert_eq!(k(Key::Enter, Modifiers::ctrl()), Some(InsertBlankLine));
        assert_eq!(k(Key::Char(']'), Modifiers::ctrl()), Some(IndentMore));
        assert_eq!(k(Key::Char('['), Modifiers::ctrl()), Some(IndentLess));
        assert_eq!(k(Key::Char('z'), Modifiers::ctrl()), Some(Undo));
        assert_eq!(k(Key::Char('Z'), Modifiers::ctrl_shift()), Some(Redo));
        assert_eq!(k(Key::Char('y'), Modifiers::ctrl()), Some(Redo));
        assert_eq!(k(Key::Backspace, Modifiers::ctrl()), Some(DeleteWordBackward));
        assert_eq!(k(Key::Char('v'), Modifiers::ctrl()), Some(Paste));
    }

    #[test]
    fn completion_keys_only_when_open() {
        let open = KeyContext { completion_open: true, ..Default::default() };
        assert_eq!(map_key(Key::Down, Modifiers::NONE, open), Some(CompletionDown));
        assert_eq!(map_key(Key::Enter, Modifiers::NONE, open), Some(AcceptCompletion));
        assert_eq!(map_key(Key::Escape, Modifiers::NONE, open), Some(CloseCompletion));
        assert_eq!(map_key(Key::PageUp, Modifiers::NONE, open), Some(CompletionPageUp));
        assert_eq!(k(Key::Down, Modifiers::NONE), Some(MoveDown { extend: false }));
        assert_eq!(k(Key::Enter, Modifiers::NONE), Some(Newline));
        assert_eq!(k(Key::Char(' '), Modifiers::ctrl()), Some(StartCompletion));
        // Shift+Down still extends the selection with the popup open.
        assert_eq!(map_key(Key::Down, Modifiers::shift(), open), Some(MoveDown { extend: true }));
    }

    #[test]
    fn escape_then_tab_moves_focus() {
        let esc = KeyContext { after_escape: true, ..Default::default() };
        assert_eq!(map_key(Key::Tab, Modifiers::NONE, esc), None);
        assert_eq!(map_key(Key::Tab, Modifiers::shift(), esc), None);
        let ro = KeyContext { readonly: true, ..Default::default() };
        assert_eq!(map_key(Key::Tab, Modifiers::NONE, ro), None, "read-only never traps focus");
        let open = KeyContext { completion_open: true, ..Default::default() };
        assert_eq!(map_key(Key::Tab, Modifiers::NONE, open), Some(AcceptCompletion));
    }

    #[test]
    fn readonly_drops_edits_keeps_navigation() {
        let ro = KeyContext { readonly: true, ..Default::default() };
        assert_eq!(map_key(Key::Char('a'), Modifiers::NONE, ro), None);
        assert_eq!(map_key(Key::Backspace, Modifiers::NONE, ro), None);
        assert_eq!(map_key(Key::Char('v'), Modifiers::ctrl(), ro), None);
        assert_eq!(map_key(Key::Char('c'), Modifiers::ctrl(), ro), Some(Copy));
        assert_eq!(map_key(Key::Left, Modifiers::NONE, ro), Some(MoveLeft { extend: false }));
        assert_eq!(map_key(Key::F(9), Modifiers::NONE, ro), Some(Run));
    }
}

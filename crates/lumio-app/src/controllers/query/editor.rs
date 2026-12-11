//! The query editors: one `lumio_editor` `EditorWidget` per query tab (own text, undo, caret),
//! all drawn through the `QueryEditorUi` global. Only the shown tab's widget pushes to the global
//! (the others keep their state); `show` re-pushes the whole state of the tab that becomes visible
//! (one widget's pattern, extended to several widgets sharing one view). UI thread only.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use lumio_editor::completion::{CompletionItem as EdItem, CompletionResult, CompletionSource};
use lumio_editor::editor::HostCommand;
use lumio_editor::theme::EditorTheme;
use lumio_editor::widget::{ChromeRow, ColorsRow, CompletionRow, EditorView, EditorWidget, LineRow, SearchRow, ViewRow};
use lumio_domain::completion::CompletionItem;
use lumio_domain::query_complete::{complete_at, context_at, needs_fields, CompletionKind, Sources};
use lumio_domain::query_statement::method_head_at;
use slint::{ComponentHandle, ModelRc, SharedString};

use crate::{AppWindow, QueryEditorUi, Theme};

thread_local! {
    static EDITORS: RefCell<HashMap<u64, Rc<EditorWidget>>> = RefCell::new(HashMap::new());
    static SHOWN: Cell<Option<u64>> = const { Cell::new(None) };
}

struct View {
    ui: slint::Weak<AppWindow>,
    tab: u64,
}

impl View {
    fn with(&self, f: impl FnOnce(QueryEditorUi<'_>)) {
        if SHOWN.with(Cell::get) != Some(self.tab) {
            return;
        }
        if let Some(ui) = self.ui.upgrade() {
            f(ui.global::<QueryEditorUi>());
        }
    }
}

impl EditorView for View {
    fn set_lines(&self, v: ModelRc<LineRow>) {
        self.with(|g| g.set_lines(v));
    }
    fn set_view(&self, v: ViewRow) {
        self.with(|g| g.set_view(v));
    }
    fn set_colors(&self, c: ColorsRow, k: ChromeRow) {
        self.with(|g| {
            g.set_colors(c);
            g.set_chrome(k);
        });
    }
    fn set_completion(&self, v: CompletionRow) {
        self.with(|g| g.set_completion(v));
    }
    fn set_search(&self, v: SearchRow) {
        self.with(|g| g.set_search(v));
    }
    fn open_search(&self, text: SharedString, replace: bool) {
        self.with(|g| {
            g.set_search_text(text);
            g.set_search_replace(replace);
            g.set_search_seq(g.get_search_seq().wrapping_add(1));
        });
    }
    fn visible_lines(&self) -> i32 {
        self.ui.upgrade().map_or(20, |ui| ui.global::<QueryEditorUi>().get_visible_lines().max(1))
    }
    fn focus(&self) {
        self.with(|g| g.set_focus_seq(g.get_focus_seq().wrapping_add(1)));
    }
    fn copy_text(&self, t: SharedString) {
        self.with(|g| {
            g.set_copy_text(t);
            g.set_copy_seq(g.get_copy_seq().wrapping_add(1));
        });
    }
    fn paste_text(&self) {
        self.with(|g| g.set_paste_seq(g.get_paste_seq().wrapping_add(1)));
    }
    fn scroll_to_caret(&self) {
        self.with(|g| g.set_scroll_seq(g.get_scroll_seq().wrapping_add(1)));
    }
}

fn theme_of(ui: &AppWindow) -> EditorTheme {
    if ui.global::<Theme>().get_dark() {
        EditorTheme::dark()
    } else {
        EditorTheme::light()
    }
}

fn get(id: u64) -> Option<Rc<EditorWidget>> {
    EDITORS.with(|e| e.borrow().get(&id).cloned())
}

fn shown() -> Option<Rc<EditorWidget>> {
    SHOWN.with(Cell::get).and_then(get)
}

/// Forwards `QueryEditorUi`'s callbacks to the shown tab's widget. Once, at start-up.
pub fn wire(ui: &AppWindow) {
    let g = ui.global::<QueryEditorUi>();
    g.on_key(|text, ctrl, shift, alt, meta| shown().is_some_and(|w| w.key_event(&text, ctrl, shift, alt, meta)));
    g.on_text_committed(|text| {
        if let Some(w) = shown() {
            w.text_committed(&text);
        }
    });
    g.on_pointer(|line, col, kind, shift| {
        if let Some(w) = shown() {
            w.pointer(line, col, kind, shift);
        }
    });
    g.on_command(|name, arg| {
        if let Some(w) = shown() {
            w.command(&name, arg);
        }
    });
    g.on_search_changed(|text, replace, case_sensitive, whole_word| {
        if let Some(w) = shown() {
            w.search_changed(&text, &replace, case_sensitive, whole_word);
        }
    });
}

/// Creates tab `id`'s editor with `text`. `on_change(text_changed)` runs after text / selection
/// changes; `on_host` gets Run / Run selection / Explain / Format.
pub fn create(
    ui: &AppWindow,
    id: u64,
    text: &str,
    on_change: impl Fn(bool) + 'static,
    on_host: impl Fn(HostCommand) + 'static,
    source: Box<dyn CompletionSource>,
) {
    let w = EditorWidget::new(Box::new(View { ui: ui.as_weak(), tab: id }), text, theme_of(ui));
    let last = Cell::new(w.core.borrow().buffer.version());
    w.on_change(move |core| {
        let v = core.buffer.version();
        on_change(last.replace(v) != v);
    });
    w.on_host_command(on_host);
    w.set_completion_source(Some(source));
    EDITORS.with(|e| e.borrow_mut().insert(id, w));
}

pub fn remove(id: u64) {
    EDITORS.with(|e| e.borrow_mut().remove(&id));
    if SHOWN.with(Cell::get) == Some(id) {
        SHOWN.with(|s| s.set(None));
    }
}

/// Makes tab `id`'s editor the one on screen (`None`: none).
pub fn show(ui: &AppWindow, id: Option<u64>) {
    if id.is_none() {
        // Unbind the last widget's lines: they hold its rope, undo history and syntax tree.
        ui.global::<QueryEditorUi>().set_lines(ModelRc::default());
    }
    if SHOWN.with(Cell::get) == id {
        return;
    }
    SHOWN.with(|s| s.set(id));
    if let Some(w) = id.and_then(get) {
        w.set_theme(theme_of(ui));
        w.repush();
        w.focus();
    }
}

pub fn text(id: u64) -> String {
    get(id).map(|w| w.text()).unwrap_or_default()
}

/// Bumped by every text change of tab `id` (0 for no tab): tells whether the text changed without
/// copying it.
pub fn version(id: u64) -> u64 {
    get(id).map_or(0, |w| w.core.borrow().buffer.version())
}

/// Selected text (chars `from..to`) of tab `id`; `None` without a selection.
pub fn selection(id: u64) -> Option<(usize, usize)> {
    let w = get(id)?;
    let c = w.core.borrow();
    let s = c.buffer.selection();
    (!s.is_empty()).then(|| (s.from(), s.to()))
}

pub fn caret(id: u64) -> usize {
    get(id).map_or(0, |w| w.core.borrow().buffer.selection().head)
}

/// Replaces the whole text (one undoable edit) and keeps the caret at the end.
pub fn set_text(id: u64, text: &str) {
    let Some(w) = get(id) else { return };
    if w.text() == text {
        return;
    }
    if text.is_empty() {
        // Committing "" over a selection inserts nothing (and keeps the selection).
        w.set_text("");
        return;
    }
    let len = w.core.borrow().buffer.len_chars();
    w.replace_range(0, len, text, text.chars().count());
}

/// Replaces chars `from..to` and puts the caret at `caret`.
pub fn replace_range(id: u64, from: usize, to: usize, text: &str, caret: usize) {
    if let Some(w) = get(id) {
        w.replace_range(from, to, text, caret);
    }
}

pub fn focus(id: u64) {
    if let Some(w) = get(id) {
        w.focus();
    }
}

/// Domain completion item → editor completion item.
pub fn to_editor_item(i: &CompletionItem) -> EdItem {
    EdItem {
        label: i.label.clone(),
        detail: i.detail.clone(),
        apply: (i.snippet || i.apply != i.label).then(|| i.apply.clone()),
        snippet: i.snippet,
    }
}

/// The mongosh completion source of a query tab (`QueryTab.svelte`'s `completionSource`):
/// `collections()` = the tab database's collections; `fields(coll)` = sampled field paths of a
/// collection, `None` while they are still being fetched (the next keystroke uses them).
pub fn source(collections: impl Fn() -> Vec<String> + 'static, fields: impl Fn(&str) -> Option<Vec<String>> + 'static) -> Box<dyn CompletionSource> {
    Box::new(move |text: &str, caret: usize, explicit: bool| -> Option<CompletionResult> {
        let c = context_at(text, caret);
        if c.kind == CompletionKind::None || (!explicit && c.prefix.is_empty()) {
            return None;
        }
        let colls = collections();
        let mut field_list = Vec::new();
        if needs_fields(c.kind) {
            if let Some(head) = method_head_at(text, caret).filter(|h| !h.coll.is_empty()) {
                field_list = fields(&head.coll).unwrap_or_default();
            }
        }
        let r = complete_at(text, caret, Sources { collections: &colls, fields: &field_list })?;
        Some(CompletionResult { from: r.from, to: r.to, items: r.items.iter().map(to_editor_item).collect() })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn method_completions_become_snippets_and_plain_names_insert_their_label() {
        let src = source(|| vec!["orders".into(), "users".into()], |_| Some(vec!["status".into()]));
        let r = src.complete("db.ord", 6, false).expect("collections");
        assert_eq!(r.items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["orders"]);
        assert_eq!(r.items[0].apply, None);
        let r = src.complete("db.orders.fi", 12, false).expect("methods");
        let find = r.items.iter().find(|i| i.label == "find").expect("find offered");
        assert!(find.snippet);
        assert_eq!(find.apply.as_deref(), Some("find(${})"));
        // Field names come from the sampled fields of the statement's collection.
        let t = "db.orders.find({ st";
        let r = src.complete(t, t.chars().count(), false).expect("fields");
        assert!(r.items.iter().any(|i| i.label.contains("status")), "{:?}", r.items);
        // Plain typing with an empty prefix offers nothing; Ctrl+Space does.
        assert!(src.complete("db.", 3, false).is_none());
        assert!(src.complete("db.", 3, true).is_some());
    }
}

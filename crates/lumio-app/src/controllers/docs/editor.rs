//! The document forms' JSON editors: one `lumio_editor` `EditorWidget` per document tab (own text,
//! undo, caret), all drawn through the `DocEditorUi` global (see `ui/screens/docs/docs_ui.slint`).
//! Only the shown tab's widget pushes to the global; `show` re-pushes the tab that becomes visible
//! (the query editors' pattern). Element functions (focus, copy…) are reached by bumping request
//! counters the component watches. UI thread only (the widgets are `Rc`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use lumio_editor::theme::EditorTheme;
use lumio_editor::widget::{ChromeRow, ColorsRow, CompletionRow, EditorView, EditorWidget, LineRow, SearchRow, ViewRow};
use slint::{ComponentHandle, ModelRc, SharedString};

use crate::controllers::nav::WorkId;
use crate::{AppWindow, DocEditorUi, Theme};

thread_local! {
    static EDITORS: RefCell<HashMap<WorkId, Rc<EditorWidget>>> = RefCell::new(HashMap::new());
    static SHOWN: Cell<Option<WorkId>> = const { Cell::new(None) };
}

struct View {
    ui: slint::Weak<AppWindow>,
    tab: WorkId,
}

impl View {
    fn with(&self, f: impl FnOnce(DocEditorUi<'_>)) {
        if SHOWN.with(Cell::get) != Some(self.tab) {
            return;
        }
        if let Some(ui) = self.ui.upgrade() {
            f(ui.global::<DocEditorUi>());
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
        self.ui.upgrade().map_or(20, |ui| ui.global::<DocEditorUi>().get_visible_lines().max(1))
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

fn get(id: WorkId) -> Option<Rc<EditorWidget>> {
    EDITORS.with(|e| e.borrow().get(&id).cloned())
}

fn shown() -> Option<Rc<EditorWidget>> {
    SHOWN.with(Cell::get).and_then(get)
}

/// Forwards `DocEditorUi`'s callbacks to the shown tab's widget. Once, at start-up.
pub fn wire(ui: &AppWindow) {
    let g = ui.global::<DocEditorUi>();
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

/// Creates tab `id`'s editor (empty). `on_change` runs after every text change.
pub fn create(ui: &AppWindow, id: WorkId, on_change: impl Fn() + 'static) {
    let w = EditorWidget::new(Box::new(View { ui: ui.as_weak(), tab: id }), "", theme_of(ui));
    let last = Cell::new(w.core.borrow().buffer.version());
    w.on_change(move |core| {
        // Selection moves also notify; only real text changes count.
        let v = core.buffer.version();
        if last.replace(v) != v {
            on_change();
        }
    });
    EDITORS.with(|e| e.borrow_mut().insert(id, w));
}

pub fn remove(id: WorkId) {
    EDITORS.with(|e| e.borrow_mut().remove(&id));
    if SHOWN.with(Cell::get) == Some(id) {
        SHOWN.with(|s| s.set(None));
    }
}

/// Makes tab `id`'s editor the one on screen (`None`: none).
pub fn show(ui: &AppWindow, id: Option<WorkId>) {
    if id.is_none() {
        // Unbind the last widget's lines: they hold its rope, undo history and syntax tree.
        ui.global::<DocEditorUi>().set_lines(ModelRc::default());
    }
    if SHOWN.with(Cell::get) == id {
        return;
    }
    SHOWN.with(|s| s.set(id));
    if let Some(w) = id.and_then(get) {
        w.set_theme(theme_of(ui));
        w.repush();
    }
}

pub fn text(id: WorkId) -> String {
    get(id).map(|w| w.text()).unwrap_or_default()
}

/// Replaces tab `id`'s text (and the colours, which follow the app theme).
pub fn load(id: WorkId, ui: &AppWindow, text: &str) {
    if let Some(w) = get(id) {
        w.set_theme(theme_of(ui));
        w.set_text(text);
    }
}

/// Replaces the text as if the user typed it (tests).
#[cfg(test)]
pub fn type_text(id: WorkId, text: &str) {
    if let Some(w) = get(id) {
        w.set_text(text);
    }
}

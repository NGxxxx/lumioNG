//! The document form's JSON editor: a `lumio_editor` `EditorWidget` whose view is the
//! `DocEditorUi` global (see `ui/screens/docs/docs_ui.slint`). A global, not `editor-*` properties
//! on the window, so other screens can host their own editors without name clashes. Element
//! functions (focus, copy…) are reached by bumping request counters the component watches.
//! UI thread only (the widget is `Rc`).

use std::cell::Cell;
use std::rc::Rc;

use lumio_editor::theme::EditorTheme;
use lumio_editor::widget::{ChromeRow, ColorsRow, CompletionRow, EditorView, EditorWidget, LineRow, SearchRow, ViewRow};
use slint::{ComponentHandle, ModelRc, SharedString};

use crate::{AppWindow, DocEditorUi, Theme};

struct View(slint::Weak<AppWindow>);

impl View {
    fn with(&self, f: impl FnOnce(DocEditorUi<'_>)) {
        if let Some(ui) = self.0.upgrade() {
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
        self.0.upgrade().map_or(20, |ui| ui.global::<DocEditorUi>().get_visible_lines().max(1))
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

/// Creates the widget and forwards `DocEditorUi`'s callbacks to it. `on_change` runs after every
/// text change.
pub fn attach(ui: &AppWindow, on_change: impl Fn() + 'static) -> Rc<EditorWidget> {
    let w = EditorWidget::new(Box::new(View(ui.as_weak())), "", theme_of(ui));
    let g = ui.global::<DocEditorUi>();
    let weak = Rc::downgrade(&w);
    g.on_key(move |text, ctrl, shift, alt, meta| weak.upgrade().is_some_and(|w| w.key_event(&text, ctrl, shift, alt, meta)));
    let weak = Rc::downgrade(&w);
    g.on_text_committed(move |text| {
        if let Some(w) = weak.upgrade() {
            w.text_committed(&text);
        }
    });
    let weak = Rc::downgrade(&w);
    g.on_pointer(move |line, col, kind, shift| {
        if let Some(w) = weak.upgrade() {
            w.pointer(line, col, kind, shift);
        }
    });
    let weak = Rc::downgrade(&w);
    g.on_command(move |name, arg| {
        if let Some(w) = weak.upgrade() {
            w.command(&name, arg);
        }
    });
    let weak = Rc::downgrade(&w);
    g.on_search_changed(move |text, replace, case_sensitive, whole_word| {
        if let Some(w) = weak.upgrade() {
            w.search_changed(&text, &replace, case_sensitive, whole_word);
        }
    });
    let last = Cell::new(u64::MAX);
    w.on_change(move |core| {
        // Selection moves also notify; only real text changes count.
        let v = core.buffer.version();
        if last.replace(v) != v {
            on_change();
        }
    });
    w
}

/// Replaces the text (and the colours, which follow the app theme).
pub fn load(w: &EditorWidget, ui: &AppWindow, text: &str) {
    w.set_theme(theme_of(ui));
    w.set_text(text);
}

//! The Users / Roles form's JSON fields: two `lumio_editor` `EditorWidget`s (slot 0 = roles or
//! privileges, slot 1 = inherited roles) drawn through the `UsersJsonUi` global. Created when the
//! form opens, dropped when it closes. Element functions (focus, copy…) are reached by bumping the
//! slot's request counter. UI thread only (the widgets are `Rc`).

use std::cell::RefCell;
use std::rc::Rc;

use lumio_editor::theme::EditorTheme;
use lumio_editor::widget::{ChromeRow, ColorsRow, CompletionRow, EditorView, EditorWidget, LineRow, SearchRow, ViewRow};
use slint::{ComponentHandle, ModelRc, SharedString};

use crate::{AppWindow, Theme, UsersJsonUi};

pub const SLOTS: usize = 2;

thread_local! {
    static FIELDS: RefCell<[Option<Rc<EditorWidget>>; SLOTS]> = const { RefCell::new([None, None]) };
}

struct View {
    ui: slint::Weak<AppWindow>,
    slot: usize,
}

impl View {
    fn with(&self, f: impl FnOnce(UsersJsonUi<'_>, bool)) {
        if let Some(ui) = self.ui.upgrade() {
            f(ui.global::<UsersJsonUi>(), self.slot == 0);
        }
    }
}

fn bump(n: i32) -> i32 {
    n.wrapping_add(1)
}

impl EditorView for View {
    fn set_lines(&self, v: ModelRc<LineRow>) {
        self.with(|g, a| if a { g.set_lines0(v) } else { g.set_lines1(v) });
    }
    fn set_view(&self, v: ViewRow) {
        self.with(|g, a| if a { g.set_view0(v) } else { g.set_view1(v) });
    }
    fn set_colors(&self, c: ColorsRow, k: ChromeRow) {
        self.with(|g, _| {
            g.set_colors(c);
            g.set_chrome(k);
        });
    }
    // No completion source and no search panel in these fields.
    fn set_completion(&self, _: CompletionRow) {}
    fn set_search(&self, _: SearchRow) {}
    fn open_search(&self, _: SharedString, _: bool) {}
    fn visible_lines(&self) -> i32 {
        let a = self.slot == 0;
        self.ui.upgrade().map_or(4, |ui| {
            let g = ui.global::<UsersJsonUi>();
            if a { g.get_visible_lines0() } else { g.get_visible_lines1() }.max(1)
        })
    }
    fn focus(&self) {
        self.with(|g, a| if a { g.set_focus_seq0(bump(g.get_focus_seq0())) } else { g.set_focus_seq1(bump(g.get_focus_seq1())) });
    }
    fn copy_text(&self, t: SharedString) {
        self.with(|g, a| {
            g.set_copy_text(t);
            if a { g.set_copy_seq0(bump(g.get_copy_seq0())) } else { g.set_copy_seq1(bump(g.get_copy_seq1())) }
        });
    }
    fn paste_text(&self) {
        self.with(|g, a| if a { g.set_paste_seq0(bump(g.get_paste_seq0())) } else { g.set_paste_seq1(bump(g.get_paste_seq1())) });
    }
    fn scroll_to_caret(&self) {
        self.with(|g, a| if a { g.set_scroll_seq0(bump(g.get_scroll_seq0())) } else { g.set_scroll_seq1(bump(g.get_scroll_seq1())) });
    }
}

fn get(slot: i32) -> Option<Rc<EditorWidget>> {
    let slot = usize::try_from(slot).ok()?;
    FIELDS.with(|f| f.borrow().get(slot).cloned().flatten())
}

/// Forwards `UsersJsonUi`'s callbacks to the slot's widget. Once, at start-up.
pub fn wire(ui: &AppWindow) {
    let g = ui.global::<UsersJsonUi>();
    // Escape is left to the modal (it closes the form, as in 0.6.0); the editor would take it.
    g.on_key(|slot, text, ctrl, shift, alt, meta| text != "\u{1b}" && get(slot).is_some_and(|w| w.key_event(&text, ctrl, shift, alt, meta)));
    g.on_text_committed(|slot, text| {
        if let Some(w) = get(slot) {
            w.text_committed(&text);
        }
    });
    g.on_pointer(|slot, line, col, kind, shift| {
        if let Some(w) = get(slot) {
            w.pointer(line, col, kind, shift);
        }
    });
    g.on_command(|slot, name, arg| {
        if let Some(w) = get(slot) {
            w.command(&name, arg);
        }
    });
}

/// The form opened: a fresh widget with `text` for each field the form shows (`None`: no field, no
/// widget), in the app theme's colours.
pub fn open(ui: &AppWindow, texts: [Option<&str>; SLOTS]) {
    let theme = if ui.global::<Theme>().get_dark() { EditorTheme::dark() } else { EditorTheme::light() };
    for (slot, text) in texts.into_iter().enumerate() {
        let w = text.map(|t| EditorWidget::new(Box::new(View { ui: ui.as_weak(), slot }), t, theme));
        FIELDS.with(|f| f.borrow_mut()[slot] = w);
    }
}

/// The form closed: drops both widgets and their line models.
pub fn close(ui: &AppWindow) {
    FIELDS.with(|f| *f.borrow_mut() = [None, None]);
    let g = ui.global::<UsersJsonUi>();
    g.set_lines0(ModelRc::default());
    g.set_lines1(ModelRc::default());
}

/// The text of field `slot` ("" when the form is closed).
pub fn text(slot: usize) -> String {
    get(slot as i32).map(|w| w.text()).unwrap_or_default()
}

/// Field `slot` has an editor (tests).
#[cfg(test)]
pub fn is_open(slot: usize) -> bool {
    get(slot as i32).is_some()
}

/// Replaces field `slot`'s text as if typed (tests).
#[cfg(test)]
pub fn type_text(slot: usize, text: &str) {
    if let Some(w) = get(slot as i32) {
        w.set_text(text);
    }
}

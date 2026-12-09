//! The window's one grid context menu (`grid-menu` popup in `app.slint`, rows in `CollUi.menu`) shared
//! by the collection tabs and the query tabs. A screen other than the collection tabs shows it with
//! [`show`] and a handler; the collection tabs' menu-action callback asks [`dispatch`] first. The cell
//! edit dialog (`CollUi.edit-*`) is shared the same way ([`show_edit`] / [`dispatch_edit`]), and so is
//! the inline editor's "Save changes?" question ([`ask_blur`]). UI thread.

use std::cell::RefCell;

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{AppWindow, CollUi, GridMenuRow};

type Handler = Box<dyn Fn(&str)>;

/// A clickable menu row with action `id`.
pub fn menu_row(label: crate::Msg, id: &str, enabled: bool) -> GridMenuRow {
    GridMenuRow { label, id: id.into(), enabled, heading: false, pin: 0 }
}

/// A section heading (an empty label draws a separator).
pub fn menu_heading(label: crate::Msg) -> GridMenuRow {
    GridMenuRow { label, id: slint::SharedString::new(), enabled: false, heading: true, pin: 0 }
}

thread_local! {
    static HANDLER: RefCell<Option<std::rc::Rc<Handler>>> = const { RefCell::new(None) };
    static EDIT_HANDLER: RefCell<Option<std::rc::Rc<Handler>>> = const { RefCell::new(None) };
    static BLUR: RefCell<Option<BlurAnswers>> = const { RefCell::new(None) };
}

type BlurAnswers = (Box<dyn Fn()>, Box<dyn Fn()>);

/// An inline editor lost focus with a changed value (0.6.0 `cellEditBlur`): asks "Save changes?";
/// Save runs `save`, Cancel runs `discard`.
pub fn ask_blur(ui: &AppWindow, save: impl Fn() + 'static, discard: impl Fn() + 'static) {
    BLUR.with(|b| *b.borrow_mut() = Some((Box::new(save), Box::new(discard))));
    ui.global::<CollUi>().set_edit_blur_pending(true);
}

/// The question was answered (`CollUi.edit-blur-save` / `edit-blur-discard`).
pub fn answer_blur(save: bool) {
    if let Some((s, d)) = BLUR.with(|b| b.borrow_mut().take()) {
        if save {
            s();
        } else {
            d();
        }
    }
}

/// The editor it asked about is gone.
pub fn forget_blur() {
    BLUR.with(|b| *b.borrow_mut() = None);
}

/// Where the menu was last opened: follow-up popups (column chooser, reference menu) open there.
pub fn anchor(ui: &slint::Weak<AppWindow>) -> (f32, f32) {
    ui.upgrade().map(|ui| (ui.global::<CollUi>().get_menu_x(), ui.global::<CollUi>().get_menu_y())).unwrap_or_default()
}

/// Opens the menu at `(x, y)`; a click on a row calls `handler(id)`.
pub fn show(ui: &AppWindow, rows: Vec<GridMenuRow>, x: f32, y: f32, handler: impl Fn(&str) + 'static) {
    HANDLER.with(|h| *h.borrow_mut() = Some(std::rc::Rc::new(Box::new(handler))));
    let g = ui.global::<CollUi>();
    g.set_menu_filter_shown(false);
    g.set_menu(ModelRc::new(VecModel::from(rows)));
    g.set_menu_x(x);
    g.set_menu_y(y);
    ui.invoke_show_grid_menu();
}

/// The collection tabs took the menu over.
pub fn release() {
    HANDLER.with(|h| *h.borrow_mut() = None);
}

/// Runs the foreign handler of a clicked row; false when the collection tabs own the menu.
pub fn dispatch(id: &str) -> bool {
    let h = HANDLER.with(|h| h.borrow().clone());
    match h {
        Some(h) => {
            h(id);
            true
        }
        None => false,
    }
}

/// Opens the cell edit dialog for `path` with `text`; Save calls `handler(text)` (the handler closes
/// the dialog or sets `CollUi.edit-error`).
pub fn show_edit(ui: &AppWindow, path: &str, text: &str, multiline: bool, handler: impl Fn(&str) + 'static) {
    EDIT_HANDLER.with(|h| *h.borrow_mut() = Some(std::rc::Rc::new(Box::new(handler))));
    let g = ui.global::<CollUi>();
    g.set_edit_path(path.into());
    g.set_edit_text(text.into());
    g.set_edit_multiline(multiline);
    g.set_edit_error(Default::default());
    g.set_edit_open(true);
}

/// The collection tabs took the edit dialog over.
pub fn release_edit() {
    EDIT_HANDLER.with(|h| *h.borrow_mut() = None);
}

/// Runs the foreign edit handler; false when the collection tabs own the dialog.
pub fn dispatch_edit(text: &str) -> bool {
    let h = EDIT_HANDLER.with(|h| h.borrow().clone());
    match h {
        Some(h) => {
            h(text);
            true
        }
        None => false,
    }
}

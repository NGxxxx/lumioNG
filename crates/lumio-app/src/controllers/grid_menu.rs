//! The window's one grid context menu (`grid-menu` popup in `app.slint`, rows in `CollUi.menu`) shared
//! by the collection tabs, the query tabs and the sidebar ([`super::sidebar_menu`]). A screen other
//! than the collection tabs shows it with [`show`] and a handler; the collection tabs' menu-action
//! callback asks [`dispatch`] first. The cell edit dialog (`CollUi.edit-*`) is shared the same way
//! ([`show_edit`] / [`dispatch_edit`]), and so is the inline editor's "Save changes?" question
//! ([`ask_blur`]). Rows come flat from the menu builders: a [`menu_sub`] parent is followed by its
//! children; [`publish`] keeps the children out of `CollUi.menu` and hands them to `CollUi.submenu`
//! when the parent opens (0.6.0 ContextMenu `children`). UI thread.

use std::cell::RefCell;

use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::{AppWindow, CollUi, GridMenuRow};

type Handler = Box<dyn Fn(&str)>;

/// A clickable menu row with action `id`.
pub fn menu_row(label: crate::Msg, id: &str, enabled: bool) -> GridMenuRow {
    GridMenuRow { label, id: id.into(), enabled, heading: false, pin: 0, sub: false, child: false, check: 0 }
}

/// A parent row `label` (▸) with its submenu `children` (0.6.0 `children`); the children keep their
/// action ids.
pub fn menu_sub(label: crate::Msg, children: Vec<GridMenuRow>) -> Vec<GridMenuRow> {
    let parent = GridMenuRow { label, id: slint::SharedString::new(), enabled: true, heading: false, pin: 0, sub: true, child: false, check: 0 };
    std::iter::once(parent).chain(children.into_iter().map(|c| GridMenuRow { child: true, ..c })).collect()
}

/// The 0.6.0 Copy submenu (`copyMenuChildren`): value, field path, `_id`, the `n` selected rows as
/// JSON / CSV.
pub fn copy_children(n: &str, has_path: bool, has_id: bool) -> Vec<GridMenuRow> {
    use crate::msg::msg;
    vec![
        menu_row(msg("context_menu_copy_value", &[]), "copy_value", has_path),
        menu_row(msg("context_menu_copy_field_path", &[]), "copy_path", has_path),
        menu_row(msg("context_menu_copy_id", &[]), "copy_id", has_id),
        menu_row(msg("context_menu_copy_selected_json", &[n]), "copy_json", true),
        menu_row(msg("context_menu_copy_selected_csv", &[n]), "copy_csv", true),
    ]
}

/// Splits builder rows into the shown rows and, per shown row, its submenu rows (empty for a leaf).
pub fn split(rows: Vec<GridMenuRow>) -> (Vec<GridMenuRow>, Vec<Vec<GridMenuRow>>) {
    let mut top: Vec<GridMenuRow> = Vec::new();
    let mut subs: Vec<Vec<GridMenuRow>> = Vec::new();
    for r in rows {
        match subs.last_mut() {
            Some(children) if r.child => children.push(GridMenuRow { child: false, ..r }),
            _ => {
                // A child with no parent before it is shown as a plain row.
                top.push(GridMenuRow { child: false, ..r });
                subs.push(Vec::new());
            }
        }
    }
    (top, subs)
}

/// Sets the menu rows (submenus closed, nothing highlighted).
pub fn publish(g: &CollUi<'_>, rows: Vec<GridMenuRow>) {
    let (top, subs) = split(rows);
    SUBS.with(|s| *s.borrow_mut() = subs);
    g.set_menu(ModelRc::new(VecModel::from(top)));
    g.set_submenu(ModelRc::default());
    g.set_submenu_parent(-1);
    g.set_menu_active(-1);
}

/// The shown rows with each parent's submenu rows after it (tests: every row a menu offers).
#[cfg(test)]
pub fn rows_with_children(ui: &AppWindow) -> Vec<GridMenuRow> {
    let top: Vec<GridMenuRow> = ui.global::<CollUi>().get_menu().iter().collect();
    SUBS.with(|s| {
        let subs = s.borrow();
        top.into_iter().enumerate().flat_map(|(i, r)| std::iter::once(r).chain(subs.get(i).cloned().unwrap_or_default())).collect()
    })
}

/// A section heading; with an empty label (`Msg::default()`) only the divider line. Every heading
/// after the first row draws a divider above it.
pub fn menu_heading(label: crate::Msg) -> GridMenuRow {
    GridMenuRow { label, id: slint::SharedString::new(), enabled: false, heading: true, pin: 0, sub: false, child: false, check: 0 }
}

/// Row ids of every app context menu that write to the server (grid, "More actions", query results,
/// sidebar).
const WRITE_ACTIONS: &[&str] = &[
    "edit", "new_doc", "duplicate", "update_sel", "update_filter", "delete", "delete_filter", "import",
    "docs:new-db", "docs:new-coll", "docs:import", "docs:drop-db", "docs:insert", "docs:update-many",
    "docs:rename", "docs:duplicate", "docs:delete-many", "docs:truncate", "docs:drop-coll",
];

/// On a read-only session: disables the write rows and, when there was one, heads the menu with
/// the reason ("This connection is read-only"). Nothing changes otherwise.
pub fn gate_writes(rows: &mut Vec<GridMenuRow>, read_only: bool) {
    if !read_only {
        return;
    }
    let mut any = false;
    for r in rows.iter_mut().filter(|r| !r.heading && WRITE_ACTIONS.contains(&r.id.as_str())) {
        r.enabled = false;
        any = true;
    }
    if any {
        rows.insert(0, menu_heading(crate::msg::msg("watch_q_readonly_title", &[])));
    }
}

/// Keyboard step of the menu highlight (`CollUi.menu-step`): the next selectable row after `from` in
/// direction `dir` (±1), wrapping; from outside the list, the first (down) or last (up) one. -1 when
/// no row is selectable.
pub fn step(selectable: &[bool], from: i32, dir: i32) -> i32 {
    let n = selectable.len() as i32;
    let mut i = if (0..n).contains(&from) { from } else if dir > 0 { -1 } else { n };
    for _ in 0..n {
        i = (i + dir).rem_euclid(n);
        if selectable[i as usize] {
            return i;
        }
    }
    -1
}

/// Wires `CollUi.menu-step` (clickable rows: enabled, not headings) and `CollUi.menu-open-sub`.
pub fn wire(ui: &AppWindow) {
    let weak = ui.as_weak();
    ui.global::<CollUi>().on_menu_step(move |sub, from, dir| {
        let Some(ui) = weak.upgrade() else { return -1 };
        let g = ui.global::<CollUi>();
        let rows = if sub { g.get_submenu() } else { g.get_menu() };
        let selectable: Vec<bool> = rows.iter().map(|r| r.enabled && !r.heading).collect();
        step(&selectable, from, dir)
    });
    let weak = ui.as_weak();
    ui.global::<CollUi>().on_menu_open_sub(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let children = SUBS.with(|s| s.borrow().get(i.max(0) as usize).cloned().unwrap_or_default());
        ui.global::<CollUi>().set_submenu(ModelRc::new(VecModel::from(children)));
    });
}

thread_local! {
    static HANDLER: RefCell<Option<std::rc::Rc<Handler>>> = const { RefCell::new(None) };
    static EDIT_HANDLER: RefCell<Option<std::rc::Rc<Handler>>> = const { RefCell::new(None) };
    static BLUR: RefCell<Option<BlurAnswers>> = const { RefCell::new(None) };
    /// Submenu rows of each shown row of the current menu ([`publish`]).
    static SUBS: RefCell<Vec<Vec<GridMenuRow>>> = const { RefCell::new(Vec::new()) };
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
    publish(&g, rows);
    g.set_menu_x(x);
    g.set_menu_y(y);
    ui.invoke_show_grid_menu();
}

/// The collection tabs took the menu over.
pub fn release() {
    HANDLER.with(|h| *h.borrow_mut() = None);
}

/// The menu closed: its submenu rows and handler go.
pub fn closed() {
    HANDLER.with(|h| *h.borrow_mut() = None);
    SUBS.with(|s| *s.borrow_mut() = Vec::new());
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::msg::msg;

    #[test]
    fn step_skips_unselectable_rows_and_wraps() {
        // heading, item, divider, disabled, item, item
        let sel = [false, true, false, false, true, true];
        assert_eq!(step(&sel, -1, 1), 1, "Down with no highlight: first");
        assert_eq!(step(&sel, -1, -1), 5, "Up with no highlight: last");
        assert_eq!(step(&sel, 1, 1), 4, "skips the divider and the disabled row");
        assert_eq!(step(&sel, 5, 1), 1, "wraps down");
        assert_eq!(step(&sel, 1, -1), 5, "wraps up");
        assert_eq!(step(&sel, sel.len() as i32, -1), 5, "End");
        assert_eq!(step(&sel, 42, 1), 1, "a stale index starts over");
    }

    #[test]
    fn a_child_without_a_parent_is_a_plain_row() {
        let (top, subs) = split(vec![GridMenuRow { child: true, ..menu_row(msg("peek_quick_look", &[]), "peek", true) }]);
        assert!(!top[0].child && subs[0].is_empty());
    }

    #[test]
    fn read_only_sessions_disable_writes_with_the_reason_first() {
        let rows = || {
            [
                vec![menu_row(msg("peek_quick_look", &[]), "peek", true), menu_row(msg("context_menu_edit_cell", &[]), "edit", true)],
                menu_sub(msg("context_menu_delete", &[]), vec![menu_row(msg("context_menu_delete_selected", &[]), "delete", true)]),
                vec![menu_row(msg("namespace_panel_menu_drop_coll", &[]), "docs:drop-coll", true)],
            ]
            .concat()
        };
        let mut writable = rows();
        gate_writes(&mut writable, false);
        assert_eq!(writable, rows(), "a writable session's menu is unchanged");
        let mut ro = rows();
        gate_writes(&mut ro, true);
        assert!(ro[0].heading && ro[0].label.key == "watch_q_readonly_title", "the reason heads the menu");
        let enabled: Vec<(String, bool)> = ro[1..].iter().map(|r| (r.id.to_string(), r.enabled)).collect();
        assert_eq!(
            enabled,
            [("peek".into(), true), ("edit".into(), false), (String::new(), true), ("delete".into(), false), ("docs:drop-coll".into(), false)]
        );
        let mut reads = vec![menu_row(msg("peek_quick_look", &[]), "peek", true)];
        gate_writes(&mut reads, true);
        assert_eq!(reads.len(), 1, "no heading when nothing writes");
    }

    #[test]
    fn step_without_selectable_rows() {
        assert_eq!(step(&[], -1, 1), -1);
        assert_eq!(step(&[false, false], 0, 1), -1);
        assert_eq!(step(&[true], 0, 1), 0, "a single row stays highlighted");
    }

    #[test]
    fn submenu_children_stay_out_of_the_shown_rows() {
        let rows = [
            vec![menu_row(msg("peek_quick_look", &[]), "peek", true)],
            menu_sub(msg("context_menu_copy", &[]), vec![menu_row(msg("context_menu_copy_value", &[]), "copy_value", false), menu_row(msg("context_menu_copy_id", &[]), "copy_id", true)]),
            vec![menu_heading(crate::Msg::default())],
            menu_sub(msg("context_menu_delete", &[]), vec![menu_row(msg("context_menu_delete_selected", &[]), "delete", true)]),
        ]
        .concat();
        let (top, subs) = split(rows);
        assert_eq!(top.iter().map(|r| (r.id.to_string(), r.sub)).collect::<Vec<_>>(), [(String::from("peek"), false), (String::new(), true), (String::new(), false), (String::new(), true)]);
        assert_eq!(top[1].label.key, "context_menu_copy");
        assert!(top.iter().all(|r| !r.child));
        assert_eq!(subs.len(), top.len());
        assert_eq!(subs[1].iter().map(|r| r.id.to_string()).collect::<Vec<_>>(), ["copy_value", "copy_id"]);
        assert!(!subs[1][0].enabled && subs[1].iter().all(|r| !r.child && !r.sub), "children keep their state, unmarked");
        assert!(subs[0].is_empty() && subs[2].is_empty());
        assert_eq!(subs[3][0].id, "delete");
    }
}

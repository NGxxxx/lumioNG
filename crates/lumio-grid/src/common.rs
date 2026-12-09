//! Pieces shared by the three views: a lazy closure-backed model, row navigation/selection with
//! scroll requests, and the host action type.
use std::collections::BTreeSet;

use lumio_domain::grid::SortKey;
use lumio_domain::grid_nav::{extend_to, jump_to, move_cursor, toggle_at, NavState};
use lumio_domain::selection::{click_row_selection, ClickMods, RowSelection};
use slint::{Model, ModelNotify, ModelTracker};

use crate::keys::GridKey;
use crate::types::{Mods, StateData};

/// Something the host has to act on. Delivered through the closure given to `on_action`, after
/// the grid has updated its own state (so the host may call back into the grid).
#[derive(Debug, Clone, PartialEq)]
pub enum GridAction {
    /// Header click changed the sort keys: re-query with `lumio_domain::grid::build_sort`.
    Sort(Vec<SortKey>),
    /// Widths, order or pinned columns changed (persist via [`crate::table::TableLayout`]).
    LayoutChanged,
    /// Selection or cursor changed.
    SelectionChanged,
    /// Double click / Enter / F2 on a cell: open the editor for `path` of document `row`.
    EditCell { row: usize, path: String },
    /// Enter in the inline editor: write `text` to `path` of `row`; `advance` (bare Enter) = then edit
    /// the next row's cell, Ctrl / Cmd+Enter stays. The editor stays open until the host ends it.
    CommitEdit { row: usize, path: String, text: String, advance: bool },
    /// The inline editor closed without a change (Escape, or focus lost with the text unchanged).
    CancelEdit,
    /// The inline editor lost focus with a changed `text` (0.6.0 `cellEditBlur`: the host asks
    /// whether to save). The editor stays open.
    EditBlurred { row: usize, path: String, text: String },
    /// Double click / Enter on a whole document (tree doc row, JSON block).
    OpenDocument { row: usize },
    /// Space / `e`: quick-look drawer.
    Peek { row: usize, edit: bool },
    /// Right click. `row` = document index, `path` = field path (`None` on the row number /
    /// a document row), `x`/`y` = window position for the menu.
    ContextMenu { row: usize, path: Option<String>, x: f32, y: f32 },
    /// Right click on a header.
    HeaderMenu { path: String, x: f32, y: f32 },
    /// Text for the clipboard (the host owns the clipboard).
    Copy(String),
    /// `g` (from the cursor cell; `x`/`y` = 0) or a cell's "→" button (`x`/`y` = window position
    /// for the reference menu): follow a reference.
    FollowRef { row: usize, path: String, x: f32, y: f32 },
    NextPage,
    PrevPage,
    FocusSearch,
    /// Escape (the grid has already cleared its selection).
    Escape,
    /// Ctrl+Delete.
    DeleteSelected,
    /// Insert.
    NewDocument,
    /// Ctrl+Insert.
    DuplicateSelected,
}

pub(crate) type ActionHandler = Box<dyn Fn(&GridAction)>;

/// A lazy model whose row count and rows come from closures (rows are built only when a
/// component instantiates them: the visible rows of a `ListView`).
pub struct FnModel<T> {
    count: Box<dyn Fn() -> usize>,
    data: Box<dyn Fn(usize) -> Option<T>>,
    notify: ModelNotify,
}

impl<T> FnModel<T> {
    pub fn new(count: impl Fn() -> usize + 'static, data: impl Fn(usize) -> Option<T> + 'static) -> Self {
        FnModel { count: Box::new(count), data: Box::new(data), notify: ModelNotify::default() }
    }
    pub fn reset(&self) {
        self.notify.reset();
    }
    pub fn changed(&self, row: usize) {
        self.notify.row_changed(row);
    }
    pub fn changed_all(&self) {
        for r in 0..(self.count)() {
            self.notify.row_changed(r);
        }
    }
}

impl<T: Clone + 'static> Model for FnModel<T> {
    type Data = T;
    fn row_count(&self) -> usize {
        (self.count)()
    }
    fn row_data(&self, row: usize) -> Option<T> {
        (self.data)(row)
    }
    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

/// Scroll position, viewport and cursor/selection of a row list, plus the pending scroll request.
#[derive(Debug, Clone, PartialEq)]
pub struct RowNav {
    pub nav: NavState,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub viewport_w: f32,
    pub viewport_h: f32,
    pub row_h: f32,
    pub scroll_seq: i32,
    pub req_x: f32,
    pub req_y: f32,
}

impl Default for RowNav {
    fn default() -> Self {
        RowNav {
            nav: NavState::default(),
            scroll_x: 0.0,
            scroll_y: 0.0,
            // Until the first viewport event (e.g. before the window is shown).
            viewport_w: 800.0,
            viewport_h: 600.0,
            row_h: 24.0,
            scroll_seq: 0,
            req_x: 0.0,
            req_y: 0.0,
        }
    }
}

/// Outcome of a key handled by [`RowNav::key`].
#[derive(Debug, Clone, PartialEq)]
pub enum NavKey {
    /// Selection/cursor changed to this state.
    Nav(NavState),
    NotNav,
}

impl RowNav {
    pub fn rows_per_page(&self) -> isize {
        ((self.viewport_h / self.row_h).floor() as isize - 1).max(1)
    }

    pub fn cursor(&self) -> Option<usize> {
        self.nav.cursor
    }

    /// Rows a command applies to: the selection, else the cursor row.
    pub fn target_rows(&self) -> Vec<usize> {
        if self.nav.selected.is_empty() {
            self.nav.cursor.into_iter().collect()
        } else {
            self.nav.selected.iter().copied().collect()
        }
    }

    /// Row navigation keys of the legacy grid (arrows / j k, Home, End, PageUp/Down, x).
    pub fn key(&self, key: GridKey, mods: Mods, row_count: usize) -> NavKey {
        let at = self.nav.cursor.map_or(-1, |c| c as isize);
        let n = row_count;
        let s = &self.nav;
        let next = match key {
            GridKey::Down | GridKey::Char('j') if mods.shift => extend_to(s, at + 1, n),
            GridKey::Down | GridKey::Char('j') => move_cursor(s, 1, n),
            GridKey::Up | GridKey::Char('k') if mods.shift => {
                extend_to(s, if self.nav.cursor.is_none() { n as isize - 1 } else { at - 1 }, n)
            }
            GridKey::Up | GridKey::Char('k') => move_cursor(s, -1, n),
            GridKey::Home if mods.shift => extend_to(s, 0, n),
            GridKey::Home => jump_to(s, 0, n),
            GridKey::End if mods.shift => extend_to(s, n as isize - 1, n),
            GridKey::End => jump_to(s, n as isize - 1, n),
            GridKey::PageDown => jump_to(s, at.max(0) + self.rows_per_page(), n),
            GridKey::PageUp => jump_to(s, at.max(0) - self.rows_per_page(), n),
            GridKey::Char('x') if n > 0 => toggle_at(s, self.nav.cursor.unwrap_or(0)),
            _ => return NavKey::NotNav,
        };
        NavKey::Nav(next)
    }

    /// Mouse click on a row (plain / ctrl toggle / shift range from the anchor).
    pub fn click(&self, row: usize, mods: Mods) -> NavState {
        let current = RowSelection { selected: self.nav.selected.clone(), anchor: self.nav.anchor };
        let sel = click_row_selection(&current, row, ClickMods { ctrl: mods.command(), shift: mods.shift }, None);
        NavState { cursor: Some(row), anchor: sel.anchor, selected: sel.selected }
    }

    /// Right click outside the selection selects that row; inside it keeps the selection.
    pub fn context(&self, row: usize) -> NavState {
        if self.nav.selected.contains(&row) {
            NavState { cursor: Some(row), ..self.nav.clone() }
        } else {
            NavState { cursor: Some(row), anchor: Some(row), selected: BTreeSet::from([row]) }
        }
    }

    /// Replace the nav state; returns the rows whose selected flag changed.
    pub fn set_nav(&mut self, next: NavState) -> Vec<usize> {
        let changed: Vec<usize> = self.nav.selected.symmetric_difference(&next.selected).copied().collect();
        self.nav = next;
        changed
    }

    /// Request a vertical scroll that makes `row` (uniform height) visible; `false` if it already is.
    pub fn ensure_row_visible(&mut self, row: usize) -> bool {
        let top = row as f32 * self.row_h;
        let bottom = top + self.row_h;
        let y = if top < self.scroll_y {
            top
        } else if bottom > self.scroll_y + self.viewport_h {
            bottom - self.viewport_h
        } else {
            return false;
        };
        self.request_scroll(self.scroll_x, y.max(0.0));
        true
    }

    pub fn request_scroll(&mut self, x: f32, y: f32) {
        self.req_x = x;
        self.req_y = y;
        self.scroll_seq = self.scroll_seq.wrapping_add(1);
        // Assume the component applies it; the next viewport event confirms the real values.
        self.scroll_x = x;
        self.scroll_y = y;
    }

    pub fn state(&self, content_w: f32, cursor_col: i32, fixed_w: f32, row_offset: i32, rownum_w: f32) -> StateData {
        (
            content_w,
            cursor_col,
            self.nav.cursor.map_or(-1, |c| c as i32),
            fixed_w,
            self.row_h,
            row_offset,
            rownum_w,
            self.scroll_seq,
            self.req_x,
            self.req_y,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nav_with(cursor: usize) -> RowNav {
        RowNav { nav: jump_to(&NavState::default(), cursor as isize, 100), ..RowNav::default() }
    }

    #[test]
    fn arrow_keys_move_and_extend() {
        let n = nav_with(5);
        let NavKey::Nav(s) = n.key(GridKey::Down, Mods::default(), 100) else { panic!() };
        assert_eq!(s.cursor, Some(6));
        let NavKey::Nav(s) = n.key(GridKey::Up, Mods { shift: true, ..Mods::default() }, 100) else { panic!() };
        assert_eq!(s.selected, BTreeSet::from([4, 5]));
        let NavKey::Nav(s) = n.key(GridKey::End, Mods::default(), 100) else { panic!() };
        assert_eq!(s.cursor, Some(99));
        assert_eq!(n.key(GridKey::Char('q'), Mods::default(), 100), NavKey::NotNav);
    }

    #[test]
    fn page_keys_use_viewport_height() {
        let n = RowNav { viewport_h: 240.0, row_h: 24.0, ..nav_with(0) };
        assert_eq!(n.rows_per_page(), 9);
        let NavKey::Nav(s) = n.key(GridKey::PageDown, Mods::default(), 100) else { panic!() };
        assert_eq!(s.cursor, Some(9));
    }

    #[test]
    fn click_semantics() {
        let n = nav_with(3);
        let s = n.click(6, Mods { shift: true, ..Mods::default() });
        assert_eq!(s.selected, BTreeSet::from([3, 4, 5, 6]));
        assert_eq!(s.cursor, Some(6));
        let s = n.click(8, Mods { ctrl: true, ..Mods::default() });
        assert_eq!(s.selected, BTreeSet::from([3, 8]));
        let ctx = RowNav { nav: s, ..RowNav::default() }.context(8);
        assert_eq!(ctx.selected, BTreeSet::from([3, 8]));
    }

    #[test]
    fn set_nav_reports_changed_rows() {
        let mut n = nav_with(3);
        let changed = n.set_nav(jump_to(&n.nav, 4, 10));
        assert_eq!(changed, vec![3, 4]);
    }

    #[test]
    fn ensure_row_visible_requests_scroll() {
        let mut n = RowNav { viewport_h: 240.0, row_h: 24.0, ..RowNav::default() };
        assert!(!n.ensure_row_visible(5));
        assert!(n.ensure_row_visible(20));
        assert_eq!(n.req_y, 21.0 * 24.0 - 240.0);
        assert_eq!(n.scroll_seq, 1);
        assert!(n.ensure_row_visible(0));
        assert_eq!(n.req_y, 0.0);
    }
}

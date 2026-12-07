//! Keyboard-navigation math for the grid; positions are display positions `0..row_count`.
//! Every helper returns a new state. Port of `gridNav.ts`.
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NavState {
    pub cursor: Option<usize>,
    pub anchor: Option<usize>,
    pub selected: BTreeSet<usize>,
}

fn clamp(pos: isize, row_count: usize) -> usize {
    pos.clamp(0, row_count as isize - 1) as usize
}

/// Single-select `pos` (clamped); unchanged on an empty grid.
pub fn jump_to(s: &NavState, pos: isize, row_count: usize) -> NavState {
    if row_count == 0 {
        return s.clone();
    }
    let p = clamp(pos, row_count);
    NavState { cursor: Some(p), anchor: Some(p), selected: BTreeSet::from([p]) }
}

/// Move the cursor by `delta` and single-select it; with no cursor, go to the first (delta > 0)
/// or last (delta < 0) row.
pub fn move_cursor(s: &NavState, delta: isize, row_count: usize) -> NavState {
    if row_count == 0 {
        return s.clone();
    }
    match s.cursor {
        None => jump_to(s, if delta < 0 { row_count as isize - 1 } else { 0 }, row_count),
        Some(c) => jump_to(s, c as isize + delta, row_count),
    }
}

/// Select the inclusive range anchor..pos (anchor defaults to pos) and move the cursor to pos.
pub fn extend_to(s: &NavState, pos: isize, row_count: usize) -> NavState {
    if row_count == 0 {
        return s.clone();
    }
    let p = clamp(pos, row_count);
    let anchor = s.anchor.unwrap_or(p);
    NavState { cursor: Some(p), anchor: Some(anchor), selected: (anchor.min(p)..=anchor.max(p)).collect() }
}

/// Toggle `pos` in the selection (others kept), moving cursor and anchor to it.
pub fn toggle_at(s: &NavState, pos: usize) -> NavState {
    let mut selected = s.selected.clone();
    if !selected.remove(&pos) {
        selected.insert(pos);
    }
    NavState { cursor: Some(pos), anchor: Some(pos), selected }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(cursor: Option<usize>, anchor: Option<usize>, sel: &[usize]) -> NavState {
        NavState { cursor, anchor, selected: sel.iter().copied().collect() }
    }
    fn empty() -> NavState {
        NavState::default()
    }

    #[test]
    fn move_from_none() {
        assert_eq!(move_cursor(&empty(), 1, 10).cursor, Some(0));
        assert_eq!(move_cursor(&empty(), -1, 10).cursor, Some(9));
    }
    #[test]
    fn move_single_selects() {
        assert_eq!(move_cursor(&st(Some(2), Some(0), &[0, 1, 2]), 1, 10), st(Some(3), Some(3), &[3]));
    }
    #[test]
    fn move_clamps() {
        assert_eq!(move_cursor(&st(Some(0), Some(0), &[0]), -1, 5).cursor, Some(0));
        assert_eq!(move_cursor(&st(Some(4), Some(4), &[4]), 3, 5).cursor, Some(4));
    }
    #[test]
    fn move_empty_grid_unchanged() {
        let r = move_cursor(&empty(), 1, 0);
        assert_eq!(r, empty());
        assert_eq!(r.cursor, None);
    }
    #[test]
    fn move_does_not_mutate() {
        let s = st(Some(1), Some(1), &[1]);
        let _ = move_cursor(&s, 1, 5);
        assert_eq!(s, st(Some(1), Some(1), &[1]));
    }

    #[test]
    fn extend_forwards() {
        let r = extend_to(&st(Some(2), Some(2), &[2]), 5, 10);
        assert_eq!(r.selected, st(None, None, &[2, 3, 4, 5]).selected);
        assert_eq!(r.cursor, Some(5));
        assert_eq!(r.anchor, Some(2));
    }
    #[test]
    fn extend_backwards() {
        assert_eq!(extend_to(&st(Some(5), Some(5), &[5]), 2, 10).selected, st(None, None, &[2, 3, 4, 5]).selected);
    }
    #[test]
    fn extend_null_anchor_clamp_empty() {
        assert_eq!(extend_to(&empty(), 3, 10).selected, st(None, None, &[3]).selected);
        assert_eq!(extend_to(&st(Some(2), Some(2), &[2]), 99, 4).cursor, Some(3));
        assert_eq!(extend_to(&empty(), 1, 0), empty());
    }
    #[test]
    fn extend_does_not_mutate() {
        let from2 = st(Some(2), Some(2), &[2]);
        let _ = extend_to(&from2, 5, 10);
        assert_eq!(from2.selected, st(None, None, &[2]).selected);
    }

    #[test]
    fn toggle_adds() {
        let r = toggle_at(&st(Some(1), Some(1), &[1]), 4);
        assert_eq!(r.selected, st(None, None, &[1, 4]).selected);
        assert_eq!(r.cursor, Some(4));
    }
    #[test]
    fn toggle_twice_restores() {
        let s = st(Some(1), Some(1), &[1]);
        assert_eq!(toggle_at(&toggle_at(&s, 4), 4).selected, s.selected);
    }
    #[test]
    fn toggle_does_not_mutate() {
        let s = st(Some(1), Some(1), &[1]);
        let _ = toggle_at(&s, 4);
        assert_eq!(s.selected, st(None, None, &[1]).selected);
    }

    #[test]
    fn jump_clamps() {
        assert_eq!(jump_to(&empty(), 99, 10), st(Some(9), Some(9), &[9]));
        assert_eq!(jump_to(&empty(), -5, 10).cursor, Some(0));
    }
    #[test]
    fn jump_empty_grid() {
        assert_eq!(jump_to(&empty(), 3, 0), empty());
    }
}

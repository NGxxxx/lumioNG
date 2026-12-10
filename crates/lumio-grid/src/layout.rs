//! Pure column geometry of the table: display order (pinned first), x positions, the horizontal
//! window, hit testing and drag-reorder. No Slint types; unit-tested here.
//!
//! Coordinates: the scrollable content starts with the row-number column, then the pinned columns,
//! then the unpinned ones. Pinned columns (and the row numbers) stay on screen: their `x` is a
//! *screen* x, an unpinned column's `x` is a *content* x. With horizontal scroll `s`, content
//! `[s, s + fixed_w)` lies under the pinned block.
use std::collections::{HashMap, HashSet};
use std::ops::Range;

use lumio_domain::colwidth::{clamp_width, column_window};

/// Width used when a column has no computed/saved width.
pub const FALLBACK_W: f32 = 120.0;
/// Extra px rendered on each side of the viewport (horizontal overscan).
pub const H_OVERSCAN: f32 = 160.0;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ColumnLayout {
    /// Column paths in display order (pinned first).
    pub paths: Vec<String>,
    pub widths: Vec<f32>,
    /// Screen x for pinned columns, content x for the others.
    pub xs: Vec<f32>,
    /// The first `pinned` display columns are pinned.
    pub pinned: usize,
    pub rownum_w: f32,
    /// Row numbers + pinned columns.
    pub fixed_w: f32,
    /// Total scrollable width.
    pub content_w: f32,
}

/// What a pointer x lands on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    RowNumber,
    Column(usize),
    Nothing,
}

impl ColumnLayout {
    /// `order`: every column path in the user's order; pinned ones are moved first (relative order kept).
    pub fn build(order: &[String], widths: &HashMap<String, f32>, pinned: &HashSet<String>, rownum_w: f32) -> Self {
        let (mut paths, rest): (Vec<String>, Vec<String>) = order.iter().cloned().partition(|p| pinned.contains(p));
        let pinned_n = paths.len();
        paths.extend(rest);
        let widths: Vec<f32> = paths.iter().map(|p| widths.get(p).copied().unwrap_or(FALLBACK_W)).collect();
        let mut xs = Vec::with_capacity(paths.len());
        let mut x = rownum_w;
        for w in &widths {
            xs.push(x);
            x += w;
        }
        let fixed_w = rownum_w + widths[..pinned_n].iter().sum::<f32>();
        ColumnLayout { paths, widths, xs, pinned: pinned_n, rownum_w, fixed_w, content_w: x }
    }

    pub fn len(&self) -> usize {
        self.paths.len()
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    pub fn is_pinned(&self, col: usize) -> bool {
        col < self.pinned
    }

    pub fn index_of(&self, path: &str) -> Option<usize> {
        self.paths.iter().position(|p| p == path)
    }

    /// Unpinned display columns to render for horizontal scroll `scroll_x` and viewport width
    /// `viewport_w`; `must_include` (display index, e.g. the cursor column) is always kept.
    pub fn window(&self, scroll_x: f32, viewport_w: f32, must_include: Option<usize>) -> Range<usize> {
        let unpinned = &self.widths[self.pinned..];
        let must = must_include.and_then(|c| c.checked_sub(self.pinned));
        let w = column_window(unpinned, scroll_x.max(0.0), (viewport_w - self.fixed_w).max(0.0), H_OVERSCAN, must);
        (w.start + self.pinned)..(w.end + self.pinned)
    }

    /// Column under content x `x` with horizontal scroll `scroll_x`.
    pub fn hit(&self, x: f32, scroll_x: f32) -> Hit {
        let screen = x - scroll_x;
        if screen < self.rownum_w {
            return Hit::RowNumber;
        }
        let find = |range: Range<usize>, pos: f32| {
            range.into_iter().find(|&i| pos >= self.xs[i] && pos < self.xs[i] + self.widths[i])
        };
        let found = if screen < self.fixed_w { find(0..self.pinned, screen) } else { find(self.pinned..self.len(), x) };
        found.map_or(Hit::Nothing, Hit::Column)
    }

    /// New display order after dropping column `from` with its centre at `center` (same x space
    /// as `xs`). A column moves only within its own group (pinned / unpinned).
    pub fn reorder(&self, from: usize, center: f32) -> Vec<String> {
        let group = if self.is_pinned(from) { 0..self.pinned } else { self.pinned..self.len() };
        let mut paths = self.paths.clone();
        if !group.contains(&from) {
            return paths;
        }
        let before = group
            .clone()
            .filter(|&i| i != from && self.xs[i] + self.widths[i] / 2.0 < center)
            .count();
        let target = group.start + before;
        let p = paths.remove(from);
        paths.insert(target, p);
        paths
    }

    /// Horizontal scroll that brings column `col` fully into view (unpinned only), or `None` if it
    /// is already visible.
    pub fn scroll_to_column(&self, col: usize, scroll_x: f32, viewport_w: f32) -> Option<f32> {
        if col < self.pinned || col >= self.len() {
            return None;
        }
        let (x, w) = (self.xs[col], self.widths[col]);
        let left = scroll_x + self.fixed_w;
        let right = scroll_x + viewport_w;
        if x < left {
            Some((x - self.fixed_w).max(0.0))
        } else if x + w > right {
            Some((x + w - viewport_w).min(x - self.fixed_w).max(0.0))
        } else {
            None
        }
    }
}

/// Merge the user's saved order with the current column paths: the saved order is kept as is
/// (including paths absent from this page, so it survives a page without that column) and new
/// paths are appended in their schema order. Display with [`present_in_order`].
pub fn merge_order(saved: &[String], current: &[String]) -> Vec<String> {
    let seen: HashSet<&str> = saved.iter().map(String::as_str).collect();
    let mut out = saved.to_vec();
    out.extend(current.iter().filter(|p| !seen.contains(p.as_str())).cloned());
    out
}

/// Most paths a column order keeps (it is saved in prefs per namespace).
pub const ORDER_CAP: usize = 500;

/// Bounds `order` to `cap` paths so dynamic keys (`stats.<date>`…) cannot grow it without end: past
/// the cap, the last paths absent from `current` and not `kept` (hidden / pinned) are dropped.
/// Returns whether anything was dropped.
pub fn cap_order(order: &mut Vec<String>, current: &[String], kept: impl Fn(&str) -> bool, cap: usize) -> bool {
    if order.len() <= cap {
        return false;
    }
    let present: HashSet<&str> = current.iter().map(String::as_str).collect();
    let mut excess = order.len() - cap;
    let mut drop = vec![false; order.len()];
    for (i, p) in order.iter().enumerate().rev() {
        if excess == 0 {
            break;
        }
        if !present.contains(p.as_str()) && !kept(p) {
            drop[i] = true;
            excess -= 1;
        }
    }
    let mut i = 0;
    order.retain(|_| {
        i += 1;
        !drop[i - 1]
    });
    true
}

/// The paths of `order` that are in `current`, in `order`'s order.
pub fn present_in_order(order: &[String], current: &[String]) -> Vec<String> {
    let present: HashSet<&str> = current.iter().map(String::as_str).collect();
    order.iter().filter(|p| present.contains(p.as_str())).cloned().collect()
}

/// A dragged width, clamped like the initial widths.
pub fn resized_width(px: f32) -> f32 {
    clamp_width(px)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn layout(pinned: &[&str]) -> ColumnLayout {
        let order = s(&["a", "b", "c", "d", "e"]);
        let widths: HashMap<String, f32> = order.iter().map(|p| (p.clone(), 100.0)).collect();
        let pinned: HashSet<String> = pinned.iter().map(|p| p.to_string()).collect();
        ColumnLayout::build(&order, &widths, &pinned, 40.0)
    }

    #[test]
    fn build_puts_pinned_first_and_positions_columns() {
        let l = layout(&["c"]);
        assert_eq!(l.paths, s(&["c", "a", "b", "d", "e"]));
        assert_eq!(l.xs, vec![40.0, 140.0, 240.0, 340.0, 440.0]);
        assert_eq!((l.pinned, l.fixed_w, l.content_w), (1, 140.0, 540.0));
        assert!(l.is_pinned(0) && !l.is_pinned(1));
        assert_eq!(l.index_of("d"), Some(3));
    }

    #[test]
    fn cap_order_drops_the_last_absent_paths_only() {
        let mut order = s(&["a", "x1", "b", "x2", "h", "x3"]);
        let current = s(&["a", "b"]);
        assert!(!cap_order(&mut order.clone(), &current, |_| false, 6));
        assert!(cap_order(&mut order, &current, |p| p == "h", 4));
        assert_eq!(order, s(&["a", "x1", "b", "h"]));
        // Never drops present or kept paths, even if the cap cannot be met.
        let mut order = s(&["a", "b", "h", "x"]);
        cap_order(&mut order, &current, |p| p == "h", 1);
        assert_eq!(order, s(&["a", "b", "h"]));
    }

    #[test]
    fn missing_width_falls_back() {
        let l = ColumnLayout::build(&s(&["x"]), &HashMap::new(), &HashSet::new(), 0.0);
        assert_eq!(l.widths, vec![FALLBACK_W]);
    }

    #[test]
    fn window_covers_visible_unpinned_columns() {
        let order: Vec<String> = (0..100).map(|i| format!("f{i}")).collect();
        let widths = order.iter().map(|p| (p.clone(), 100.0)).collect();
        let l = ColumnLayout::build(&order, &widths, &HashSet::new(), 40.0);
        let w = l.window(0.0, 500.0, None);
        assert_eq!(w.start, 0);
        assert!(w.end >= 5 && w.end <= 8, "{w:?}");
        let w = l.window(5000.0, 500.0, None);
        assert!(w.start <= 49 && w.start >= 46 && w.end <= 57, "{w:?}");
        // must-include keeps a far column
        let w = l.window(0.0, 500.0, Some(90));
        assert_eq!(w.end, 91);
    }

    #[test]
    fn window_with_pinned_offsets_indices() {
        let l = layout(&["a", "b"]);
        let w = l.window(0.0, 1000.0, None);
        assert_eq!(w, 2..5);
    }

    #[test]
    fn hit_testing() {
        let l = layout(&["c"]);
        assert_eq!(l.hit(10.0, 0.0), Hit::RowNumber);
        assert_eq!(l.hit(50.0, 0.0), Hit::Column(0)); // pinned c
        assert_eq!(l.hit(150.0, 0.0), Hit::Column(1)); // a
        // scrolled by 200: screen 50 is still the pinned column, content 350 is "d"
        assert_eq!(l.hit(250.0, 200.0), Hit::Column(0));
        assert_eq!(l.hit(350.0, 200.0), Hit::Column(3));
        assert_eq!(l.hit(1000.0, 0.0), Hit::Nothing);
    }

    #[test]
    fn reorder_within_group() {
        let l = layout(&[]);
        // drag "a" (x 40..140) to centre 300 → after b (centre 190), before c (centre 290)? 300 > 290 → after c
        assert_eq!(l.reorder(0, 300.0), s(&["b", "c", "a", "d", "e"]));
        // drag "e" to the far left
        assert_eq!(l.reorder(4, 0.0), s(&["e", "a", "b", "c", "d"]));
        // unchanged when dropped on itself
        assert_eq!(l.reorder(2, 290.0), s(&["a", "b", "c", "d", "e"]));
        // a pinned column cannot leave its group
        let p = layout(&["d"]);
        assert_eq!(p.reorder(0, 1000.0), s(&["d", "a", "b", "c", "e"]));
        assert_eq!(p.reorder(4, 0.0), s(&["d", "e", "a", "b", "c"]));
    }

    #[test]
    fn scroll_to_column_brings_it_into_view() {
        let l = layout(&["a"]); // fixed 140; b@140, c@240, d@340, e@440
        assert_eq!(l.scroll_to_column(0, 0.0, 300.0), None);
        assert_eq!(l.scroll_to_column(1, 0.0, 300.0), None);
        assert_eq!(l.scroll_to_column(3, 0.0, 300.0), Some(140.0)); // right edge 440 - 300
        assert_eq!(l.scroll_to_column(1, 100.0, 300.0), Some(0.0)); // left of the pinned block
    }

    #[test]
    fn merge_order_keeps_saved_and_appends_new() {
        assert_eq!(merge_order(&s(&["c", "x", "a"]), &s(&["a", "b", "c"])), s(&["c", "x", "a", "b"]));
        assert_eq!(present_in_order(&s(&["c", "x", "a", "b"]), &s(&["a", "b", "c"])), s(&["c", "a", "b"]));
        assert_eq!(merge_order(&[], &s(&["a", "b"])), s(&["a", "b"]));
    }

    #[test]
    fn resized_width_is_clamped() {
        assert_eq!(resized_width(5.0), lumio_domain::colwidth::MIN_COL_W);
        assert_eq!(resized_width(123.4), 123.0);
    }
}

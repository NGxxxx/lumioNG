//! Column virtualization for the Slint grid. `gridView.ts` itself only declares the TS interface
//! between grid stores and components (no logic to port); Slint virtualizes rows (`ListView`)
//! but columns must be virtualized by hand, which is what this module provides.
//! See also `colwidth::column_window` (px overscan + must-include column, the legacy algorithm).
use std::ops::Range;

/// Indices of the columns that overlap `[scroll_x, scroll_x + viewport_w)`, widened by
/// `overscan` columns on each side and clamped to `0..widths.len()`. Empty grid → `0..0`.
/// A negative `scroll_x` counts as 0.
pub fn visible_columns(widths: &[f32], scroll_x: f32, viewport_w: f32, overscan: usize) -> Range<usize> {
    let lo = scroll_x.max(0.0);
    let hi = scroll_x + viewport_w;
    let mut x = 0.0;
    let (mut start, mut end) = (None, 0);
    for (i, w) in widths.iter().enumerate() {
        if x >= hi {
            break;
        }
        let next = x + w;
        if next > lo {
            start.get_or_insert(i);
            end = i + 1;
        }
        x = next;
    }
    match start {
        // Nothing overlaps (scrolled past the content, or zero-width viewport), like `column_window`.
        None => 0..0,
        Some(s) => s.saturating_sub(overscan)..(end + overscan).min(widths.len()),
    }
}

/// X offset (px from the left edge of the scrollable content) of column `index`:
/// the sum of the widths before it. Use it to place the first visible column.
pub fn column_offset(widths: &[f32], index: usize) -> f32 {
    widths[..index.min(widths.len())].iter().sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w100() -> Vec<f32> {
        vec![100.0; 100]
    }

    #[test]
    fn viewport_columns_without_overscan() {
        assert_eq!(visible_columns(&w100(), 1000.0, 500.0, 0), 10..15);
    }
    #[test]
    fn overscan_counts_columns() {
        assert_eq!(visible_columns(&w100(), 1000.0, 500.0, 2), 8..17);
    }
    #[test]
    fn partial_columns_are_visible() {
        assert_eq!(visible_columns(&w100(), 1050.0, 500.0, 0), 10..16);
    }
    #[test]
    fn clamps_at_both_edges() {
        assert_eq!(visible_columns(&w100(), 0.0, 300.0, 5), 0..8);
        assert_eq!(visible_columns(&w100(), 9800.0, 300.0, 5), 93..100);
    }
    #[test]
    fn negative_scroll_is_zero() {
        assert_eq!(visible_columns(&w100(), -250.0, 300.0, 0), 0..1);
    }
    #[test]
    fn uneven_widths() {
        assert_eq!(visible_columns(&[50.0, 300.0, 50.0, 50.0], 60.0, 100.0, 0), 1..2);
        assert_eq!(visible_columns(&[50.0, 300.0, 50.0, 50.0], 60.0, 300.0, 1), 0..4);
    }
    #[test]
    fn empty_grid() {
        assert_eq!(visible_columns(&[], 0.0, 500.0, 3), 0..0);
    }
    #[test]
    fn scrolled_past_content_or_zero_viewport_is_empty() {
        assert_eq!(visible_columns(&[100.0, 100.0], 500.0, 100.0, 1), 0..0);
        assert_eq!(visible_columns(&w100(), 1000.0, 0.0, 2), 0..0);
    }
    #[test]
    fn matches_column_window_with_zero_overscan() {
        let w = [30.0, 120.0, 75.0, 200.0, 10.0, 90.0];
        for sx in [0.0, 15.0, 150.0, 224.0, 300.0, 500.0] {
            let cw = crate::colwidth::column_window(&w, sx, 160.0, 0.0, None);
            assert_eq!(visible_columns(&w, sx, 160.0, 0), cw.start..cw.end, "scroll {sx}");
        }
    }
    #[test]
    fn offset_of_first_visible_column() {
        let w = [50.0, 300.0, 50.0, 50.0];
        assert_eq!(column_offset(&w, 0), 0.0);
        assert_eq!(column_offset(&w, 2), 350.0);
        assert_eq!(column_offset(&w, 99), 450.0);
    }
}

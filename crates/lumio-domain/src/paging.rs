//! Pagination: page count, clamping, skip offset. Port of `paging.ts`. Pages are 1-based.

/// Above this row count, "Show all" asks for confirmation first.
pub const SHOW_ALL_WARN_THRESHOLD: usize = 5000;

/// Page count for `total` records of `size`; at least 1, even when empty or `size == 0`.
pub fn page_count(total: usize, size: usize) -> usize {
    if size == 0 {
        return 1;
    }
    total.div_ceil(size).max(1)
}

/// Clamp `page` into `[1, count]`, flooring fractions; NaN/invalid → 1. (`f64` because it often
/// comes from a typed page-number field.)
pub fn clamp_page(page: f64, count: usize) -> usize {
    if !page.is_finite() || page < 1.0 {
        return 1;
    }
    if page > count as f64 {
        return count;
    }
    page.floor() as usize
}

/// Documents to skip to reach the start of `page`.
pub fn skip_for(page: usize, size: usize) -> usize {
    page.saturating_sub(1) * size
}

/// The rows of `page` out of an already materialized list.
pub fn page_slice<T>(rows: &[T], page: usize, size: usize) -> &[T] {
    let start = skip_for(page, size).min(rows.len());
    let end = start.saturating_add(size).min(rows.len());
    &rows[start..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_zero_total() {
        assert_eq!(page_count(0, 50), 1);
    }
    #[test]
    fn count_even() {
        assert_eq!(page_count(100, 50), 2);
    }
    #[test]
    fn count_remainder() {
        assert_eq!(page_count(101, 50), 3);
    }
    #[test]
    fn count_one_page() {
        assert_eq!(page_count(50, 50), 1);
    }
    #[test]
    fn count_zero_size() {
        assert_eq!(page_count(100, 0), 1);
    }

    #[test]
    fn clamp_below() {
        assert_eq!(clamp_page(0.0, 5), 1);
    }
    #[test]
    fn clamp_above() {
        assert_eq!(clamp_page(6.0, 5), 5);
    }
    #[test]
    fn clamp_in_range() {
        assert_eq!(clamp_page(3.0, 5), 3);
    }
    #[test]
    fn clamp_nan() {
        assert_eq!(clamp_page(f64::NAN, 5), 1);
    }

    #[test]
    fn skip_page_one() {
        assert_eq!(skip_for(1, 50), 0);
    }
    #[test]
    fn skip_page_three() {
        assert_eq!(skip_for(3, 50), 100);
    }

    const ROWS: [i32; 5] = [1, 2, 3, 4, 5];
    #[test]
    fn slice_first() {
        assert_eq!(page_slice(&ROWS, 1, 2), [1, 2]);
    }
    #[test]
    fn slice_middle() {
        assert_eq!(page_slice(&ROWS, 2, 2), [3, 4]);
    }
    #[test]
    fn slice_short_last() {
        assert_eq!(page_slice(&ROWS, 3, 2), [5]);
    }
    #[test]
    fn slice_past_end() {
        assert!(page_slice(&ROWS, 4, 2).is_empty());
    }
}

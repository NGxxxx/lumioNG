//! "Last connected" display and ordering. Port of `legacy/web/src/lib/domain/recency.ts`.

use std::cmp::Ordering;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;
const MONTH: i64 = 30 * DAY;
const YEAR: i64 = 365 * DAY;

/// `Intl.RelativeTimeFormatUnit` subset used here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelativeUnit {
    Second,
    Minute,
    Hour,
    Day,
    Month,
    Year,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelativeParts {
    pub value: i64,
    pub unit: RelativeUnit,
}

/// JS `Math.round(diff / unit)`: halves round toward +∞.
fn js_round_div(diff: i64, unit: i64) -> i64 {
    (diff as f64 / unit as f64 + 0.5).floor() as i64
}

/// `{ value, unit }` for a relative-time formatter, picking the coarsest unit that reads
/// naturally. Negative value = past. Times are epoch milliseconds.
pub fn relative_parts(ms: i64, now: i64) -> RelativeParts {
    let diff = ms - now;
    let abs = diff.abs();
    let (unit, size) = if abs < MINUTE {
        (RelativeUnit::Second, 1000)
    } else if abs < HOUR {
        (RelativeUnit::Minute, MINUTE)
    } else if abs < DAY {
        (RelativeUnit::Hour, HOUR)
    } else if abs < MONTH {
        (RelativeUnit::Day, DAY)
    } else if abs < YEAR {
        (RelativeUnit::Month, MONTH)
    } else {
        (RelativeUnit::Year, YEAR)
    };
    RelativeParts { value: js_round_div(diff, size), unit }
}

/// Sort by last-connected time descending; never-connected (`None`) sink to the end, each group
/// keeping its original relative order (stable sort). Returns a new vector.
pub fn sort_by_recency<T: Clone>(list: &[T], last_connected_at: impl Fn(&T) -> Option<i64>) -> Vec<T> {
    let mut out = list.to_vec();
    out.sort_by(|a, b| match (last_connected_at(a), last_connected_at(b)) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(an), Some(bn)) => bn.cmp(&an),
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use RelativeUnit::*;

    // Date.parse("2026-07-05T12:00:00Z")
    const NOW: i64 = 1_783_252_800_000;

    fn rp(value: i64, unit: RelativeUnit) -> RelativeParts {
        RelativeParts { value, unit }
    }

    #[test]
    fn picks_seconds_under_a_minute() {
        assert_eq!(relative_parts(NOW - 30_000, NOW), rp(-30, Second));
    }
    #[test]
    fn picks_minutes_under_an_hour() {
        assert_eq!(relative_parts(NOW - 5 * 60_000, NOW), rp(-5, Minute));
    }
    #[test]
    fn picks_hours_under_a_day() {
        assert_eq!(relative_parts(NOW - 3 * 3_600_000, NOW), rp(-3, Hour));
    }
    #[test]
    fn picks_days_under_a_month() {
        assert_eq!(relative_parts(NOW - 2 * 86_400_000, NOW), rp(-2, Day));
    }
    #[test]
    fn picks_months_under_a_year() {
        assert_eq!(relative_parts(NOW - 60 * 86_400_000, NOW), rp(-2, Month));
    }
    #[test]
    fn picks_years_beyond_that() {
        assert_eq!(relative_parts(NOW - 400 * 86_400_000, NOW), rp(-1, Year));
    }

    #[derive(Clone)]
    struct C {
        id: u32,
        at: Option<i64>,
    }
    fn ids(list: &[C]) -> Vec<u32> {
        list.iter().map(|c| c.id).collect()
    }

    #[test]
    fn sorts_descending_by_last_connected_at() {
        let list = [C { id: 1, at: Some(100) }, C { id: 2, at: Some(300) }, C { id: 3, at: Some(200) }];
        assert_eq!(ids(&sort_by_recency(&list, |c| c.at)), [2, 3, 1]);
    }
    #[test]
    fn sinks_never_connected_entries_to_the_end_preserving_their_relative_order() {
        let list = [C { id: 1, at: None }, C { id: 2, at: Some(100) }, C { id: 3, at: None }];
        assert_eq!(ids(&sort_by_recency(&list, |c| c.at)), [2, 1, 3]);
    }
    #[test]
    fn does_not_mutate_the_input() {
        let list = [C { id: 1, at: Some(1) }, C { id: 2, at: Some(2) }];
        let sorted = sort_by_recency(&list, |c| c.at);
        assert_eq!(ids(&sorted), [2, 1]);
        assert_eq!(ids(&list), [1, 2]);
    }
    // Rust-only: JS Math.round sends halves toward +∞.
    #[test]
    fn rounds_halves_like_js() {
        assert_eq!(relative_parts(NOW - 2_500, NOW).value, -2);
        assert_eq!(relative_parts(NOW + 2_500, NOW).value, 3);
    }
}

//! Local-time helpers for ported code that used JS `Date` local getters/constructors.
//! The caller supplies `offset_minutes(epoch_ms)` = minutes east of UTC at that instant (DST-aware
//! if it likes), the same convention as `cell_preview::preview_cell_local`.
use crate::js_compat::{civil_from_ms, days_from_civil, parse_iso_ms};

/// Minutes east of UTC at a UTC instant (ms). The app passes the OS time zone (ruling 12).
pub type OffsetFn<'a> = &'a dyn Fn(i64) -> i32;

/// UTC instant of a local wall-clock time expressed as "ms since epoch as if UTC".
pub(crate) fn local_to_utc(local_ms: i64, off: OffsetFn) -> i64 {
    let guess = local_ms - i64::from(off(local_ms)) * 60_000;
    local_ms - i64::from(off(guess)) * 60_000
}

/// Local wall-clock of a UTC instant, as "ms since epoch as if UTC".
pub(crate) fn utc_to_local(utc_ms: i64, off: OffsetFn) -> i64 {
    utc_ms + i64::from(off(utc_ms)) * 60_000
}

/// Local wall-clock fields; `day` may overflow/underflow like JS `new Date(y, m, d)`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LocalCivil {
    pub y: i64,
    /// 1-based month.
    pub m: u32,
    pub d: i64,
    pub ms_of_day: i64,
}

/// `new Date(y, m - 1, d, …).getTime()`.
pub(crate) fn local_civil(c: LocalCivil, off: OffsetFn) -> i64 {
    let local = (days_from_civil(c.y, c.m, 1) + c.d - 1) * 86_400_000 + c.ms_of_day;
    local_to_utc(local, off)
}

/// Local calendar fields of a UTC instant: (year, month 1-based, day, h, m, s, ms).
pub(crate) fn local_fields(utc_ms: i64, off: OffsetFn) -> (i64, u32, u32, i64, i64, i64, i64) {
    civil_from_ms(utc_to_local(utc_ms, off))
}

/// `Date.parse` for ISO-8601 text with JS's zone rule: a date-only form is UTC, a date-time
/// without `Z`/offset is LOCAL time. `None` = NaN.
pub(crate) fn parse_date_local(s: &str, off: OffsetFn) -> Option<f64> {
    let ms = parse_iso_ms(s)?;
    let zoned = s.len() <= 10 || s.ends_with(['Z', 'z']) || s.get(10..).is_some_and(|t| t.contains(['+', '-']));
    Some(if zoned { ms } else { local_to_utc(ms as i64, off) as f64 })
}

//! Local-time helpers for ported code that used JS `Date` local getters/constructors.
//! The caller supplies `offset_minutes(epoch_ms)` = minutes east of UTC at that instant (DST-aware
//! if it likes), the same convention as `cell_preview::preview_cell_local`.
use crate::js::{civil_from_ms, days_from_civil, parse_iso_ms};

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

/// Local "YYYY-MM-DD HH:MM:SS.mmm" of a UTC instant (header stamp of the command log file, 0.6.0 `stamp`).
pub fn format_local_stamp(utc_ms: i64, off: OffsetFn) -> String {
    let (y, mo, d, h, mi, s, ms) = local_fields(utc_ms, off);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}.{ms:03}")
}

/// Local "HH:MM:SS" of a UTC instant (status-bar server time; 0.6.0 used `toLocaleTimeString`).
pub fn format_local_clock(utc_ms: i64, off: OffsetFn) -> String {
    let (_, _, _, h, mi, s, _) = local_fields(utc_ms, off);
    format!("{h:02}:{mi:02}:{s:02}")
}

/// Epoch ms of the `localTime` date of a serverStatus reply (ExtJSON text); `None` when absent.
pub fn server_local_time_ms(server_status_json: &str) -> Option<i64> {
    let v: serde_json::Value = serde_json::from_str(server_status_json).ok()?;
    let iso = crate::extjson::date_iso_from_ext(v.get("localTime")?)?;
    crate::js::parse_iso_ms(&iso).filter(|n| n.is_finite()).map(|n| n as i64)
}

#[cfg(test)]
mod stamp_tests {
    use super::*;

    #[test]
    fn stamp_is_local_wall_clock_with_milliseconds() {
        // 2026-10-16T12:03:07.120Z at UTC+2.
        let ms = 1_792_152_187_120;
        assert_eq!(format_local_stamp(ms, &|_| 120), "2026-10-16 14:03:07.120");
        assert_eq!(format_local_stamp(ms, &|_| 0), "2026-10-16 12:03:07.120");
    }

    #[test]
    fn clock_is_local_hours_minutes_seconds() {
        let ms = 1_792_152_187_120;
        assert_eq!(format_local_clock(ms, &|_| 120), "14:03:07");
        assert_eq!(format_local_clock(ms, &|_| -300), "07:03:07");
    }

    #[test]
    fn server_local_time_reads_both_date_shapes() {
        assert_eq!(server_local_time_ms(r#"{"localTime":{"$date":"2026-10-16T12:03:07.120Z"}}"#), Some(1_792_152_187_120));
        assert_eq!(server_local_time_ms(r#"{"localTime":{"$date":{"$numberLong":"1792152187120"}}}"#), Some(1_792_152_187_120));
        assert_eq!(server_local_time_ms(r#"{"uptime":1}"#), None);
        assert_eq!(server_local_time_ms("not json"), None);
    }
}

//! The OS time zone, for dates shown and typed in LOCAL time (ruling 12: like 0.6.0, which used the
//! browser's zone). `lumio-domain` stays pure and takes the offset as a function argument.

use chrono::{Local, Offset, TimeZone};

/// Minutes east of UTC of the OS time zone at the instant `epoch_ms` (DST-aware: the offset of that
/// instant, not of today). 0 when the instant is out of range.
pub fn utc_offset_minutes(epoch_ms: i64) -> i32 {
    match Local.timestamp_millis_opt(epoch_ms) {
        chrono::LocalResult::Single(dt) => dt.offset().fix().local_minus_utc() / 60,
        chrono::LocalResult::Ambiguous(dt, _) => dt.offset().fix().local_minus_utc() / 60,
        chrono::LocalResult::None => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_offset_is_whole_minutes_within_a_day_and_matches_chrono() {
        for ms in [0_i64, 1_700_000_000_000, 1_720_000_000_000] {
            let off = utc_offset_minutes(ms);
            assert!(off.abs() < 24 * 60, "{off}");
            let expected = Local.timestamp_millis_opt(ms).unwrap().offset().fix().local_minus_utc() / 60;
            assert_eq!(off, expected);
        }
    }

    #[test]
    fn grid_previews_use_it() {
        let v = serde_json::json!({ "$date": "2024-01-15T12:00:00Z" });
        let local = lumio_domain::cell_preview::preview_cell_local(Some(&v), 120, &utc_offset_minutes).text;
        let utc = lumio_domain::cell_preview::preview_cell_local(Some(&v), 120, &|_| 0).text;
        let shifted = lumio_domain::cell_preview::preview_cell_local(Some(&v), 120, &|_| 7 * 60).text;
        assert_eq!(utc, "2024-01-15 12:00");
        assert_eq!(shifted, "2024-01-15 19:00");
        if utc_offset_minutes(1_705_320_000_000) == 0 {
            assert_eq!(local, utc);
        } else {
            assert_ne!(local, utc);
        }
    }
}

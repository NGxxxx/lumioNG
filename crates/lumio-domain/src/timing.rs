//! Debounce for "type to filter/search" inputs and short duration text. Port of `timing.ts`.
//! The debouncer is a pure state machine driven by the caller's clock (the UI polls it from a
//! timer), instead of owning a `setTimeout`.
use crate::js_compat::js_num_str;
use crate::json_util::{js_round, to_fixed};

/// Shared by grid quick-search, namespace filter and tree find-field.
pub const SEARCH_DEBOUNCE_MS: u64 = 250;

/// Collapses a burst of calls into a single delayed action: `schedule` replaces any pending action
/// and re-arms the deadline; `cancel` drops it; `poll(now)` hands it out once the deadline passed.
#[derive(Debug, Clone)]
pub struct Debouncer<A> {
    ms: u64,
    pending: Option<(u64, A)>,
}

impl<A> Debouncer<A> {
    pub fn new(ms: u64) -> Self {
        Debouncer { ms, pending: None }
    }

    pub fn schedule(&mut self, now_ms: u64, action: A) {
        self.pending = Some((now_ms + self.ms, action));
    }

    pub fn cancel(&mut self) {
        self.pending = None;
    }

    /// When the pending action is due, if any (for arming a one-shot timer).
    pub fn deadline(&self) -> Option<u64> {
        self.pending.as_ref().map(|(d, _)| *d)
    }

    /// The pending action once `now_ms` reached its deadline.
    pub fn poll(&mut self, now_ms: u64) -> Option<A> {
        match &self.pending {
            Some((d, _)) if now_ms >= *d => self.pending.take().map(|(_, a)| a),
            _ => None,
        }
    }
}

/// Short human duration: "88 ms", "1.2 s", "1 min 5 s".
pub fn format_duration(ms: f64) -> String {
    if ms < 1000.0 {
        return format!("{} ms", js_num_str(js_round(ms)));
    }
    if ms < 60_000.0 {
        return format!("{} s", to_fixed((ms / 100.0).floor() / 10.0, 1));
    }
    let s = js_round(ms / 1000.0) as i64;
    format!("{} min {} s", s / 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_once_after_delay() {
        let mut d = Debouncer::new(100);
        d.schedule(0, "a");
        assert_eq!(d.poll(99), None);
        assert_eq!(d.poll(100), Some("a"));
        assert_eq!(d.poll(200), None);
    }

    #[test]
    fn rearms_and_runs_only_last() {
        let mut d = Debouncer::new(100);
        d.schedule(0, "first");
        assert_eq!(d.poll(50), None);
        d.schedule(50, "second");
        assert_eq!(d.poll(100), None);
        assert_eq!(d.poll(150), Some("second"));
    }

    #[test]
    fn cancel_drops_pending() {
        let mut d = Debouncer::new(100);
        d.schedule(0, 1);
        d.cancel();
        assert_eq!(d.poll(1000), None);
    }

    #[test]
    fn cancel_without_pending_is_noop() {
        let mut d: Debouncer<()> = Debouncer::new(100);
        d.cancel();
        assert_eq!(d.deadline(), None);
    }

    #[test]
    fn durations() {
        assert_eq!(format_duration(0.0), "0 ms");
        assert_eq!(format_duration(87.6), "88 ms");
        assert_eq!(format_duration(1234.0), "1.2 s");
        assert_eq!(format_duration(59_940.0), "59.9 s");
        assert_eq!(format_duration(65_000.0), "1 min 5 s");
    }
}

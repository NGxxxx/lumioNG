//! Session health decisions (pure part of `sessionHealth.svelte.ts`):
//! open sessions are pinged every 30 s; a failed ping marks a healthy session degraded, three
//! consecutive failures reconnect it, and a session still down after a reconnect is retried with
//! backoff. Timers and I/O live in `controllers::sessions`.

use std::time::Duration;

/// How often open sessions are pinged.
pub const PING_INTERVAL: Duration = Duration::from_secs(30);
/// Consecutive failed pings before the session is actively reconnected.
pub const RECONNECT_AFTER_FAILURES: u32 = 3;
/// Waits before each retry of a session that was connected and then lost; the last value repeats.
pub const RETRY_BACKOFF: [Duration; 4] = [Duration::from_secs(30), Duration::from_secs(60), Duration::from_secs(120), Duration::from_secs(300)];

/// Whether the ping timer has work: a live session to ping or a lost one awaiting its retry.
pub fn ping_timer_needed(live: usize, lost: usize) -> bool {
    live > 0 || lost > 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Connecting,
    Connected,
    /// Connected before, but the last health ping failed.
    Degraded,
    Error,
}

impl Status {
    /// The index `StatusDot` shows (ui/widgets.slint).
    pub fn ui(self) -> i32 {
        match self {
            Status::Connecting => 0,
            Status::Connected => 1,
            Status::Degraded => 2,
            Status::Error => 3,
        }
    }

    pub fn is_live(self) -> bool {
        matches!(self, Status::Connected | Status::Degraded)
    }
}

/// What to do after a ping of a session whose status is `status`, with `failures` earlier failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PingVerdict {
    /// New consecutive-failure count.
    pub failures: u32,
    /// New status, when it changes.
    pub set_status: Option<Status>,
    /// The session just turned degraded: tell the user (once).
    pub announce: bool,
    /// Reconnect now.
    pub reconnect: bool,
}

pub fn after_ping(status: Status, failures: u32, ok: bool) -> PingVerdict {
    let none = PingVerdict { failures, set_status: None, announce: false, reconnect: false };
    if !status.is_live() {
        return none; // a reconnect is already under way, or it failed: its own flow owns the status
    }
    if ok {
        return PingVerdict { failures: 0, set_status: (status == Status::Degraded).then_some(Status::Connected), ..none };
    }
    let n = failures + 1;
    let turned = status == Status::Connected;
    let reconnect = n >= RECONNECT_AFTER_FAILURES;
    PingVerdict { failures: if reconnect { 0 } else { n }, set_status: turned.then_some(Status::Degraded), announce: turned, reconnect }
}

/// Delay before retry number `attempts` (0-based) of a lost session.
pub fn backoff(attempts: u32) -> Duration {
    RETRY_BACKOFF[(attempts as usize).min(RETRY_BACKOFF.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ping_timer_needs_a_live_or_lost_session() {
        assert!(!ping_timer_needed(0, 0));
        assert!(ping_timer_needed(1, 0));
        assert!(ping_timer_needed(0, 1));
    }

    #[test]
    fn a_failed_ping_degrades_once_and_the_third_reconnects() {
        let v = after_ping(Status::Connected, 0, false);
        assert_eq!(v, PingVerdict { failures: 1, set_status: Some(Status::Degraded), announce: true, reconnect: false });
        let v = after_ping(Status::Degraded, 1, false);
        assert_eq!(v, PingVerdict { failures: 2, set_status: None, announce: false, reconnect: false });
        let v = after_ping(Status::Degraded, 2, false);
        assert!(v.reconnect);
        assert_eq!(v.failures, 0);
    }

    #[test]
    fn a_good_ping_heals_a_degraded_session() {
        let v = after_ping(Status::Degraded, 2, true);
        assert_eq!(v, PingVerdict { failures: 0, set_status: Some(Status::Connected), announce: false, reconnect: false });
        assert_eq!(after_ping(Status::Connected, 0, true).set_status, None);
    }

    #[test]
    fn sessions_that_are_connecting_or_failed_are_left_alone() {
        for s in [Status::Connecting, Status::Error] {
            let v = after_ping(s, 1, false);
            assert_eq!(v, PingVerdict { failures: 1, set_status: None, announce: false, reconnect: false });
        }
    }

    #[test]
    fn backoff_grows_then_stays_at_five_minutes() {
        assert_eq!(backoff(0), Duration::from_secs(30));
        assert_eq!(backoff(3), Duration::from_secs(300));
        assert_eq!(backoff(9), Duration::from_secs(300));
    }
}

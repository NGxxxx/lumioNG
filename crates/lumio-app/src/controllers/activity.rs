//! App-wide activity indicator of the status bar (port of `stores/activity.svelte.ts`): ref-counted,
//! so concurrent operations keep it busy until the last one ends; the label is the message key of
//! the most recently started one.
//!
//! Only foreground work joins it: callers opt in with [`crate::bridge::Bridge::run_busy`]. Background
//! polls (health check, status-bar server facts, the Overview dashboard, watch streams) use the plain
//! `Bridge::run`, so they never keep the status bar on "Running…".

use std::sync::Mutex;

use crate::bridge::lock;

/// The ref-counted activity state (0.6.0 `createActivity`).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Activity {
    depth: usize,
    label: Option<&'static str>,
}

impl Activity {
    pub fn busy(&self) -> bool {
        self.depth > 0
    }

    /// Message key of the most recently started operation while busy.
    pub fn label(&self) -> Option<&'static str> {
        self.label
    }

    pub fn begin(&mut self, key: &'static str) {
        self.depth += 1;
        self.label = Some(key);
    }

    pub fn end(&mut self) {
        self.depth = self.depth.saturating_sub(1);
        if self.depth == 0 {
            self.label = None;
        }
    }
}

static ACTIVITY: Mutex<Activity> = Mutex::new(Activity { depth: 0, label: None });

/// Starts an operation; returns the label to show.
pub fn begin(key: &'static str) -> &'static str {
    let mut a = lock(&ACTIVITY);
    a.begin(key);
    key
}

/// Ends an operation; returns the label to show (`""` = idle).
pub fn end() -> &'static str {
    let mut a = lock(&ACTIVITY);
    a.end();
    if a.busy() { a.label().unwrap_or("") } else { "" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_idle() {
        let a = Activity::default();
        assert!(!a.busy());
        assert_eq!(a.label(), None);
    }

    #[test]
    fn begin_sets_busy_and_label_end_clears_when_the_last_op_finishes() {
        let mut a = Activity::default();
        a.begin("status_bar_loading");
        assert!(a.busy());
        assert_eq!(a.label(), Some("status_bar_loading"));
        a.end();
        assert!(!a.busy());
        assert_eq!(a.label(), None);
    }

    #[test]
    fn ref_counts_concurrent_ops_label_is_the_most_recent() {
        let mut a = Activity::default();
        a.begin("status_bar_loading");
        a.begin("common_running");
        assert_eq!(a.label(), Some("common_running"));
        a.end();
        assert!(a.busy(), "one op still in flight");
        a.end();
        assert!(!a.busy());
        assert_eq!(a.label(), None);
    }

    #[test]
    fn end_never_drives_the_count_below_zero() {
        let mut a = Activity::default();
        a.end();
        assert!(!a.busy());
        a.begin("x");
        assert!(a.busy());
    }
}

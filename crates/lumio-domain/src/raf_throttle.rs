//! Collapses repeated calls into at most one per frame, keeping the latest arguments. Port of
//! `rafThrottle.ts` as a pure state machine: the UI calls `push` on every event, asks for a frame
//! callback when `push` returns `true`, and calls `take` in that callback.
#[derive(Debug, Clone)]
pub struct FrameThrottle<T> {
    pending: Option<T>,
}

impl<T> Default for FrameThrottle<T> {
    fn default() -> Self {
        FrameThrottle { pending: None }
    }
}

impl<T> FrameThrottle<T> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records the latest arguments; `true` when a frame must be requested (none pending yet).
    pub fn push(&mut self, args: T) -> bool {
        self.pending.replace(args).is_none()
    }

    /// The frame fired: the latest arguments, if not cancelled.
    pub fn take(&mut self) -> Option<T> {
        self.pending.take()
    }

    /// Drops a pending frame's arguments.
    pub fn cancel(&mut self) {
        self.pending = None;
    }

    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapses_calls_into_one_with_latest_args() {
        let mut t = FrameThrottle::new();
        assert!(t.push(1));
        assert!(!t.push(2));
        assert!(!t.push(3));
        assert_eq!(t.take(), Some(3));
        assert_eq!(t.take(), None);
    }

    #[test]
    fn schedules_again_after_frame() {
        let mut t = FrameThrottle::new();
        assert!(t.push("a"));
        assert_eq!(t.take(), Some("a"));
        assert!(t.push("b"));
        assert_eq!(t.take(), Some("b"));
    }

    #[test]
    fn cancel_drops_pending() {
        let mut t = FrameThrottle::new();
        t.push(1);
        t.cancel();
        assert_eq!(t.take(), None);
        assert!(!t.is_pending());
    }
}

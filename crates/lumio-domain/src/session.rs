//! Pure helpers for session identity, color allocation, and labels.
//! Port of `legacy/web/src/lib/domain/session.ts`.

pub const SESSION_COLORS: [&str; 8] = ["#3b82f6", "#22c55e", "#f59e0b", "#ef4444", "#a855f7", "#06b6d4", "#ec4899", "#84cc16"];

pub fn saved_session_id(conn_id: u32) -> String {
    format!("conn:{conn_id}")
}

pub fn adhoc_session_id(seq: u64) -> String {
    format!("adhoc:{seq}")
}

pub fn adhoc_label(seq: u64) -> String {
    format!("Session #{seq}")
}

/// First palette color not in `used_colors`; wraps to the start when all are taken.
pub fn alloc_color<S: AsRef<str>>(used_colors: &[S]) -> &'static str {
    SESSION_COLORS
        .iter()
        .find(|c| !used_colors.iter().any(|u| u.as_ref() == **c))
        .copied()
        .unwrap_or(SESSION_COLORS[used_colors.len() % SESSION_COLORS.len()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_stable_ids() {
        assert_eq!(saved_session_id(7), "conn:7");
        assert_eq!(adhoc_session_id(2), "adhoc:2");
    }
    #[test]
    fn labels_ad_hoc_sessions() {
        assert_eq!(adhoc_label(3), "Session #3");
    }
    #[test]
    fn allocates_the_first_free_color() {
        let none: [&str; 0] = [];
        assert_eq!(alloc_color(&none), SESSION_COLORS[0]);
        assert_eq!(alloc_color(&[SESSION_COLORS[0]]), SESSION_COLORS[1]);
        assert_eq!(alloc_color(&[SESSION_COLORS[1]]), SESSION_COLORS[0]);
    }
    #[test]
    fn wraps_when_the_palette_is_exhausted() {
        assert_eq!(alloc_color(&SESSION_COLORS), SESSION_COLORS[0]);
    }
}

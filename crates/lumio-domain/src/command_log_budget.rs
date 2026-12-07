//! Memory budget for the command log: recent commands keep their full text; once the total grows
//! past the budget, the oldest entries are cut down to a preview. Port of `commandLogBudget.ts`.
//! Lengths are UTF-16 units like the TS code (the budget numbers were tuned in those units).
use crate::js_compat::{clip_utf16, utf16_len};

/// What the budget needs from a log entry.
pub trait BudgetEntry: Clone {
    fn text(&self) -> &str;
    /// Replace the kept text with its clipped preview and mark the entry clipped (full length stays known).
    fn clip_to(&mut self, text: String);
}

/// The first `preview` units of `text`.
pub fn clip_text(text: &str, preview: usize) -> &str {
    clip_utf16(text, preview)
}

/// Clips the oldest entries until the kept text fits `budget`; `None` when everything already fits
/// (the caller keeps its list untouched).
pub fn enforce_budget<T: BudgetEntry>(entries: &[T], budget: usize, preview: usize) -> Option<Vec<T>> {
    let mut total: usize = entries.iter().map(|e| utf16_len(e.text())).sum();
    if total <= budget {
        return None;
    }
    let mut out = entries.to_vec();
    for e in out.iter_mut() {
        if total <= budget {
            break;
        }
        let len = utf16_len(e.text());
        if len <= preview {
            continue;
        }
        let text = clip_text(e.text(), preview).to_string();
        total -= len - utf16_len(&text);
        e.clip_to(text);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    struct E {
        text: String,
        length: usize,
        clipped: bool,
    }
    impl BudgetEntry for E {
        fn text(&self) -> &str {
            &self.text
        }
        fn clip_to(&mut self, text: String) {
            self.text = text;
            self.clipped = true;
        }
    }
    fn e(n: usize) -> E {
        E { text: "x".repeat(n), length: n, clipped: false }
    }

    #[test]
    fn under_budget_untouched() {
        assert_eq!(enforce_budget(&[e(100), e(200)], 1000, 10), None);
    }

    #[test]
    fn clips_oldest_first_only_as_needed() {
        let list = [e(500), e(500), e(500)];
        let out = enforce_budget(&list, 1100, 10).unwrap();
        assert_eq!(out.iter().map(|x| (x.text.len(), x.clipped)).collect::<Vec<_>>(), [(10, true), (500, false), (500, false)]);
        assert_eq!(out[2], list[2]);
        assert_eq!(out[0].length, 500);
    }

    #[test]
    fn skips_entries_at_preview_size() {
        let out = enforce_budget(&[e(5), e(500), e(500)], 600, 10).unwrap();
        assert_eq!(out.iter().map(|x| x.text.len()).collect::<Vec<_>>(), [5, 10, 500]);
    }

    #[test]
    fn may_clip_newest_alone() {
        assert_eq!(enforce_budget(&[e(5000)], 1000, 10).unwrap()[0].text.len(), 10);
    }

    #[test]
    fn clip_text_cuts_to_preview() {
        assert_eq!(clip_text("abc", 10), "abc");
        assert_eq!(clip_text("abcdef", 3), "abc");
    }
}

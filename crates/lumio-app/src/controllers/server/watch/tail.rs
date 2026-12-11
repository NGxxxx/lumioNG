//! The live tables of the Watch tab: rows only ever arrive at the end and leave at the front (the
//! bounded buffer drops its oldest), so the window's model is updated by those two steps instead of
//! being rebuilt on every redraw. UI thread.

use std::cell::RefCell;
use std::collections::VecDeque;

use slint::{Model, ModelNotify, ModelTracker};

/// A model that drops rows at the front and appends at the end, each in one notification.
#[derive(Default)]
pub struct TailModel<T> {
    rows: RefCell<VecDeque<T>>,
    notify: ModelNotify,
}

impl<T: Clone + 'static> Model for TailModel<T> {
    type Data = T;
    fn row_count(&self) -> usize {
        self.rows.borrow().len()
    }
    fn row_data(&self, row: usize) -> Option<T> {
        self.rows.borrow().get(row).cloned()
    }
    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

impl<T: Clone + 'static> TailModel<T> {
    pub fn drop_front(&self, n: usize) {
        let n = n.min(self.rows.borrow().len());
        if n > 0 {
            self.rows.borrow_mut().drain(..n);
            self.notify.row_removed(0, n);
        }
    }

    pub fn append(&self, rows: Vec<T>) {
        if rows.is_empty() {
            return;
        }
        let at = self.rows.borrow().len();
        let n = rows.len();
        self.rows.borrow_mut().extend(rows);
        self.notify.row_added(at, n);
    }

    pub fn reset(&self, rows: Vec<T>) {
        *self.rows.borrow_mut() = rows.into();
        self.notify.reset();
    }
}

/// How the rows on screen follow the buffer.
#[derive(Debug, PartialEq)]
pub enum Step {
    /// Drop this many rows at the front, then append the entries with a seq above `after` that pass
    /// the filter.
    Tail { drop: usize, after: u64 },
    /// Another tab, filter or a cleared buffer: rebuild every row.
    Rebuild,
}

/// The step from the rows on screen (`shown`: their seqs, ascending; `last`: the newest seq looked at
/// so far) to a buffer whose oldest entry has seq `first` (`None`: empty). `same_view`: the same tab
/// and filter as when `shown` was built.
pub fn step(shown: &[u64], last: u64, first: Option<u64>, same_view: bool) -> Step {
    if !same_view {
        return Step::Rebuild;
    }
    let drop = match first {
        Some(f) => shown.partition_point(|s| *s < f),
        None => shown.len(),
    };
    Step::Tail { drop, after: last }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_entries_append_and_trimmed_ones_drop() {
        assert_eq!(step(&[3, 5, 8], 9, Some(4), true), Step::Tail { drop: 1, after: 9 });
        assert_eq!(step(&[3, 5, 8], 9, Some(3), true), Step::Tail { drop: 0, after: 9 });
        assert_eq!(step(&[3, 5, 8], 9, Some(12), true), Step::Tail { drop: 3, after: 9 }, "all trimmed");
        assert_eq!(step(&[3, 5, 8], 9, None, true), Step::Tail { drop: 3, after: 9 }, "cleared");
        assert_eq!(step(&[], 0, Some(1), true), Step::Tail { drop: 0, after: 0 });
        assert_eq!(step(&[3], 3, Some(1), false), Step::Rebuild);
    }

    #[test]
    fn the_model_drops_at_the_front_and_appends_at_the_end() {
        let m = TailModel::<u32>::default();
        m.reset(vec![1, 2, 3]);
        m.append(vec![4, 5]);
        m.drop_front(2);
        m.drop_front(0);
        m.append(Vec::new());
        assert_eq!(m.iter().collect::<Vec<_>>(), [3, 4, 5]);
        assert_eq!(m.row_data(3), None);
        m.drop_front(9);
        assert_eq!(m.row_count(), 0);
    }
}

//! The state of a list that draws only the rows on screen, kept in step
//! with what it lists as that's rendered.

use std::cell::RefCell;

use gpui_kit::{ListAlignment, ListState, px};

/// How far past the pane's edges rows are drawn, so a scroll doesn't
/// show a gap before the next frame.
const OVERDRAW: f32 = 300.;

/// A [`ListState`] and what it was last told it lists: which thing (a
/// pull request's Files, say), and its rows.
pub(super) struct Rows<K, R> {
    state: ListState,
    shown: RefCell<Option<(K, Vec<R>)>>,
}

impl<K: PartialEq, R: PartialEq + Clone> Rows<K, R> {
    pub(super) fn new() -> Self {
        Self {
            state: ListState::new(0, ListAlignment::Top, px(OVERDRAW)),
            shown: RefCell::new(None),
        }
    }

    /// The state for `rows` of `key`. Another key starts from the top.
    /// The same key with other rows stays where it's scrolled to: the
    /// rows that differ, between those the same at the start and at the
    /// end, are measured again, and the rest keep their heights.
    pub(super) fn show(&self, key: K, rows: &[R]) -> ListState {
        let mut shown = self.shown.borrow_mut();
        match &mut *shown {
            Some((old_key, old)) if *old_key == key => {
                if old.as_slice() != rows {
                    let (start, old_end, count) = changed(old, rows);
                    self.state.splice(start..old_end, count);
                    old.clear();
                    old.extend_from_slice(rows);
                }
            }
            _ => {
                self.state.reset(rows.len());
                *shown = Some((key, rows.to_vec()));
            }
        }
        self.state.clone()
    }

    /// The first row on screen, counted from 0.
    pub(super) fn top(&self) -> usize {
        self.state.logical_scroll_top().item_ix
    }

    /// How many rows the list was last given.
    pub(super) fn len(&self) -> usize {
        self.shown
            .borrow()
            .as_ref()
            .map_or(0, |(_, rows)| rows.len())
    }
}

/// What to replace in `old` to make `new`: where the change starts, where
/// it ends in `old`, and how many rows of `new` take its place.
fn changed<R: PartialEq>(old: &[R], new: &[R]) -> (usize, usize, usize) {
    let start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let end = old[start..]
        .iter()
        .rev()
        .zip(new[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    (start, old.len() - end, new.len() - end - start)
}

#[cfg(test)]
mod tests {
    use super::changed;

    #[test]
    fn finds_the_rows_that_changed() {
        // Rows added before the last (a reply box under new comments).
        assert_eq!(changed(&[1, 2, 9], &[1, 2, 3, 4, 9]), (2, 2, 2));
        // Rows removed from the middle (a file marked viewed folds).
        assert_eq!(changed(&[1, 2, 3, 4, 9], &[1, 4, 9]), (1, 3, 0));
        // One replaced; all replaced; grown from nothing; emptied.
        assert_eq!(changed(&[1, 2, 3], &[1, 7, 3]), (1, 2, 1));
        assert_eq!(changed(&[1, 2], &[3, 4, 5]), (0, 2, 3));
        assert_eq!(changed(&[], &[1, 2]), (0, 0, 2));
        assert_eq!(changed(&[1, 2], &[]), (0, 2, 0));
        // Repeats: the change is still one range that makes the new rows.
        assert_eq!(changed(&[1, 1], &[1, 1, 1]), (2, 2, 1));
    }
}

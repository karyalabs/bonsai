//! The state of a list that draws only the rows on screen, kept in step
//! with what it lists as that's rendered.

use std::{
    cell::{Cell, RefCell},
    hash::{DefaultHasher, Hash, Hasher as _},
    ops::Range,
};

use gpui_kit::{FocusHandle, ListAlignment, ListOffset, ListState, Pixels, Window, px};

/// How far past the pane's edges rows are drawn, so a scroll doesn't
/// show a gap before the next frame.
const OVERDRAW: f32 = 300.;

/// One row of a list: what to draw, and what the list keeps of it from
/// one frame to the next.
#[derive(Clone, Debug)]
pub(crate) struct Row<R> {
    /// What the row draws. It may say where its data is (a comment's
    /// index), which changes as rows come and go above it.
    pub(crate) row: R,
    mark: Mark,
}

/// What a list remembers of a row it showed.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Mark {
    /// Which thing the row is, wherever it is in the list: a comment by
    /// the host's id, a file by its path.
    id: u64,
    /// What its height follows from, as far as that's cheap to tell.
    stamp: u64,
    /// Whether its height can change with nothing in `stamp` to show for
    /// it, so it is measured again whenever it's near the screen.
    restless: bool,
    /// The input in the row that has, or would take, the keyboard.
    focus: Option<FocusHandle>,
}

/// A number that stands for `value`.
pub(crate) fn hash_of(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

impl<R> Row<R> {
    /// A row that draws `row` and is the thing `id` names.
    pub(crate) fn new(row: R, id: impl Hash) -> Self {
        Self {
            row,
            mark: Mark {
                id: hash_of(id),
                stamp: 0,
                restless: false,
                focus: None,
            },
        }
    }

    /// The row with what its height follows from: when `stamp` differs
    /// from the last frame's, the row is measured again.
    pub(crate) fn stamped(mut self, stamp: impl Hash) -> Self {
        self.mark.stamp = hash_of(stamp);
        self
    }

    /// The row, measured again whenever it's near the screen: for the
    /// few rows whose height follows from too much to stamp.
    pub(crate) fn restless(mut self) -> Self {
        self.mark.restless = true;
        self
    }

    /// The number that stands for which thing the row is.
    #[cfg(test)]
    pub(crate) fn id(&self) -> u64 {
        self.mark.id
    }

    /// The number that stands for what the row's height follows from.
    #[cfg(test)]
    pub(crate) fn stamp(&self) -> u64 {
        self.mark.stamp
    }

    /// The row with the input it holds. While that input has the
    /// keyboard the row is built even when scrolled out of view, so
    /// what's typed still reaches it.
    pub(crate) fn focusable(mut self, focus: Option<FocusHandle>) -> Self {
        self.mark.focus = focus;
        self
    }
}

/// Of `inputs`, the one with the keyboard, or else the first: the one
/// a row holding them all is kept for.
pub(crate) fn focused_of(
    inputs: impl IntoIterator<Item = FocusHandle>,
    window: &Window,
) -> Option<FocusHandle> {
    let mut first = None;
    for input in inputs {
        if input.is_focused(window) {
            return Some(input);
        }
        first.get_or_insert(input);
    }
    first
}

/// A [`ListState`] and what it was last told it lists: which thing (a
/// pull request's Files, say), and its rows.
pub(crate) struct Rows<K> {
    state: ListState,
    shown: RefCell<Option<(K, Vec<Mark>)>>,
    /// Whether something is drawn over the list, taking from its height.
    covered: Cell<bool>,
}

impl<K: PartialEq> Rows<K> {
    pub(crate) fn new() -> Self {
        Self {
            state: ListState::new(0, ListAlignment::Top, px(OVERDRAW)),
            shown: RefCell::new(None),
            covered: Cell::new(false),
        }
    }

    /// The state for `rows` of `key`. Another key starts from the top.
    /// The same key stays where it's scrolled to, whatever came, went or
    /// changed: the row at the top of the pane stays there while it's
    /// still listed. Rows that came or went, between those that are the
    /// same things at the start and at the end, are replaced; of the
    /// rest, those with another stamp are measured again and keep their
    /// place.
    pub(crate) fn show<R>(&self, key: K, rows: &[Row<R>]) -> ListState {
        self.show_rows(key, rows, None)
    }

    /// [`show`](Self::show), with whether something is drawn over the
    /// list and takes from its height: a line saying why something
    /// failed. Scrolled down to its last row, the list keeps that row's
    /// bottom at the pane's bottom as that line comes and goes, and as
    /// rows grow or shrink with none coming or going: the box just
    /// written in, and its buttons, stay in view.
    pub(crate) fn show_covered<R>(&self, key: K, rows: &[Row<R>], covered: bool) -> ListState {
        self.show_rows(key, rows, Some(covered))
    }

    fn show_rows<R>(&self, key: K, rows: &[Row<R>], covered: Option<bool>) -> ListState {
        // Where the list was, before anything changes how it measures.
        let at_end = covered.is_some() && self.at_end();
        let cover_changed = covered.is_some_and(|covered| self.covered.replace(covered) != covered);
        let mut shown = self.shown.borrow_mut();
        let marks = || rows.iter().map(|row| row.mark.clone()).collect::<Vec<_>>();
        match &mut *shown {
            Some((old_key, old)) if *old_key == key => {
                let new = marks();
                let changed = *old != new || new.iter().any(|mark| mark.restless);
                // Rows that come or go (comments read, Load More) are
                // shown from where the pane is, not skipped past.
                let same =
                    old.len() == new.len() && old.iter().zip(&new).all(|(a, b)| a.id == b.id);
                if changed {
                    self.update(old, &new);
                    *old = new;
                }
                if at_end && (cover_changed || (changed && same)) {
                    self.state.scroll_to_end();
                }
            }
            _ => {
                let new = marks();
                self.state.reset(0);
                self.state
                    .splice_focusable(0..0, new.iter().map(|mark| mark.focus.clone()));
                *shown = Some((key, new));
            }
        }
        self.state.clone()
    }

    /// Makes the list of `old` that of `new`, staying where it is.
    fn update(&self, old: &[Mark], new: &[Mark]) {
        let top = self.state.logical_scroll_top();
        let (start, old_end, count) = changed(old, new);
        if start < old_end || count > 0 {
            self.state.splice_focusable(
                start..old_end,
                new[start..start + count]
                    .iter()
                    .map(|mark| mark.focus.clone()),
            );
            // The list puts a pane that was within the replaced rows at
            // their start. Should the row it was on be among the new
            // ones, it stays on it instead.
            if (start..old_end).contains(&top.item_ix) {
                let id = old[top.item_ix].id;
                if let Some(at) = new[start..start + count]
                    .iter()
                    .position(|mark| mark.id == id)
                {
                    self.state.scroll_to(ListOffset {
                        item_ix: start + at,
                        offset_in_item: top.offset_in_item,
                    });
                }
            } else if start == 0 && top.item_ix == 0 && top.offset_in_item == Pixels::ZERO {
                // At the very top, rows that come first show: the list
                // would stay on the row that was first.
                if self.state.logical_scroll_top().item_ix != 0 {
                    self.state.scroll_to(ListOffset::default());
                }
            }
        }
        // The rows before and after are the same things, each where
        // `tail` says it was.
        let tail = old_end.abs_diff(start + count);
        let was = |at: usize| {
            if at < start {
                &old[at]
            } else if old_end > start + count {
                &old[at + tail]
            } else {
                &old[at - tail]
            }
        };
        let kept = (0..start).chain(start + count..new.len());
        let mut again: Option<Range<usize>> = None;
        for at in kept {
            let (old, new) = (was(at), &new[at]);
            if old.focus != new.focus {
                // Only replacing a row gives it another input.
                let top = self.state.logical_scroll_top();
                self.state.splice_focusable(at..at + 1, [new.focus.clone()]);
                if top.item_ix == at {
                    self.state.scroll_to(top);
                }
            } else if new.restless || old.stamp != new.stamp {
                match &mut again {
                    Some(range) if range.end == at => range.end += 1,
                    _ => {
                        if let Some(range) = again.replace(at..at + 1) {
                            self.state.remeasure_items(range);
                        }
                    }
                }
            }
        }
        if let Some(range) = again {
            self.state.remeasure_items(range);
        }
    }

    /// Scrolls just far enough that row `at` shows: to the top of the
    /// pane when it's above, or isn't near what's drawn.
    pub(crate) fn reveal(&self, at: usize) {
        let top = self.state.logical_scroll_top();
        if at < top.item_ix || (at == top.item_ix && top.offset_in_item > Pixels::ZERO) {
            self.state.scroll_to(ListOffset {
                item_ix: at,
                offset_in_item: Pixels::ZERO,
            });
        } else if at > top.item_ix {
            match self.state.bounds_for_item(at) {
                // Measured, so the rows from the top to it are too.
                Some(_) => self.state.scroll_to_reveal_item(at),
                None => self.state.scroll_to(ListOffset {
                    item_ix: at,
                    offset_in_item: Pixels::ZERO,
                }),
            }
        }
    }

    /// Whether the list, scrolled down from its top, was last drawn with
    /// its last row's bottom at the pane's bottom.
    fn at_end(&self) -> bool {
        let top = self.state.logical_scroll_top();
        if top.item_ix == 0 && top.offset_in_item == Pixels::ZERO {
            return false;
        }
        let Some(last) = self.state.item_count().checked_sub(1) else {
            return false;
        };
        self.state
            .bounds_for_item(last)
            .is_some_and(|row| row.bottom() <= self.state.viewport_bounds().bottom() + px(1.))
    }

    /// The first row on screen, counted from 0.
    pub(crate) fn top(&self) -> usize {
        self.state.logical_scroll_top().item_ix
    }

    /// How far the first row on screen is scrolled past the pane's top.
    #[cfg(test)]
    pub(crate) fn top_offset(&self) -> f32 {
        self.state.logical_scroll_top().offset_in_item.into()
    }

    /// Where the top of row `at` was when the list was last laid out,
    /// in the window: `None` for a row that wasn't.
    pub(crate) fn row_top(&self, at: usize) -> Option<Pixels> {
        self.state.bounds_for_item(at).map(|row| row.top())
    }

    /// Scrolls to `offset` into row `row`.
    pub(crate) fn scroll_to(&self, row: usize, offset: f32) {
        self.state.scroll_to(ListOffset {
            item_ix: row,
            offset_in_item: px(offset),
        });
    }

    /// Whether row `at` was wholly within the list when last drawn.
    #[cfg(test)]
    pub(crate) fn shows(&self, at: usize) -> bool {
        let within = self.state.viewport_bounds();
        self.state
            .bounds_for_item(at)
            .is_some_and(|row| row.top() >= within.top() && row.bottom() <= within.bottom())
    }

    /// How many rows the list was last given.
    pub(crate) fn len(&self) -> usize {
        self.shown
            .borrow()
            .as_ref()
            .map_or(0, |(_, rows)| rows.len())
    }

    /// Whether row `at` is kept built for the input `focus`.
    #[cfg(test)]
    pub(crate) fn holds_focus(&self, at: usize, focus: &FocusHandle) -> bool {
        self.shown
            .borrow()
            .as_ref()
            .and_then(|(_, rows)| rows.get(at))
            .is_some_and(|mark| mark.focus.as_ref() == Some(focus))
    }
}

/// What to replace in `old` to make `new`, as far as which things they
/// list: where the change starts, where it ends in `old`, and how many
/// rows of `new` take its place.
fn changed(old: &[Mark], new: &[Mark]) -> (usize, usize, usize) {
    let start = old
        .iter()
        .zip(new)
        .take_while(|(a, b)| a.id == b.id)
        .count();
    let end = old[start..]
        .iter()
        .rev()
        .zip(new[start..].iter().rev())
        .take_while(|(a, b)| a.id == b.id)
        .count();
    (start, old.len() - end, new.len() - end - start)
}

#[cfg(test)]
mod tests {
    use super::{Mark, Row, Rows, changed};

    fn marks(ids: &[u64]) -> Vec<Mark> {
        ids.iter()
            .map(|&id| Mark {
                id,
                stamp: 0,
                restless: false,
                focus: None,
            })
            .collect()
    }

    fn rows(ids: &[u64]) -> Vec<Row<()>> {
        ids.iter().map(|id| Row::new((), id)).collect()
    }

    #[test]
    fn finds_the_rows_that_changed() {
        let changed = |old: &[u64], new: &[u64]| changed(&marks(old), &marks(new));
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

    /// Where `list` is scrolled to: its top row, and how far into it.
    fn at(list: &Rows<u8>) -> (usize, f32) {
        (list.top(), list.top_offset())
    }

    fn scroll(list: &Rows<u8>, row: usize, offset: f32) {
        list.scroll_to(row, offset);
    }

    #[test]
    fn the_row_at_the_top_stays_there_as_rows_come_and_go() {
        let list = Rows::new();
        list.show(0, &rows(&[1, 2, 3, 4, 5, 6]));
        assert_eq!((at(&list), list.len()), ((0, 0.), 6));
        scroll(&list, 3, 12.);

        // The same rows again: nothing moves.
        list.show(0, &rows(&[1, 2, 3, 4, 5, 6]));
        assert_eq!(at(&list), (3, 12.));
        // A row goes above: the pane follows its row up.
        list.show(0, &rows(&[1, 3, 4, 5, 6]));
        assert_eq!(at(&list), (2, 12.));
        // Rows come above, and one at the end.
        list.show(0, &rows(&[1, 7, 8, 3, 4, 5, 6, 9]));
        assert_eq!(at(&list), (4, 12.));
        // Rows change on both sides of it at once: it is among those
        // replaced, and the pane stays on it.
        list.show(0, &rows(&[1, 8, 3, 4, 6, 9]));
        assert_eq!(at(&list), (3, 12.));
        // Its own row goes: the pane is at what took its place.
        list.show(0, &rows(&[1, 8, 3, 6, 9]));
        assert_eq!(at(&list), (3, 0.));
        // Another key starts from the top.
        list.show(1, &rows(&[1, 8, 3, 6, 9]));
        assert_eq!(at(&list), (0, 0.));
    }

    #[test]
    fn a_list_at_its_very_top_shows_rows_that_come_first() {
        let list = Rows::new();
        list.show(0, &rows(&[1, 2, 3]));
        // Scrolled, and back to the top.
        scroll(&list, 1, 5.);
        scroll(&list, 0, 0.);
        list.show(0, &rows(&[7, 1, 2, 3]));
        assert_eq!(at(&list), (0, 0.));
        // Not at the top, it stays on its row.
        scroll(&list, 0, 5.);
        list.show(0, &rows(&[8, 7, 1, 2, 3]));
        assert_eq!(at(&list), (1, 5.));
    }

    #[test]
    fn a_row_measured_again_keeps_the_pane_where_it_is() {
        let list = Rows::new();
        let stamped = |stamps: &[u64]| -> Vec<Row<()>> {
            stamps
                .iter()
                .enumerate()
                .map(|(id, stamp)| Row::new((), id).stamped(stamp))
                .collect()
        };
        list.show(0, &stamped(&[0, 0, 0, 0]));
        scroll(&list, 2, 7.);
        // Rows above, below and under the top of the pane change.
        list.show(0, &stamped(&[1, 0, 1, 1]));
        assert_eq!((at(&list), list.len()), ((2, 7.), 4));
        // So do rows that shift as one goes.
        let mut fewer = stamped(&[1, 0, 2, 2]);
        fewer.remove(1);
        list.show(0, &fewer);
        assert_eq!((at(&list), list.len()), ((1, 7.), 3));
    }
}

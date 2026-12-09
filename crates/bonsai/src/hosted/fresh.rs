//! Keeping an opened pull request or issue up to date. Its conversation,
//! files, line comments, commits and checks are read for the item as
//! the list last had it (when it was updated, and a pull request's head
//! commit) and for the list's last read: a newer item, a new push, Reload
//! or coming back to the window after a while reads them again. What was
//! shown stays until the new answer is in, so nothing flashes empty, and
//! the selection, scrolling and anything being written stay as they were.

use std::time::{Duration, Instant};

use gpui_kit::Context;

use super::{Availability, HostedView, Item};

/// How long after the list was read coming back to the window reads it
/// again, and with it the item shown.
pub(super) const REFRESH_AFTER: Duration = Duration::from_secs(60);

/// A part of an item's detail that is read from the host on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Part {
    Conversation,
    /// The changed files.
    Files,
    /// What the Files tab shows beside them: the line comments, the
    /// viewed files and your last review.
    Review,
    Commits,
    Checks,
}

/// What a part was read for: the item as the list had it, and the list's
/// read from the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    updated_at: String,
    head: Option<String>,
    freshness: u64,
}

impl HostedView {
    /// What `item`'s parts are read for now.
    pub(super) fn stamp(&self, item: &Item) -> Stamp {
        Stamp {
            updated_at: item.updated_at.clone(),
            head: item.pull.as_ref().and_then(|p| p.head_sha.clone()),
            freshness: self.freshness,
        }
    }

    /// Whether `part` of item `number` was read, or is being read, for
    /// `stamp`.
    pub(super) fn is_fresh(&self, number: u64, part: Part, stamp: &Stamp) -> bool {
        self.read_for.get(&(number, part)) == Some(stamp)
    }

    /// Records that `part` of item `number` is being read for `stamp`.
    pub(super) fn reading(&mut self, number: u64, part: Part, stamp: Stamp) {
        self.read_for.insert((number, part), stamp);
    }

    /// Has `part` of item `number` read again when it next shows, keeping
    /// what it shows meanwhile.
    pub(super) fn invalidate(&mut self, number: u64, part: Part) {
        self.read_for.remove(&(number, part));
    }

    /// The window came to the front: reads the list again, and with it the
    /// item shown, once the last read is a while old.
    pub fn window_activated(&mut self, cx: &mut Context<Self>) {
        self.window_activated_at(Instant::now(), cx);
    }

    /// [`Self::window_activated`] at `now`.
    pub fn window_activated_at(&mut self, now: Instant, cx: &mut Context<Self>) {
        if !self.started
            || self.loading
            || !matches!(self.availability, Availability::Ready(_))
            || self
                .listed_at
                .is_some_and(|at| now.saturating_duration_since(at) < REFRESH_AFTER)
        {
            return;
        }
        self.refresh(true, cx);
    }

    /// Reads the list's first page again in place: the rows shown stay
    /// until it is in. `quiet` keeps them, rather than an error, should it
    /// fail.
    pub(super) fn refresh(&mut self, quiet: bool, cx: &mut Context<Self>) {
        // What the host says about the shown pull request's merge may have
        // changed with the rest.
        if let Some(number) = self.selected {
            self.refresh_readiness(number, cx);
        }
        self.next = None;
        self.fetch_page(None, true, quiet, cx);
        self.search_host(false, cx);
    }

    /// The list's first page is in, or failed: the items' parts are read
    /// again as they're next shown.
    pub(super) fn listed(&mut self, at: Instant) {
        self.freshness += 1;
        self.listed_at = Some(at);
    }
}

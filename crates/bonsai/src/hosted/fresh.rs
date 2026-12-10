//! Keeping an opened pull request or issue up to date. Its conversation,
//! line comments, commits and checks are read for the item as the list
//! last had it (when it was updated, and a pull request's head commit)
//! and for the list's last read: a newer item, a new push, Reload or
//! coming back to the window after a while reads them again. A pull
//! request's files are read again only for a new push, another base
//! branch or Reload. What was shown stays until the new answer is in, so
//! nothing flashes empty, and the selection, scrolling and anything being
//! written stay as they were.

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use gpui_kit::{Context, SharedString, Task};

use super::{Availability, HostedView, Item};

use super::watch::{BEHIND_FOR, REFRESH_AFTER, Watch, epoch_now};

/// How often a part of an item would be read with all well: the first
/// read again after one failed waits twice this (40 s), and each further
/// failure doubles it, up to five minutes (see [`Watch::wait`]).
pub(super) const PART_RETRY: Duration = Duration::from_secs(20);

/// The reads of one part of the items (a conversation, where the reviews
/// stand) that failed, by the item's number: why, and when each is made
/// again by itself. As the list, the checks and the line comments do:
/// later after each failure (up to every five minutes, for as long as it
/// fails), not before a host that limits requests says to, and not at
/// all when asking again can't help (a sign-in refused, something that
/// isn't there). Nor once the window has been behind others for
/// [`BEHIND_FOR`]: a host that goes on refusing isn't asked every five
/// minutes for as long as Bonsai is left open. The read is made as the
/// window comes back.
#[derive(Default)]
pub(super) struct Retries {
    /// Why the part shown couldn't be read again: it stays, as last read.
    stale: HashMap<u64, SharedString>,
    watch: HashMap<u64, Watch>,
    /// Reads it again once the wait is over.
    task: HashMap<u64, Task<()>>,
    /// The wait is over, and the item wasn't showing or the window was
    /// long behind others: read as it next shows.
    due: HashSet<u64>,
    /// When the window went behind others, by the app's clock; `None`
    /// while it's in front.
    behind_since: Option<Instant>,
}

impl Retries {
    /// Why item `number`'s part wasn't updated, when its last read
    /// failed.
    pub(super) fn stale(&self, number: u64) -> Option<&str> {
        self.stale.get(&number).map(SharedString::as_ref)
    }

    /// Whether the wait after item `number`'s failed read is over and it
    /// hasn't been read since, at `now` by the app's clock; no longer,
    /// once asked. Not while the window has long been behind others:
    /// it stays due until the window comes back.
    pub(super) fn take_due(&mut self, number: u64, now: Instant) -> bool {
        !self.long_behind(now) && self.due.remove(&number)
    }

    /// Item `number`'s part was read: only its own waits end, another
    /// item's read again still waits for its own.
    pub(super) fn succeeded(&mut self, number: u64) {
        self.stale.remove(&number);
        self.watch.remove(&number);
        self.task.remove(&number);
        self.due.remove(&number);
    }

    /// Item `number`'s part failed to be read along with another part,
    /// for `why`: it stays as last read and says so, and is read again
    /// when that part is, with no wait of its own.
    pub(super) fn failed_with(&mut self, number: u64, why: SharedString) {
        self.stale.insert(number, why);
        self.task.remove(&number);
        self.due.remove(&number);
    }

    /// Another repository or account: nothing of the old one's is read
    /// again.
    pub(super) fn clear(&mut self) {
        *self = Self {
            behind_since: self.behind_since,
            ..Self::default()
        };
    }

    /// The window came to the front or went behind others, at `now` by
    /// the app's clock. Returns whether a read was held back while it
    /// was long behind, to make now for the item that shows.
    pub(super) fn set_in_front(&mut self, in_front: bool, now: Instant) -> bool {
        if in_front {
            self.behind_since.take().is_some() && !self.due.is_empty()
        } else {
            self.behind_since.get_or_insert(now);
            false
        }
    }

    /// Whether the window has been behind others for [`BEHIND_FOR`] at
    /// `now`: nothing is read again by itself then.
    fn long_behind(&self, now: Instant) -> bool {
        self.behind_since
            .is_some_and(|since| now.saturating_duration_since(since) >= BEHIND_FOR)
    }

    /// How many items wait to be read again: a timer each.
    #[cfg(test)]
    pub(super) fn waiting(&self) -> usize {
        self.task.len()
    }
}

impl HostedView {
    /// Reading a part of item `number` failed with `error`: keeps why,
    /// and when reading again may work (the network's trouble, the
    /// host's, or a rate limit) has `again` run once the wait is over.
    /// `again` runs if the item shows then; when it doesn't, or the
    /// window has long been behind others, the part is due as the item
    /// next shows (see [`Retries::take_due`]). Returns whether it will
    /// be read again.
    pub(super) fn part_failed(
        &mut self,
        retries: fn(&mut Self) -> &mut Retries,
        number: u64,
        error: &bonsai_providers::Error,
        again: fn(&mut Self, u64, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> bool {
        let now = cx.background_executor().now();
        let held = retries(self);
        held.stale.insert(number, error.to_string().into());
        held.due.remove(&number);
        let watch = held.watch.entry(number).or_default();
        if !watch.failed(error, PART_RETRY, epoch_now(), now) {
            held.task.remove(&number);
            return false;
        }
        let wait = watch.wait(PART_RETRY);
        let retry = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                // Not if it was read since.
                let now = cx.background_executor().now();
                let held = retries(this);
                if !held.stale.contains_key(&number) {
                    return;
                }
                // Long behind other windows: read as it comes back.
                let reads = !held.long_behind(now);
                if reads && this.shown && this.selected == Some(number) {
                    again(this, number, cx);
                } else {
                    retries(this).due.insert(number);
                }
                cx.notify();
            });
        });
        retries(self).task.insert(number, retry);
        true
    }
}

#[cfg(test)]
impl HostedView {
    /// How many conversations and reviews wait to be read again after a
    /// read that failed.
    pub fn part_retries_waiting(&self) -> usize {
        self.conversation_retries.waiting() + self.reviewer_retries.waiting()
    }
}

/// A part of an item's detail that is read from the host on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Part {
    Conversation,
    /// The changed files.
    Files,
    /// What the Files tab shows beside them: the viewed files and your
    /// last review.
    Review,
    /// The comments on the lines of its diff, which the conversation
    /// lists the threads of and Files shows in full.
    Threads,
    Commits,
    Checks,
}

/// What a part was read for: the item as the list had it, and the list's
/// read from the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    /// When the item was last updated; for a pull request's files, the
    /// branch it merges into (see [`HostedView::files_stamp`]).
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

    /// What `item`'s changed files are read for: its head commit and
    /// the branch it merges into, which between them say which files it
    /// changes, and Reload. Not when it was last updated, nor the list's
    /// last read: a comment, a label or coming back to the window used
    /// to read every file of a large pull request again (on Azure
    /// DevOps, two blobs a file), to show the same files. What shows
    /// beside the files (the line comments, the viewed files, your last
    /// review) is still read for [`Self::stamp`], on its own.
    ///
    /// A host that doesn't say the head commit leaves nothing to tell a
    /// push by: its files are read as they were, for [`Self::stamp`].
    pub(super) fn files_stamp(&self, item: &Item) -> Stamp {
        match item.pull.as_ref() {
            Some(pull) if pull.head_sha.is_some() => Stamp {
                updated_at: pull.base.clone(),
                head: pull.head_sha.clone(),
                freshness: self.reloads,
            },
            _ => self.stamp(item),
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

    /// Something done from here shows on item `number`'s timeline (it was
    /// closed, merged, labelled, assigned): its events are read again as
    /// it next draws, the ones shown staying until then. An item's
    /// events were read again only once the list said it had changed,
    /// which the list isn't asked after each thing done.
    pub(super) fn reread_events(&mut self, number: u64, cx: &mut Context<Self>) {
        // A new stamp: an answer to an ask before this one is left.
        *self.events_rereads.entry(number).or_default() += 1;
        cx.notify();
    }

    /// Item `number` was closed, reopened, merged, made a draft or ready,
    /// or reviewed from here: its events are read again, and for a pull
    /// request where its reviews stand and what its merge waits for.
    pub(super) fn changed_here(&mut self, number: u64, cx: &mut Context<Self>) {
        self.reread_events(number, cx);
        if self.item(number).is_some_and(|item| item.pull.is_some()) {
            self.fetch_reviewer_states(number, cx);
            self.refresh_readiness(number, cx);
        }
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
        // Files that couldn't be read aren't the head commit's yet: they
        // are tried again, as every part is after the list was read.
        for number in std::mem::take(&mut self.files_failed) {
            self.invalidate(number, Part::Files);
        }
    }
}

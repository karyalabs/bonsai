//! A pull request in its base branch's merge queue (on GitLab, on its
//! merge train): following it while it shows, so the merge box says where
//! it is now and, once the queue has merged it, that it merged; what the
//! box says of it; and what the merge button does before the host has
//! said whether the branch has a queue at all.

use std::time::Duration;

use bonsai_providers::{Error, ItemState, MergeQueue, MergeReadiness, QueueEntryState};
use gpui_kit::Context;

use super::{HostedEvent, HostedView, Item, merge_blockers::Readiness, watch::epoch_now};

/// How often a queued pull request is asked about. Each ask of GitHub is
/// a GraphQL query, a point of the hour's 5,000.
pub(super) const QUEUE_POLL: Duration = Duration::from_secs(30);

impl HostedView {
    /// Whether pull request `number` is in a merge queue, as last read.
    pub(super) fn queued(&self, number: u64) -> bool {
        self.merge_readiness(number)
            .and_then(|r| r.merge_queue.as_ref())
            .is_some_and(|q| q.queued)
    }

    /// Whether a failed ask about pull request `number`'s merge is made
    /// again by the queue's own reads.
    pub(super) fn queue_followed(&self, number: u64) -> bool {
        self.shown && self.selected == Some(number) && self.queued(number)
    }

    /// The host answered about pull request `number`'s merge, or failed
    /// to with `error`: while it is queued and shows it is asked again
    /// every little while, later after asks that fail (see
    /// [`super::watch::Watch`]).
    pub(super) fn follow_queue(
        &mut self,
        number: u64,
        error: Option<&Error>,
        cx: &mut Context<Self>,
    ) {
        if !self.queue_followed(number) {
            if self.queue_watched == Some(number) {
                self.queue_watched = None;
                self.queue_poll = None;
            }
            return;
        }
        if self.queue_watched != Some(number) {
            // Another pull request's failed asks don't hold this one up.
            self.queue_watch.succeeded();
        }
        let again = match error {
            None => {
                self.queue_watch.succeeded();
                true
            }
            Some(error) => self.queue_watch.failed(
                error,
                QUEUE_POLL,
                epoch_now(),
                cx.background_executor().now(),
            ),
        };
        self.queue_watched = Some(number);
        if again {
            let wait = self.queue_watch.wait(QUEUE_POLL);
            self.poll_queue(number, wait, cx);
        } else {
            // Asking again can't help: not until it is selected anew.
            self.queue_poll = None;
        }
    }

    fn poll_queue(&mut self, number: u64, after: Duration, cx: &mut Context<Self>) {
        self.queue_watched = Some(number);
        self.queue_poll = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(after).await;
            let _ = this.update(cx, |this, cx| {
                if this.queue_watched != Some(number) {
                    return;
                }
                if !this.queue_followed(number) || !this.queue_watch.due(after) {
                    this.queue_watched = None;
                    return;
                }
                this.fetch_readiness(number, cx);
            });
        }));
    }

    /// A queued pull request left unfollowed is asked about as it shows
    /// again: after another screen or tab, or a long while behind other
    /// windows.
    pub(super) fn resume_queue(&mut self, number: u64, cx: &mut Context<Self>) {
        if self.queue_watched == Some(number)
            || !self.queue_watch.reads()
            || !self.queue_followed(number)
        {
            return;
        }
        if let Some(left) = self.queue_watch.held(cx.background_executor().now()) {
            // An ask that failed said to wait: what's left of it.
            self.poll_queue(number, left, cx);
        } else {
            self.queue_watched = Some(number);
            self.queue_poll = None;
            self.fetch_readiness(number, cx);
        }
    }

    /// The view no longer shows: nothing is followed until it does.
    pub(super) fn unfollow_queue(&mut self) {
        self.queue_poll = None;
        self.queue_watched = None;
    }

    /// The host's answer about pull request `number`'s merge says it has
    /// merged or closed since it was listed, as a merge queue leaves it:
    /// it is read again, and shows as what it is now.
    pub(super) fn settled_elsewhere(
        &mut self,
        number: u64,
        readiness: &MergeReadiness,
        cx: &mut Context<Self>,
    ) {
        let open = self.item(number).is_some_and(|item| item.state.is_open());
        if !open || readiness.state.is_none_or(ItemState::is_open) {
            return;
        }
        let Ok((target, api, provider)) = self.session() else {
            return;
        };
        self.tasks.push(cx.spawn(async move |this, cx| {
            let pull = provider.pull_request(&api, &target.full_name, number).await;
            let _ = this.update(cx, |this, cx| {
                let pull = match pull {
                    Ok(pull) => {
                        this.settled_watch.succeeded();
                        pull
                    }
                    Err(error) => {
                        // Asked again later, which reads it again: later
                        // after each read that fails, and only where
                        // reading again can help.
                        let again = this.settled_watch.failed(
                            &error,
                            QUEUE_POLL,
                            epoch_now(),
                            cx.background_executor().now(),
                        );
                        if !again {
                            return;
                        }
                        let wait = this.settled_watch.wait(QUEUE_POLL);
                        this.readiness_refresh = Some(cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(wait).await;
                            let _ = this.update(cx, |this, cx| {
                                if this.shown && this.selected == Some(number) {
                                    this.fetch_readiness(number, cx);
                                }
                            });
                        }));
                        return;
                    }
                };
                let item = Item::from(pull);
                let state = item.state;
                let Some(listed) = this.item_mut(number) else {
                    return;
                };
                if !listed.state.is_open() || state.is_open() {
                    return;
                }
                *listed = item;
                if state == ItemState::Merged {
                    // As after merging it from here: the branch it came
                    // from can be cleaned up, and History has the merge
                    // once it's fetched.
                    this.after_merge(number, &Ok(()), cx);
                    this.model.update(cx, |model, cx| {
                        model.fetch_in_background(cx);
                    });
                }
                this.reread_events(number, cx);
                this.fetch_reviewer_states(number, cx);
                // The branch's badge lists open pull requests.
                cx.emit(HostedEvent::PullsChanged);
                cx.notify();
            });
        }));
    }

    /// Whether the merge button for open pull request `item` has to wait
    /// for the host to say how its base branch takes merges: on a host
    /// with merge queues a plain merge is refused on a queue's branch
    /// (GitHub), or jumps the train (GitLab), so it isn't offered until
    /// the host has said the branch has none. A base it has already
    /// answered about, for another pull request, isn't waited for.
    #[must_use]
    pub fn merge_waits_for_host(&self, item: &Item) -> bool {
        let Some(pull) = &item.pull else {
            return false;
        };
        if !item.state.is_open() || self.queue_bases.get(&pull.base) == Some(&false) {
            return false;
        }
        match self.readiness.get(&item.number) {
            Some(Readiness::Loaded(_)) => false,
            // Asked as it draws, when it will be asked at all.
            Some(Readiness::Loading) | None => {
                item.state == ItemState::Open
                    && self
                        .session()
                        .is_ok_and(|(_, _, provider)| provider.has_merge_queues())
            }
        }
    }

    /// The merge button's label while it waits for the host
    /// ([`Self::merge_waits_for_host`]): the queue's, when the host has
    /// said of another pull request that this base has one.
    #[must_use]
    pub fn waiting_merge_label(&self, item: &Item) -> Option<&'static str> {
        let base = &item.pull.as_ref()?.base;
        let train = self.is_train_host();
        (self.queue_bases.get(base) == Some(&true)).then_some(if train {
            "Add to Merge Train"
        } else {
            "Add to Merge Queue"
        })
    }

    /// Whether the host's merge queues are merge trains.
    fn is_train_host(&self) -> bool {
        matches!(&self.availability, super::Availability::Ready(target)
            if target.connected.account.kind == bonsai_providers::ProviderKind::GitLab)
    }

    /// Remembers whether pull request `number`'s base branch has a merge
    /// queue, as the host just said.
    pub(super) fn note_queue_base(&mut self, number: u64, readiness: &MergeReadiness) {
        if let Some(base) = self
            .item(number)
            .and_then(|item| item.pull.as_ref())
            .map(|pull| pull.base.clone())
        {
            self.queue_bases
                .insert(base, readiness.merge_queue.is_some());
        }
    }
}

/// What the inactive merge button says while the host hasn't said how the
/// base branch takes merges.
pub(super) const WAITING_TIP: &str = "Checking how this branch takes merges…";

/// Whether a queued pull request can still be taken out: not once the
/// queue is merging it.
#[must_use]
pub fn can_leave(queue: &MergeQueue) -> bool {
    queue.entry != Some(QueueEntryState::Locked)
}

/// Whether the queue will drop the pull request rather than merge it.
#[must_use]
pub fn failing(readiness: &MergeReadiness) -> bool {
    readiness
        .merge_queue
        .as_ref()
        .is_some_and(|q| q.queued && q.entry == Some(QueueEntryState::Unmergeable))
}

/// What the merge box says of a pull request in a queue: its place, what
/// the queue is doing with it, and how long the host reckons until it
/// merges, as far as the host says each.
pub(super) fn note(queue: &MergeQueue) -> String {
    let name = if queue.train { "train" } else { "queue" };
    if queue.entry == Some(QueueEntryState::Scheduled) {
        return if queue.train {
            "Boards the merge train once its checks pass".to_owned()
        } else {
            "Joins the merge queue once its checks pass".to_owned()
        };
    }
    let mut note = match queue.position {
        Some(position) => format!("In the merge {name}, #{position} in line"),
        None => format!("In the merge {name}"),
    };
    let doing = match queue.entry {
        Some(QueueEntryState::AwaitingChecks) => Some(", waiting for its checks"),
        Some(QueueEntryState::Mergeable) => Some(", ready to merge in its turn"),
        Some(QueueEntryState::Locked) => Some(", being merged now"),
        Some(QueueEntryState::Unmergeable) => {
            Some(", but it can't merge as it is: the queue will drop it.")
        }
        Some(QueueEntryState::Waiting | QueueEntryState::Scheduled) | None => None,
    };
    if let Some(doing) = doing {
        note.push_str(doing);
    }
    let estimate = queue
        .estimated_seconds
        .filter(|_| queue.entry != Some(QueueEntryState::Unmergeable));
    if let Some(seconds) = estimate {
        note.push_str(". ");
        note.push_str(&time_to_go(seconds));
    }
    note
}

/// "About 9 minutes to go.", from an estimate in seconds.
fn time_to_go(seconds: u64) -> String {
    let plural = |n: u64, unit: &str| {
        if n == 1 {
            format!("About 1 {unit} to go.")
        } else {
            format!("About {n} {unit}s to go.")
        }
    };
    match seconds {
        0..60 => "Under a minute to go.".to_owned(),
        // To the nearest minute, and from an hour and a half the nearest
        // hour.
        60..5400 => plural((seconds + 30) / 60, "minute"),
        _ => plural((seconds + 1800) / 3600, "hour"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_how_long_the_queue_reckons() {
        assert_eq!(time_to_go(0), "Under a minute to go.");
        assert_eq!(time_to_go(59), "Under a minute to go.");
        assert_eq!(time_to_go(60), "About 1 minute to go.");
        assert_eq!(time_to_go(89), "About 1 minute to go.");
        assert_eq!(time_to_go(90), "About 2 minutes to go.");
        assert_eq!(time_to_go(5399), "About 90 minutes to go.");
        assert_eq!(time_to_go(5400), "About 2 hours to go.");
        assert_eq!(time_to_go(3 * 3600), "About 3 hours to go.");
    }

    #[test]
    fn says_where_a_queued_pull_request_is_and_what_the_queue_does_with_it() {
        let mut queue = MergeQueue {
            queued: true,
            ..MergeQueue::default()
        };
        assert_eq!(note(&queue), "In the merge queue");
        queue.position = Some(2);
        queue.entry = Some(QueueEntryState::Waiting);
        assert_eq!(note(&queue), "In the merge queue, #2 in line");
        queue.estimated_seconds = Some(600);
        assert_eq!(
            note(&queue),
            "In the merge queue, #2 in line. About 10 minutes to go."
        );
        queue.entry = Some(QueueEntryState::Mergeable);
        assert_eq!(
            note(&queue),
            "In the merge queue, #2 in line, ready to merge in its turn. About 10 minutes to go."
        );
        // No estimate for one the queue will drop.
        queue.entry = Some(QueueEntryState::Unmergeable);
        assert_eq!(
            note(&queue),
            "In the merge queue, #2 in line, but it can't merge as it is: the queue will drop it."
        );
        assert!(can_leave(&queue));
        queue.entry = Some(QueueEntryState::Locked);
        assert!(!can_leave(&queue));
        // GitLab's is a train.
        let train = MergeQueue {
            queued: true,
            position: Some(1),
            train: true,
            ..MergeQueue::default()
        };
        assert_eq!(note(&train), "In the merge train, #1 in line");
        // Set to board once its checks pass: not on the train yet, and
        // it can still be taken off.
        let scheduled = MergeQueue {
            queued: true,
            entry: Some(QueueEntryState::Scheduled),
            train: true,
            ..MergeQueue::default()
        };
        assert_eq!(
            note(&scheduled),
            "Boards the merge train once its checks pass"
        );
        assert!(can_leave(&scheduled));
    }
}

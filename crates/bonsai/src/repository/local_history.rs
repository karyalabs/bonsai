//! Takes local history snapshots of uncommitted work in the background:
//! after the work tree has been quiet for a while, or every few minutes
//! while it keeps changing, never while an operation runs.

use std::{
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use bonsai_git::{ChangeKind, Snapshot};
use gpui_kit::{AppContext as _, Context, Task};

use super::RepositoryModel;

/// How long the work tree stays unchanged before a snapshot.
const QUIET: Duration = Duration::from_secs(30);

/// A snapshot comes at least this often while changes keep coming.
const LONGEST: Duration = Duration::from_mins(5);

/// Snapshots are at least this far apart.
const SHORTEST: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct HistoryState {
    /// Whether snapshots are taken at all: only for a watched repository.
    on: bool,
    /// The changed paths last seen.
    dirty: Vec<PathBuf>,
    /// When the changes not yet in a snapshot began.
    since: Option<Instant>,
    last: Option<Instant>,
    task: Option<Task<()>>,
    /// A snapshot is being written.
    taking: bool,
}

/// The paths a snapshot should look at: changed, conflicted and untracked,
/// leaving out submodules.
#[must_use]
pub fn changed_paths(snapshot: &Snapshot) -> Vec<PathBuf> {
    snapshot
        .changes
        .iter()
        .filter(|c| !c.submodule && !matches!(c.kind, ChangeKind::Ignored))
        .map(|c| c.path.clone())
        .collect()
}

impl HistoryState {
    /// Snapshots are taken only when `on`: for a watched repository.
    pub(super) fn new(on: bool) -> Self {
        Self {
            on,
            ..Self::default()
        }
    }
}

impl RepositoryModel {
    /// Notes a fresh snapshot's changes, and schedules a local history
    /// snapshot when they're new.
    pub(super) fn note_changes_for_history(&mut self, cx: &mut Context<Self>) {
        if !self.history.on {
            return;
        }
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let dirty = changed_paths(snapshot);
        if dirty == self.history.dirty {
            return;
        }
        let now = Instant::now();
        let empty = dirty.is_empty();
        self.history.dirty = dirty;
        if empty {
            self.history.since = None;
            self.history.task = None;
            return;
        }
        let since = *self.history.since.get_or_insert(now);
        // Quiet for a while, but no later than LONGEST after the first
        // change, and no sooner than SHORTEST after the last snapshot.
        let mut at = (now + QUIET).min(since + LONGEST);
        if let Some(last) = self.history.last {
            at = at.max(last + SHORTEST);
        }
        let wait = at.saturating_duration_since(now);
        self.history.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, Self::take_history_snapshot);
        }));
    }

    fn take_history_snapshot(&mut self, cx: &mut Context<Self>) {
        if self.history.taking {
            return;
        }
        // Not mid-operation: try again once it's done.
        if self.running.is_some() || !self.queue.is_empty() {
            self.history.task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                let _ = this.update(cx, Self::take_history_snapshot);
            }));
            return;
        }
        let changed = self.history.dirty.clone();
        if changed.is_empty() {
            return;
        }
        self.history.taking = true;
        let repository = self.repository.clone();
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
        let write = cx.background_spawn(async move {
            if !repository.local_history_enabled() {
                return;
            }
            // Best effort: a failed snapshot only means one fewer.
            let _ = repository.take_local_snapshot(&changed, seconds);
        });
        self.history.task = Some(cx.spawn(async move |this, cx| {
            write.await;
            let _ = this.update(cx, |this, _| {
                this.history.taking = false;
                this.history.last = Some(Instant::now());
                this.history.since = None;
            });
        }));
    }
}

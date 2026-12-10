//! Takes local history snapshots of uncommitted work in the background:
//! once the work tree has been quiet for a while after a change, or every
//! few minutes while changes keep coming, never while an operation runs.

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
const SHORTEST: Duration = Duration::from_mins(1);

/// How often the schedule is checked.
const TICK: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(super) struct HistoryState {
    /// Whether snapshots are taken at all: only for a watched repository.
    on: bool,
    /// The first and latest change not yet in a snapshot.
    first: Option<Instant>,
    latest: Option<Instant>,
    last: Option<Instant>,
    /// A snapshot is being written.
    taking: bool,
    ticker: Option<Task<()>>,
}

impl HistoryState {
    /// Snapshots are taken only when `on`: for a watched repository.
    pub(super) fn new(on: bool) -> Self {
        Self {
            on,
            ..Self::default()
        }
    }

    /// Whether a snapshot is due at `now`.
    fn due(&self, now: Instant) -> bool {
        let (Some(first), Some(latest)) = (self.first, self.latest) else {
            return false;
        };
        let settled = now.duration_since(latest) >= QUIET || now.duration_since(first) >= LONGEST;
        let spaced = self
            .last
            .is_none_or(|last| now.duration_since(last) >= SHORTEST);
        settled && spaced && !self.taking
    }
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

impl RepositoryModel {
    /// Notes that files may have changed, as the watcher saw: the next
    /// snapshot is due once they settle. Starts the schedule's ticker.
    pub(super) fn note_work_tree_touched(&mut self, cx: &mut Context<Self>) {
        if !self.history.on {
            return;
        }
        let now = Instant::now();
        self.history.first.get_or_insert(now);
        self.history.latest = Some(now);
        if self.history.ticker.is_none() {
            self.history.ticker = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(TICK).await;
                    let Ok(()) = this.update(cx, Self::tick_history) else {
                        break;
                    };
                }
            }));
        }
    }

    fn tick_history(&mut self, cx: &mut Context<Self>) {
        // Not mid-operation; the next tick tries again.
        if !self.history.due(Instant::now()) || self.running.is_some() || !self.queue.is_empty() {
            return;
        }
        let changed = self.snapshot.as_ref().map_or_default(changed_paths);
        self.history.first = None;
        self.history.latest = None;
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
            if let Err(error) = repository.take_local_snapshot(&changed, seconds) {
                // Best effort: one fewer snapshot.
                eprintln!("local history snapshot failed: {error}");
            }
        });
        cx.spawn(async move |this, cx| {
            write.await;
            let _ = this.update(cx, |this, _| {
                this.history.taking = false;
                this.history.last = Some(Instant::now());
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_changes_to_settle_but_not_forever() {
        let start = Instant::now();
        let mut state = HistoryState::new(true);
        assert!(!state.due(start), "nothing changed");
        state.first = Some(start);
        state.latest = Some(start);
        assert!(!state.due(start + Duration::from_secs(10)));
        assert!(state.due(start + QUIET));
        // Still changing every few seconds: due after LONGEST anyway.
        state.latest = Some(start + Duration::from_secs(299));
        assert!(!state.due(start + Duration::from_secs(299)));
        assert!(state.due(start + LONGEST));
        // Spaced from the last one.
        state.last = Some(start + Duration::from_secs(295));
        assert!(!state.due(start + LONGEST));
        state.taking = true;
        assert!(!state.due(start + LONGEST * 2));
    }
}

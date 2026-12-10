//! Takes local history snapshots of uncommitted work in the background:
//! once the work tree has been quiet for a while after a change, or every
//! few minutes while changes keep coming, never while an operation runs.

use std::{
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use bonsai_git::{ChangeKind, Snapshot};
use gpui_kit::{AppContext as _, Context};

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
    /// The schedule is being checked; it stops while nothing changes.
    ticking: bool,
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
    /// Notes files the watcher saw change: an edit to a file with
    /// uncommitted changes makes a snapshot due. Build output and other
    /// ignored files don't, and a new change shows in status instead
    /// ([`Self::note_status_changed`]).
    pub(super) fn note_work_tree_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if !self.history.on || paths.is_empty() {
            return;
        }
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let root = self.repository.root();
        // Events can name the real path, such as /private/var for /var.
        let real = std::fs::canonicalize(root).ok();
        let changed = changed_paths(snapshot);
        let touched = paths.iter().any(|path| {
            path.strip_prefix(root)
                .ok()
                .or_else(|| {
                    real.as_deref()
                        .and_then(|real| path.strip_prefix(real).ok())
                })
                .is_some_and(|rel| changed.iter().any(|c| rel.starts_with(c)))
        });
        if touched {
            self.note_work_tree_touched(cx);
        }
    }

    /// Notes a status change between two snapshots, such as a newly
    /// changed file.
    pub(super) fn note_status_changed(&mut self, changed: bool, cx: &mut Context<Self>) {
        if changed {
            self.note_work_tree_touched(cx);
        }
    }

    /// The next snapshot is due once changes settle. Starts checking the
    /// schedule.
    fn note_work_tree_touched(&mut self, cx: &mut Context<Self>) {
        if !self.history.on {
            return;
        }
        let now = Instant::now();
        self.history.first.get_or_insert(now);
        self.history.latest = Some(now);
        if !self.history.ticking {
            self.history.ticking = true;
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(TICK).await;
                    // Gone with the model, or idle.
                    if !this.update(cx, Self::tick_history).unwrap_or(false) {
                        break;
                    }
                }
            })
            .detach();
        }
    }

    /// Takes a snapshot when one is due. Returns whether to keep
    /// checking.
    fn tick_history(&mut self, cx: &mut Context<Self>) -> bool {
        if self.history.first.is_none() && !self.history.taking {
            self.history.ticking = false;
            return false;
        }
        // Not mid-operation; the next tick tries again.
        if !self.history.due(Instant::now()) || self.running.is_some() || !self.queue.is_empty() {
            return true;
        }
        let changed = self.snapshot.as_ref().map_or_default(changed_paths);
        self.history.first = None;
        self.history.latest = None;
        if changed.is_empty() {
            return true;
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
        true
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

//! A system notification when CI finishes on a branch pushed from this Mac:
//! when its run goes from running to failed (on unless Settings turns it
//! off) or passed (off unless Settings turns it on).
//!
//! Bonsai's own pushes are recorded here ([`record_push`]) with the
//! branch's head as it was pushed and when; only those heads are watched, and only for
//! [`WATCH_FOR`] after the push. [`CiWatch`] turns each reading of a
//! head's CI into at most one notification per head and outcome, and none
//! for a run it first sees already finished, unless the run started after
//! the push (so a quick run isn't missed between two reads). Clicking one
//! opens the repository's CI Runs at that run, which opens its first
//! failed job's log.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};

use bonsai_git::{PushRequest, Repository};
use bonsai_providers::{CheckState, CiRun};
use gpui_kit::{App, AppContext as _, Context, Entity, Global, SystemNotification};

/// How long after a push its head's CI is watched.
pub const WATCH_FOR: Duration = Duration::from_hours(6);

/// A branch pushed from this Mac through Bonsai.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Push {
    /// The repository's root, as [`Repository::root`] gives it.
    pub root: PathBuf,
    pub branch: String,
    /// The commit pushed.
    pub sha: String,
    /// When, to stop watching after [`WATCH_FOR`].
    pub at: Instant,
    /// When, by the wall clock, to tell runs it started from older ones.
    pub wall: SystemTime,
}

/// The pushes of the last [`WATCH_FOR`], newest last.
#[derive(Debug, Default)]
pub struct PushLog {
    pushes: Vec<Push>,
}

impl PushLog {
    pub fn record(&mut self, push: Push) {
        let now = push.at;
        self.pushes
            .retain(|p| now.saturating_duration_since(p.at) < WATCH_FOR);
        self.pushes
            .retain(|p| !(p.root == push.root && p.branch == push.branch));
        self.pushes.push(push);
    }

    /// The latest push of `branch` in the repository at `root`, while it
    /// is still watched at `now`.
    #[must_use]
    pub fn latest(&self, root: &Path, branch: &str, now: Instant) -> Option<&Push> {
        self.pushes.iter().rev().find(|p| {
            p.root == root && p.branch == branch && now.saturating_duration_since(p.at) < WATCH_FOR
        })
    }
}

static PUSHES: Mutex<PushLog> = Mutex::new(PushLog { pushes: Vec::new() });

/// A branch about to be pushed, at the commit it is at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pushing {
    root: PathBuf,
    branch: String,
    sha: String,
}

/// The commit `request`'s branch is at in `repository`. Called on the
/// operation's thread right before the push, since a commit made while
/// the push runs moves the branch past what went to the remote.
#[must_use]
pub fn pushing(repository: &Repository, request: &PushRequest) -> Option<Pushing> {
    let git = repository.git();
    let output = git
        .run(
            &git.command([
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{}^{{commit}}", request.branch),
            ])
            .cwd(repository.root()),
        )
        .ok()?;
    let sha = output.stdout_lossy().trim().to_owned();
    (!sha.is_empty()).then(|| Pushing {
        root: repository.root().to_path_buf(),
        branch: request.branch.clone(),
        sha,
    })
}

/// Records that the push of `pushing` succeeded, to watch its CI.
pub fn record_push(pushing: Option<Pushing>) {
    let Some(pushing) = pushing else {
        return;
    };
    PUSHES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .record(Push {
            root: pushing.root,
            branch: pushing.branch,
            sha: pushing.sha,
            at: Instant::now(),
            wall: SystemTime::now(),
        });
}

/// The latest push of `branch` from the repository at `root` still
/// watched now.
#[must_use]
pub fn latest_push(root: &Path, branch: &str) -> Option<Push> {
    PUSHES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .latest(root, branch, Instant::now())
        .cloned()
}

/// How a head's CI ended, for a notification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Outcome {
    Failed,
    Passed,
}

/// Which outcomes the person wants to hear about (Settings).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wants {
    pub failed: bool,
    pub passed: bool,
}

/// One read of a head's CI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
    pub sha: String,
    pub state: CheckState,
    /// Whether the runs read started after the push, so a run already
    /// finished at its first read finished since.
    pub started_after_push: bool,
}

/// What the watch has seen of each head: its last state and the
/// notifications it already gave.
#[derive(Debug, Default)]
pub struct CiWatch {
    seen: HashMap<String, CheckState>,
    told: HashSet<(String, Outcome)>,
}

impl CiWatch {
    /// Takes in `reading` of the CI on a head, given the branch's latest
    /// `push` from this Mac. Returns the notification due, if any: once a
    /// head's CI went from running to failed or passed, once per head and
    /// outcome, only for the pushed head.
    pub fn observe(&mut self, push: &Push, reading: &Reading, wants: Wants) -> Option<Outcome> {
        if reading.sha != push.sha {
            return None;
        }
        let before = self.seen.insert(reading.sha.clone(), reading.state);
        let outcome = match reading.state {
            CheckState::Failure => Outcome::Failed,
            CheckState::Success => Outcome::Passed,
            _ => return None,
        };
        let was_running = match before {
            Some(state) => state == CheckState::Pending,
            None => reading.started_after_push,
        };
        let wanted = match outcome {
            Outcome::Failed => wants.failed,
            Outcome::Passed => wants.passed,
        };
        (was_running && wanted && self.told.insert((reading.sha.clone(), outcome)))
            .then_some(outcome)
    }

    /// Whether the CI on `sha` was last read finished, so it needn't be
    /// read every minute any more. A run started again shows at the next
    /// ordinary read.
    #[must_use]
    pub fn finished(&self, sha: &str) -> bool {
        matches!(
            self.seen.get(sha),
            Some(CheckState::Failure | CheckState::Success)
        )
    }
}

/// How the runs on `sha` are going, as one state: failed if any failed,
/// running if any is, passed if any passed. The run to open is the first
/// failed one, else the newest. `None` when there are none.
#[must_use]
pub fn runs_state<'a>(
    runs: &'a [CiRun],
    sha: &str,
    pushed: SystemTime,
) -> Option<(Reading, &'a CiRun)> {
    let mine: Vec<&CiRun> = runs.iter().filter(|run| run.sha == sha).collect();
    let newest = *mine.first()?;
    let any = |state| mine.iter().any(|run| run.state == state);
    let state = if any(CheckState::Failure) {
        CheckState::Failure
    } else if mine
        .iter()
        .any(|run| run.state == CheckState::Pending && !run.awaiting_approval)
    {
        CheckState::Pending
    } else if any(CheckState::Success) {
        CheckState::Success
    } else {
        CheckState::Skipped
    };
    let run = mine
        .iter()
        .find(|run| run.state == CheckState::Failure)
        .copied()
        .unwrap_or(newest);
    // A minute's grace for a clock a little ahead of the host's.
    let since = pushed.checked_sub(Duration::from_mins(1)).unwrap_or(pushed);
    let started_after_push = mine.iter().all(|run| {
        crate::hosted::parse_time(&run.created_at).is_some_and(|created| created >= since)
    });
    Some((
        Reading {
            sha: sha.to_owned(),
            state,
            started_after_push,
        },
        run,
    ))
}

/// Where a notification's click goes: a repository's CI Runs, at a run
/// when known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CiTarget {
    pub root: PathBuf,
    pub run: Option<u64>,
}

const TAG: &str = "bonsai.ci";

/// The system notification for `outcome` of `run` (when known) on
/// `branch` of `repository` (its name on the host).
#[must_use]
pub fn system_notification(
    outcome: Outcome,
    repository: &str,
    branch: &str,
    target: &CiTarget,
    run: Option<&CiRun>,
) -> SystemNotification {
    let verb = match outcome {
        Outcome::Failed => "CI failed",
        Outcome::Passed => "CI passed",
    };
    let body = match run {
        Some(run) if !run.title.is_empty() => format!("{branch} · {}: {}", run.name, run.title),
        Some(run) => format!("{branch} · {}", run.name),
        None => branch.to_owned(),
    };
    SystemNotification {
        tag: format!(
            "{TAG}\n{}\n{}",
            target.run.map_or_default(|run| run.to_string()),
            target.root.display()
        )
        .into(),
        title: format!("{verb} · {repository}").into(),
        body: body.into(),
        actions: Vec::new(),
    }
}

/// Where a CI notification's tag says to go.
#[must_use]
pub fn tagged_target(tag: &str) -> Option<CiTarget> {
    let mut parts = tag.splitn(3, '\n');
    (parts.next()? == TAG).then_some(())?;
    let run = parts.next()?;
    let root = parts.next().filter(|root| !root.is_empty())?;
    Some(CiTarget {
        root: PathBuf::from(root),
        run: run.parse().ok(),
    })
}

/// The click on a CI notification waiting for a window to show it.
#[derive(Default)]
pub struct CiOpens {
    pending: Option<CiTarget>,
}

impl CiOpens {
    pub fn request_open(&mut self, target: CiTarget, cx: &mut Context<Self>) {
        self.pending = Some(target);
        cx.notify();
    }

    pub fn take_pending_open(&mut self) -> Option<CiTarget> {
        self.pending.take()
    }
}

struct CiOpensHandle(Entity<CiOpens>);

impl Global for CiOpensHandle {}

/// Where CI notifications' clicks wait, made on first use.
pub fn opens(cx: &mut App) -> Entity<CiOpens> {
    if let Some(handle) = cx.try_global::<CiOpensHandle>() {
        return handle.0.clone();
    }
    let opens = cx.new(|_| CiOpens::default());
    cx.set_global(CiOpensHandle(opens.clone()));
    opens
}

/// Handles a system notification's click if it is a CI one; whether it
/// was.
pub fn respond(tag: &str, cx: &mut App) -> bool {
    let Some(target) = tagged_target(tag) else {
        return false;
    };
    cx.activate(true);
    let opens = opens(cx);
    opens.update(cx, |opens, cx| opens.request_open(target, cx));
    true
}

#[cfg(test)]
mod tests;

//! The pull requests that hold a commit (CONTEXT.md: Pull request), read
//! from the repository's host for the commit History shows, and kept per
//! commit so going back to one doesn't ask again.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use bonsai_providers::PullRequest;
use gpui_kit::{Context, Entity, SharedString, Task};

use crate::{
    hosted::{HostedEnv, read_session},
    repository::RepositoryModel,
};

/// How long the selection stays on a commit before its pull requests are
/// read, so moving through History with the arrow keys reads only the
/// commit it stops at.
pub const SETTLE: Duration = Duration::from_millis(300);

/// How long what was found stands before the commit is read again: an open
/// pull request may since have merged.
const STALE: Duration = Duration::from_secs(300);

/// What the host said about one commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Loading,
    Loaded(Vec<PullRequest>),
    Failed(SharedString),
}

pub struct CommitPulls {
    model: Entity<RepositoryModel>,
    hosted: Option<HostedEnv>,
    /// The hosted repository what was found is for.
    repository: Option<String>,
    /// By full SHA, with when it was asked.
    found: HashMap<String, (Found, Instant)>,
    /// The commit waiting for the selection to settle.
    pending: Option<(String, Task<()>)>,
    /// Reads under way, by full SHA.
    tasks: HashMap<String, Task<()>>,
}

impl CommitPulls {
    #[must_use]
    pub fn new(model: Entity<RepositoryModel>) -> Self {
        Self {
            model,
            hosted: None,
            repository: None,
            found: HashMap::new(),
            pending: None,
            tasks: HashMap::new(),
        }
    }

    /// Accounts and HTTP, from now on. What was found with the old ones
    /// is forgotten, since the account may have changed.
    pub fn set_hosted_env(&mut self, env: HostedEnv, cx: &mut Context<Self>) {
        self.hosted = Some(env);
        self.found.clear();
        self.tasks.clear();
        self.pending = None;
        cx.notify();
    }

    /// What was found for `sha`, if it was asked.
    #[must_use]
    pub fn get(&self, sha: &str) -> Option<&Found> {
        self.found.get(sha).map(|(found, _)| found)
    }

    /// The pull requests found for `sha`; none until they are read.
    #[must_use]
    pub fn pulls(&self, sha: &str) -> &[PullRequest] {
        match self.get(sha) {
            Some(Found::Loaded(pulls)) => pulls,
            _ => &[],
        }
    }

    /// Reads the pull requests that hold `sha` once the selection has
    /// stayed on it for [`SETTLE`], unless they were read lately. Asking
    /// for another commit first drops this one.
    pub fn request(&mut self, sha: &str, cx: &mut Context<Self>) {
        if self.hosted.is_none()
            || self.tasks.contains_key(sha)
            || self
                .pending
                .as_ref()
                .is_some_and(|(pending, _)| pending == sha)
        {
            return;
        }
        let fresh = self
            .found
            .get(sha)
            .is_some_and(|(_, at)| at.elapsed() < STALE);
        if fresh {
            self.pending = None;
            return;
        }
        let sha = sha.to_owned();
        let task = cx.spawn({
            let sha = sha.clone();
            async move |this, cx| {
                cx.background_executor().timer(SETTLE).await;
                let _ = this.update(cx, |this, cx| this.read(sha, cx));
            }
        });
        self.pending = Some((sha, task));
    }

    fn read(&mut self, sha: String, cx: &mut Context<Self>) {
        self.pending = None;
        let Some(env) = self.hosted.clone() else {
            return;
        };
        let Some((full_name, api, provider)) = read_session(self.model.read(cx).snapshot(), &env)
        else {
            return;
        };
        if !provider.can_find_commit_pulls() {
            return;
        }
        // Another repository, such as after the remote's address changed,
        // holds other pull requests.
        if self.repository.as_deref() != Some(full_name.as_str()) {
            self.found.clear();
            self.tasks.clear();
            self.repository = Some(full_name.clone());
        }
        // What was found before stays shown while it is read again.
        self.found
            .entry(sha.clone())
            .or_insert((Found::Loading, Instant::now()));
        let task = cx.spawn({
            let sha = sha.clone();
            async move |this, cx| {
                let result = provider.commit_pull_requests(&api, &full_name, &sha).await;
                let _ = this.update(cx, |this, cx| {
                    let found = match result {
                        Ok(pulls) => Found::Loaded(pulls),
                        Err(error) => Found::Failed(error.to_string().into()),
                    };
                    this.found.insert(sha.clone(), (found, Instant::now()));
                    this.tasks.remove(&sha);
                    cx.notify();
                });
            }
        });
        self.tasks.insert(sha, task);
        cx.notify();
    }
}

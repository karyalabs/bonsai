//! The open pull request for the current branch, and how its checks are
//! going, for the title bar. Read from the hosted remote's account when the
//! branch changes, after a push, pull or fetch, and at most once a minute
//! otherwise; every minute while the branch's head was pushed from Bonsai
//! in the last six hours and its CI hasn't finished, to say when it does
//! (see [`crate::ci_notify`]).

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use bonsai_git::Head;
use bonsai_providers::{CheckState, CiRun, ItemQuery, ItemState, Page, PullRequest, StateFilter};
use gpui_kit::{Context, Entity, Subscription, Task};

use crate::{
    ci_notify::{self, CiTarget, CiWatch, Reading, Wants},
    hosted::{HostedEnv, checks_summary, read_account, read_session},
    repository::{RepositoryEvent, RepositoryModel},
};

/// How long a result stands before it is read again.
const STALE: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchPullRequest {
    pub number: u64,
    pub title: String,
    pub web_url: String,
    /// How its checks are going and one line saying so; `None` without
    /// checks.
    pub checks: Option<(CheckState, String)>,
}

/// An open pull request from one of this repository's branches, for the
/// sidebar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullBadge {
    pub number: u64,
    pub title: String,
    pub draft: bool,
}

/// The first page of a repository's open pull requests, as an account
/// last read it.
struct OpenPulls {
    full_name: String,
    /// The account that read it, as [`read_account`] names it.
    account: String,
    read_at: Instant,
    page: Page<PullRequest>,
}

pub struct BranchPull {
    model: Entity<RepositoryModel>,
    /// Open pull requests by their head branch in this repository.
    badges: HashMap<String, PullBadge>,
    env: Option<HostedEnv>,
    /// The branch the result is for.
    branch: Option<String>,
    found: Option<BranchPullRequest>,
    read_at: Option<Instant>,
    /// The page the badges were last read from, until the next read
    /// starts: Pull Requests opens on it rather than ask for it again.
    open_pulls: Option<OpenPulls>,
    task: Option<Task<()>>,
    /// The CI seen on heads pushed from here, for notifications.
    ci: CiWatch,
    /// Reads again in a minute while a pushed head is watched.
    watch_task: Option<Task<()>>,
    _events: Subscription,
}

/// The open pull request from `branch` in `full_name`, not from a fork's
/// branch of the same name.
#[must_use]
pub fn pull_for_branch<'a>(
    pulls: &'a [PullRequest],
    branch: &str,
    full_name: &str,
) -> Option<&'a PullRequest> {
    pulls.iter().find(|pull| {
        pull.head == branch
            && pull
                .head_fork
                .as_deref()
                .is_none_or(|fork| fork.eq_ignore_ascii_case(full_name))
    })
}

impl BranchPull {
    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        let events = cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
            let force = matches!(
                event,
                RepositoryEvent::OperationFinished { name, error: None, .. }
                    if ["Push", "Pull", "Fetch", "Publish", "Force push"]
                        .iter()
                        .any(|verb| name.starts_with(verb))
            );
            this.refresh(force, cx);
        });
        Self {
            model,
            badges: HashMap::new(),
            env: None,
            branch: None,
            found: None,
            read_at: None,
            open_pulls: None,
            task: None,
            ci: CiWatch::default(),
            watch_task: None,
            _events: events,
        }
    }

    pub fn set_hosted_env(&mut self, env: HostedEnv, cx: &mut Context<Self>) {
        self.env = Some(env);
        self.read_at = None;
        self.refresh(true, cx);
    }

    /// The open pull request from `branch`, once read.
    #[must_use]
    pub fn badge(&self, branch: &str) -> Option<&PullBadge> {
        self.badges.get(branch)
    }

    /// The current branch's open pull request, once read.
    #[must_use]
    pub fn found(&self) -> Option<&BranchPullRequest> {
        self.found.as_ref()
    }

    /// The first page of `full_name`'s open pull requests as `account`
    /// read it for the badges, and when: only while it is the newest read
    /// (none has started since) and under a minute old.
    #[must_use]
    pub fn open_pulls(
        &self,
        full_name: &str,
        account: &str,
    ) -> Option<(&Page<PullRequest>, Instant)> {
        self.open_pulls
            .as_ref()
            .filter(|read| {
                read.full_name == full_name
                    && read.account == account
                    && read.read_at.elapsed() < STALE
            })
            .map(|read| (&read.page, read.read_at))
    }

    /// Reads the pull request again when the branch changed, when `force`
    /// is set, or when the last result is a minute old.
    pub fn refresh(&mut self, force: bool, cx: &mut Context<Self>) {
        let branch = match self.model.read(cx).snapshot().map(|s| &s.head) {
            Some(Head::Branch { name, .. }) => Some(name.clone()),
            _ => None,
        };
        if branch != self.branch {
            self.branch.clone_from(&branch);
            self.found = None;
            self.read_at = None;
            self.task = None;
            cx.notify();
        }
        let Some(branch) = branch else {
            return;
        };
        let fresh = self.read_at.is_some_and(|at| at.elapsed() < STALE);
        if !force && (fresh || self.task.is_some()) {
            return;
        }
        let Some(env) = self.env.clone() else {
            return;
        };
        let Some((full_name, api, provider)) = read_session(self.model.read(cx).snapshot(), &env)
        else {
            return;
        };
        self.read_at = Some(Instant::now());
        // A read is asked for because the page may have changed.
        self.open_pulls = None;
        let account = read_account(self.model.read(cx).snapshot(), &env);
        let root = self.model.read(cx).repository().root().to_path_buf();
        let push = ci_notify::latest_push(&root, &branch);
        let settings = crate::settings::get(cx);
        let wants = Wants {
            failed: settings.notify_ci_failed,
            passed: settings.notify_ci_passed,
        };
        let push = push.filter(|_| wants.failed || wants.passed);
        // Every minute only until the pushed head's CI finishes.
        let watching = push.as_ref().is_some_and(|p| !self.ci.finished(&p.sha));
        self.watch_task = watching.then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(STALE + Duration::from_secs(1))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.watch_task = None;
                    // Forced: a read still unanswered after a minute
                    // would otherwise end the watch.
                    this.refresh(true, cx);
                });
            })
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let query = ItemQuery {
                state: StateFilter::Open,
                cursor: None,
                search: None,
            };
            // How the pushed head's CI is going, from its runs.
            let mut ci: Option<(Reading, Option<CiRun>)> = None;
            if let Some(push) = &push
                && provider.can_list_runs()
                && let Ok(runs) = provider.ci_runs(&api, &full_name, Some(&branch)).await
            {
                ci = ci_notify::runs_state(&runs, &push.sha, push.wall)
                    .map(|(reading, run)| (reading, Some(run.clone())));
            }
            let Ok(page) = provider.pull_requests(&api, &full_name, &query).await else {
                let _ = this.update(cx, |this, cx| {
                    this.task = None;
                    this.tell_ci(push.as_ref(), ci, &full_name, wants, cx);
                });
                return;
            };
            let read_at = Instant::now();
            let badges: HashMap<String, PullBadge> = page
                .items
                .iter()
                .filter(|pull| pull.head_fork.is_none())
                .map(|pull| {
                    (
                        pull.head.clone(),
                        PullBadge {
                            number: pull.number,
                            title: pull.title.clone(),
                            draft: pull.state == ItemState::Draft,
                        },
                    )
                })
                .collect();
            let found = match pull_for_branch(&page.items, &branch, &full_name) {
                Some(pull) => {
                    let checks = match &pull.head_sha {
                        Some(sha) => provider
                            .pull_checks(&api, &full_name, pull.number, sha)
                            .await
                            .ok()
                            .filter(|checks| !checks.is_empty())
                            .map(|checks| checks_summary(&checks)),
                        None => None,
                    };
                    // A host whose runs can't be listed says through the
                    // pull request's checks.
                    if let (Some(push), Some((state, _))) = (&push, &checks)
                        && ci.is_none()
                        && !provider.can_list_runs()
                        && pull.head_sha.as_deref() == Some(push.sha.as_str())
                    {
                        ci = Some((
                            Reading {
                                sha: push.sha.clone(),
                                state: *state,
                                started_after_push: false,
                            },
                            None,
                        ));
                    }
                    Some(BranchPullRequest {
                        number: pull.number,
                        title: pull.title.clone(),
                        web_url: pull.web_url.clone(),
                        checks,
                    })
                }
                None => None,
            };
            let _ = this.update(cx, |this, cx| {
                this.task = None;
                this.tell_ci(push.as_ref(), ci, &full_name, wants, cx);
                this.badges = badges;
                this.open_pulls = account.map(|account| OpenPulls {
                    full_name,
                    account,
                    read_at,
                    page,
                });
                cx.notify();
                if this.branch.as_deref() == Some(branch.as_str()) {
                    this.found = found;
                    cx.notify();
                }
            });
        }));
    }
}

impl BranchPull {
    /// Shows a system notification when `ci`, the pushed head's CI as
    /// just read, finished since it was last read.
    fn tell_ci(
        &mut self,
        push: Option<&ci_notify::Push>,
        ci: Option<(Reading, Option<CiRun>)>,
        full_name: &str,
        wants: Wants,
        cx: &mut Context<Self>,
    ) {
        let (Some(push), Some((reading, run))) = (push, ci) else {
            return;
        };
        let Some(outcome) = self.ci.observe(push, &reading, wants) else {
            return;
        };
        let target = CiTarget {
            root: push.root.clone(),
            run: run.as_ref().map(|run| run.id),
        };
        cx.show_system_notification(ci_notify::system_notification(
            outcome,
            full_name,
            &push.branch,
            &target,
            run.as_ref(),
        ));
    }
}

#[cfg(test)]
mod tests {
    use bonsai_providers::{ItemState, Person};

    use super::*;

    fn pull(number: u64, head: &str, fork: Option<&str>) -> PullRequest {
        PullRequest {
            number,
            title: format!("Pull {number}"),
            body: String::new(),
            author: Person {
                username: "ada".into(),
                display_name: None,
                avatar_url: None,
            },
            state: ItemState::Open,
            head: head.into(),
            head_fork: fork.map(Into::into),
            head_sha: None,
            base: "main".into(),
            auto_merge: false,
            labels: Vec::new(),
            reviewers: Vec::new(),
            assignees: Vec::new(),
            milestone: None,
            comments: None,
            created_at: String::new(),
            updated_at: String::new(),
            web_url: String::new(),
        }
    }

    #[test]
    fn finds_the_branchs_own_pull_request_not_a_forks() {
        let pulls = [
            pull(1, "feature", Some("grace/engine")),
            pull(2, "other", None),
            pull(3, "feature", Some("Ada/Engine")),
        ];
        assert_eq!(
            pull_for_branch(&pulls, "feature", "ada/engine").map(|p| p.number),
            Some(3)
        );
        assert_eq!(
            pull_for_branch(&pulls, "other", "ada/engine").map(|p| p.number),
            Some(2)
        );
        assert!(pull_for_branch(&pulls, "main", "ada/engine").is_none());
    }
}

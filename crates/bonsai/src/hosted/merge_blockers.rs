//! Why a pull request can't be merged yet, from its host (CONTEXT.md:
//! Merge blocker): loading it, the box listing each blocker with what to
//! do about it, and the actions they offer that the merge box doesn't:
//! resolving conflicts locally and adding to a merge queue.

use bonsai_git::{CancelToken, MergeMode, Progress, Remote, Repository};
use bonsai_providers::{
    Bypass, CheckState, ForkHead, ItemState, MergeBlocker, MergeReadiness, ProviderKind,
};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement as _,
    ParentElement as _, SharedString, Styled as _, div, prelude::FluentBuilder as _, px,
};

use super::{
    Availability, Checks, HostedView, Item,
    checks::{CHECKS_POLL, RERUN_SETTLE},
    watch::{Watch, epoch_now},
};
use crate::{
    remote_browser::repository_key,
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        theme::UiTheme,
    },
};

/// What the host said about a pull request's merge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Readiness {
    Loading,
    /// `None` from a host Bonsai doesn't ask, or one that couldn't say.
    Loaded(Option<MergeReadiness>),
}

impl HostedView {
    /// What the host said stands between pull request `number` and its
    /// merge, once it has.
    #[must_use]
    pub fn merge_readiness(&self, number: u64) -> Option<&MergeReadiness> {
        match self.readiness.get(&number) {
            Some(Readiness::Loaded(Some(readiness))) => Some(readiness),
            _ => None,
        }
    }

    /// Asks the host about the selected open pull request's merge the first
    /// time it is shown.
    pub(super) fn load_readiness(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        if item.pull.is_none() || item.state != ItemState::Open {
            return;
        }
        let number = item.number;
        if self.readiness.contains_key(&number) {
            self.resume_queue(number, cx);
            return;
        }
        self.readiness.insert(number, Readiness::Loading);
        self.fetch_readiness(number, cx);
        self.load_branch_setting(number, cx);
    }

    /// Whether Check Out for fork pull request `number` has to wait for
    /// the host to say where the fork is, asking it if nobody has yet:
    /// what is checked out mustn't depend on whether that was in already.
    /// It goes on by itself once the host has answered.
    pub(super) fn waits_for_fork(
        &mut self,
        number: u64,
        worktree: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.readiness.contains_key(&number) {
            self.load_readiness(cx);
        }
        if let std::collections::hash_map::Entry::Vacant(entry) = self.readiness.entry(number) {
            // Not open, so not asked about when it was shown.
            entry.insert(Readiness::Loading);
            self.fetch_readiness(number, cx);
        }
        if matches!(self.readiness.get(&number), Some(Readiness::Loaded(_))) {
            return false;
        }
        self.check_out_waiting = Some((number, worktree));
        true
    }

    /// Goes on with a Check Out that waited for pull request `number`'s
    /// fork, while it is still the one selected.
    fn resume_check_out(&mut self, number: u64, cx: &mut Context<Self>) {
        let Some((waiting, worktree)) = self.check_out_waiting else {
            return;
        };
        if waiting != number {
            return;
        }
        self.check_out_waiting = None;
        if self.selected != Some(number) {
            return;
        }
        if worktree {
            self.check_out_in_worktree(cx);
        } else {
            self.check_out(cx);
        }
    }

    /// Asks again, keeping what was said until the answer comes.
    pub(super) fn fetch_readiness(&mut self, number: u64, cx: &mut Context<Self>) {
        self.ask_readiness(number, CHECKING_RETRIES, cx);
    }

    /// Asks again about pull request `number`'s merge a moment after
    /// something may have changed it: a review, a resolved conversation,
    /// an edit or a refresh. Only once it has been asked about, while it
    /// is still the one shown; a burst of changes asks once.
    pub(super) fn refresh_readiness(&mut self, number: u64, cx: &mut Context<Self>) {
        // A late answer about another pull request mustn't cancel the shown
        // one's pending ask.
        if self.selected != Some(number) || !self.readiness.contains_key(&number) {
            return;
        }
        self.readiness_refresh = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REFRESH_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| {
                if this.selected == Some(number) && this.readiness.contains_key(&number) {
                    this.fetch_readiness(number, cx);
                }
            });
        }));
    }

    /// Asks the host, and again after a moment, up to `retries` times,
    /// while it is still working out whether the pull request can merge:
    /// GitHub starts working that out when first asked.
    fn ask_readiness(&mut self, number: u64, retries: u8, cx: &mut Context<Self>) {
        let Ok((target, api, provider)) = self.session() else {
            self.readiness.insert(number, Readiness::Loaded(None));
            return;
        };
        self.readiness_asked = Some((number, cx.background_executor().now()));
        let gitea = target.connected.account.kind == ProviderKind::Gitea;
        // Where its fork is, on a host where the fork's name says.
        let named_fork = self
            .item(number)
            .and_then(|item| item.pull.as_ref())
            .and_then(super::PullInfo::known_fork)
            .and_then(|fork| provider.fork_named(fork));
        self.tasks.push(cx.spawn(async move |this, cx| {
            // A host that can't say leaves the merge box as it was.
            let (mut result, error) = match provider
                .merge_readiness(&api, &target.full_name, number)
                .await
            {
                Ok(result) => (result, None),
                Err(error) => (None, Some(error)),
            };
            if let (Some(fork), None) = (named_fork, &error)
                && result.as_ref().is_none_or(|r| r.fork.is_none())
            {
                result.get_or_insert_default().fork = Some(fork);
            }
            let checking = this
                .update(cx, |this, cx| {
                    let again = if let Some(error) = &error {
                        this.readiness_failed(number, error, cx)
                    } else {
                        if this.readiness_retried == Some(number) {
                            this.readiness_retried = None;
                        }
                        false
                    };
                    // What the host said before stays when asking again
                    // failed and may work later: a pull request in a
                    // queue goes on showing as queued, not with a plain
                    // merge button.
                    if again
                        && matches!(
                            this.readiness.get(&number),
                            Some(Readiness::Loaded(Some(_)))
                        )
                    {
                        this.follow_queue(number, error.as_ref(), cx);
                        this.resume_check_out(number, cx);
                        return false;
                    }
                    if let Some(readiness) = &mut result
                        && gitea
                    {
                        let conflicts_here = (this.selected == Some(number))
                            .then(|| this.merge_preview().map(|p| !p.conflicts.is_empty()))
                            .flatten();
                        let taken = matches!(
                            this.readiness.get(&number),
                            Some(Readiness::Loaded(Some(was)))
                                if was.blockers.contains(&MergeBlocker::Conflicts)
                        );
                        settle_gitea(readiness, conflicts_here, taken || retries == 0);
                    }
                    let checking = result
                        .as_ref()
                        .is_some_and(|r| r.blockers.contains(&MergeBlocker::Checking));
                    if let Some(readiness) = &result {
                        this.note_queue_base(number, readiness);
                        this.settled_elsewhere(number, readiness, cx);
                    }
                    this.readiness.insert(number, Readiness::Loaded(result));
                    // A head that is only in a fork is fetched now
                    // that the host has said where the fork is.
                    this.readiness_loaded(number, cx);
                    this.follow_queue(number, error.as_ref(), cx);
                    cx.notify();
                    this.resume_check_out(number, cx);
                    this.merge_once_ready(number, cx);
                    checking
                })
                .unwrap_or(false);
            if checking && retries > 0 {
                cx.background_executor().timer(RERUN_SETTLE).await;
                let _ = this.update(cx, |this, cx| {
                    // Only while it is still the one shown, and nothing
                    // asked afresh in the meantime.
                    if this.selected == Some(number)
                        && matches!(this.readiness.get(&number), Some(Readiness::Loaded(_)))
                    {
                        this.ask_readiness(number, retries - 1, cx);
                    }
                });
            }
        }));
    }

    /// Asking about pull request `number`'s merge failed with `error`.
    /// When asking again may work (the network's trouble, the host's, or a
    /// rate limit) it doesn't count as asked, so the next read of its
    /// checks asks again; when none will be read (they're all done, or
    /// it isn't watched), it's asked once more by itself, after the wait
    /// a failed read of the checks would have. Returns whether asking
    /// again may work.
    fn readiness_failed(
        &mut self,
        number: u64,
        error: &bonsai_providers::Error,
        cx: &mut Context<Self>,
    ) -> bool {
        let now = cx.background_executor().now();
        let mut watch = Watch::default();
        if !watch.failed(error, CHECKS_POLL, epoch_now(), now) {
            return false;
        }
        if self
            .readiness_asked
            .is_some_and(|(asked, _)| asked == number)
        {
            self.readiness_asked = None;
        }
        // A queued pull request is asked about again by the queue's reads.
        let polled = (self.checks_watched == Some(number) && self.checks_running(number))
            || self.queue_followed(number);
        if polled || self.readiness_retried == Some(number) {
            return true;
        }
        self.readiness_retried = Some(number);
        let wait = watch.wait(CHECKS_POLL);
        self.readiness_refresh = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                if this.selected == Some(number) && this.readiness.contains_key(&number) {
                    this.fetch_readiness(number, cx);
                }
            });
        }));
        true
    }

    /// Switches to the selected pull request's branch and merges its base
    /// into it, so its conflicts can be resolved here and pushed. Refuses
    /// with uncommitted changes, which the merge's conflicts would mix
    /// with. A branch in a fork comes from a remote for the fork, added
    /// when no remote has it yet.
    pub fn resolve_locally(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        let Some(head) = self.head_branch(&item, cx) else {
            return;
        };
        let (Some(pull), Availability::Ready(target)) = (item.pull, &self.availability) else {
            return;
        };
        let remote = target.remote.clone();
        let base = pull.base;
        self.model.update(cx, |model, cx| {
            model.run_network(
                format!("Switch to {} and merge {base} into it", head.local),
                move |repository, progress, cancel| {
                    merge_base_into_head(repository, &remote, &base, &head, progress, cancel)
                },
                cx,
            );
        });
    }

    /// Where Resolve Locally takes the pull request's branch from, or
    /// `None` when it can't: a fork the host didn't say where to find.
    pub(super) fn head_branch(&self, item: &Item, cx: &App) -> Option<HeadBranch> {
        let pull = item.pull.as_ref()?;
        let Availability::Ready(target) = &self.availability else {
            return None;
        };
        let snapshot = self.model.read(cx).snapshot()?;
        if pull.head_fork.is_none() {
            if !self.can_check_out(item) {
                return None;
            }
            return Some(HeadBranch {
                remote: target.remote.clone(),
                add_url: None,
                branch: pull.head.clone(),
                local: pull.head.clone(),
                exists: snapshot.branches.iter().any(|b| b.name == pull.head),
            });
        }
        let fork = self.merge_readiness(item.number)?.fork.as_ref()?;
        // The fork is reached the way this repository's remote is pushed
        // to, since its branches are pushed.
        let origin = snapshot
            .remotes
            .iter()
            .find(|r| r.name == target.remote)
            .and_then(bonsai_git::Remote::push_destination);
        let ssh = origin.is_some_and(is_ssh_url);
        let branches: Vec<(String, Option<String>)> = snapshot
            .branches
            .iter()
            .map(|b| (b.name.clone(), b.upstream.as_ref().map(|u| u.name.clone())))
            .collect();
        let head = fork_branch(
            fork,
            &pull.head,
            item.number,
            ssh,
            &snapshot.remotes,
            &branches,
        );
        // The URL is the host's word, and adding a remote hands it to Git:
        // nothing but HTTPS and SSH, or plain HTTP when that is how this
        // repository's own remote is reached.
        let plain_http = origin.is_some_and(|url| url.starts_with("http://"));
        head.add_url
            .as_deref()
            .is_none_or(|url| is_fetchable_url(url, plain_http))
            .then_some(head)
    }

    /// The local branches the selected fork pull request may be checked
    /// out as: `pr-<number>`, the owner's name with the branch's, and a
    /// branch here that follows the fork's whatever it is called.
    pub(super) fn fork_branch_names(&self, item: &Item, cx: &App) -> Vec<String> {
        let mut names = vec![format!("pr-{}", item.number)];
        if let (Some(pull), Some(fork)) = (
            &item.pull,
            self.merge_readiness(item.number)
                .and_then(|r| r.fork.as_ref()),
        ) {
            names.push(format!("{}-{}", remote_name(&fork.owner), pull.head));
        }
        if let Some(head) = self.head_branch(item, cx)
            && !names.contains(&head.local)
        {
            names.push(head.local);
        }
        names
    }

    /// What a pull request from a fork says under its branches: whose
    /// fork it is, and whether people who can merge it may push to its
    /// branch, once the host has said. `None` for a branch of the
    /// repository itself.
    #[must_use]
    pub fn fork_push_note(&self, item: &Item) -> Option<String> {
        item.pull.as_ref()?.head_fork.as_ref()?;
        let fork = self.merge_readiness(item.number)?.fork.as_ref()?;
        if self.forks_are_named() {
            return Some(format!("From the fork {}.", fork.owner));
        }
        let mine = self
            .me()
            .is_some_and(|me| me.eq_ignore_ascii_case(&fork.owner));
        Some(fork_push_note(fork, mine))
    }

    /// Whether a fork on this host is a repository with a name of its
    /// own (Azure DevOps), where [`ForkHead::owner`] is that name and not
    /// a person's or a group's.
    fn forks_are_named(&self) -> bool {
        matches!(&self.availability, Availability::Ready(target)
            if target.connected.account.kind == ProviderKind::AzureDevOps)
    }

    /// The merge box's queue button and note for pull request `number`:
    /// what the button does, and where the pull request is in the queue
    /// while it is in it. `None` when its base branch has no merge queue.
    #[must_use]
    pub fn queue_state(&self, number: u64) -> Option<(String, Option<String>)> {
        let readiness = self.merge_readiness(number)?;
        let busy = self.merging == Some(number);
        Some((queue_label(readiness, busy)?, queue_note(readiness)))
    }

    /// Adds the selected pull request to its base branch's merge queue.
    pub fn enqueue(&mut self, cx: &mut Context<Self>) {
        self.set_queued(true, cx);
    }

    /// Takes the selected pull request out of its base branch's merge
    /// queue.
    pub fn dequeue(&mut self, cx: &mut Context<Self>) {
        self.set_queued(false, cx);
    }

    /// Adds the selected pull request to its base branch's merge queue or
    /// takes it out, then reads from the host where that left it.
    fn set_queued(&mut self, queued: bool, cx: &mut Context<Self>) {
        let Some(number) = self.selected else {
            return;
        };
        if self.merging.is_some() {
            return;
        }
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((number, error));
                cx.notify();
                return;
            }
        };
        let expected_head = self
            .selected()
            .and_then(|item| item.pull.as_ref())
            .and_then(|pull| pull.head_sha.clone());
        self.merging = Some(number);
        self.action_error = None;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = if queued {
                provider
                    .enqueue_pull_request(&api, &target.full_name, number, expected_head.as_deref())
                    .await
            } else {
                provider
                    .dequeue_pull_request(&api, &target.full_name, number)
                    .await
            };
            if result.is_ok() {
                cx.background_executor().timer(RERUN_SETTLE).await;
            }
            let _ = this.update(cx, |this, cx| {
                this.merging = None;
                match result {
                    Ok(()) => {
                        this.fetch_readiness(number, cx);
                        // Joining or leaving can set or clear its
                        // auto-merge, as boarding a merge train once its
                        // pipeline passes does: the pull request is read
                        // again for it.
                        this.reread_pull(number, false, cx);
                    }
                    Err(error) => {
                        // A refusal often means the queue isn't as it was
                        // when the button was pressed (someone else took
                        // the pull request out, or it merged): the host
                        // is asked where it stands now.
                        if matches!(error, bonsai_providers::Error::HeadMoved) {
                            this.refresh_pull(number, cx);
                        } else {
                            this.fetch_readiness(number, cx);
                        }
                        this.action_error = Some((number, error.to_string().into()));
                    }
                }
                cx.notify();
            });
        }));
    }
}

/// How many more times a host still checking is asked, a few seconds
/// apart.
const CHECKING_RETRIES: u8 = 5;

/// How long after something here may have changed a pull request's merge
/// its host is asked again, so a burst of changes asks once.
const REFRESH_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(1500);

/// Gitea says "not mergeable" both while it checks, as it does after each
/// push, and on a conflict, which its readiness reports as still checking.
/// Its word is taken for a conflict once merging here meets conflicts too,
/// or once it has kept saying so (`sure`): after every re-ask, or when it
/// was already taken for one.
pub(super) fn settle_gitea(
    readiness: &mut MergeReadiness,
    conflicts_here: Option<bool>,
    sure: bool,
) {
    if !(sure || conflicts_here == Some(true)) {
        return;
    }
    for blocker in &mut readiness.blockers {
        if *blocker == MergeBlocker::Checking {
            *blocker = MergeBlocker::Conflicts;
        }
    }
}

/// Where Resolve Locally takes a pull request's branch from, and the
/// local branch it is resolved on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HeadBranch {
    /// The remote it is fetched from and pushed back to.
    remote: String,
    /// The URL to add `remote` with, when no remote has the fork yet.
    add_url: Option<String>,
    /// Its name on `remote`.
    branch: String,
    /// The local branch for it.
    local: String,
    /// Whether `local` is here already.
    exists: bool,
}

/// A name for a remote or branch from a fork's owner: a GitLab group's
/// path has slashes.
fn remote_name(owner: &str) -> String {
    let name: String = owner
        .chars()
        .map(|c| {
            if c == '/' || c.is_whitespace() {
                '-'
            } else {
                c
            }
        })
        .collect();
    if bonsai_git::is_valid_ref_name(&name) {
        name
    } else {
        "fork".to_owned()
    }
}

/// What a remote URL is compared by: its host and path, whether it is
/// HTTPS or SSH, or for a path on disk the path itself.
fn url_key(url: &str) -> String {
    repository_key(url).unwrap_or_else(|| {
        let url = url.trim().trim_end_matches('/');
        url.strip_suffix(".git").unwrap_or(url).to_owned()
    })
}

/// Whether a URL the host gave for a fork may become a remote: HTTPS, SSH
/// (`ssh://` or `user@host:path`), or with `plain_http` HTTP. Anything
/// else is refused: `ext::` and other `<helper>::` transports run
/// commands, and `file://` or a path reads this machine.
fn is_fetchable_url(url: &str, plain_http: bool) -> bool {
    if url.starts_with('-') || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let host_of = |authority: &str| -> bool {
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        !host.is_empty() && !host.starts_with('-') && !authority.starts_with('-')
    };
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("ssh://"))
        .or_else(|| url.strip_prefix("http://").filter(|_| plain_http));
    if let Some(rest) = rest {
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        return host_of(authority) && !path.is_empty();
    }
    if url.contains("://") || url.contains("::") {
        return false;
    }
    is_scp_like(url)
        && url
            .split_once(':')
            .is_some_and(|(authority, _)| host_of(authority))
}

/// Whether a URL is Git's scp-like SSH form, `user@host:path`: a colon
/// before any slash, after something that can be a host. A colon after a
/// slash is a path's, and so is one after a Windows drive's letter.
fn is_scp_like(url: &str) -> bool {
    if url.contains("://") || url.contains("::") {
        return false;
    }
    url.split_once(':').is_some_and(|(authority, path)| {
        !path.is_empty()
            && !authority.is_empty()
            && (authority.len() > 1 || !path.starts_with(['\\', '/']))
            && authority
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "@.-_".contains(c))
    })
}

/// Whether this repository's remote is reached over SSH, so a fork's
/// remote is too: `ssh://` or `user@host:path`. A path on disk, `file://`
/// or `git://` isn't, nor is HTTP(S).
fn is_ssh_url(url: &str) -> bool {
    url.starts_with("ssh://") || url.starts_with("git+ssh://") || is_scp_like(url)
}

/// Whether two ref or remote names are one on a file system that ignores
/// case, as a Mac's does by default.
fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Where a fork's branch comes from: the remote that has the fork already,
/// matched by its URL in any form, or a new one named after its owner;
/// and the local branch `{owner}-{branch}`, or `pr-{number}` when that
/// name tracks something else. `branches` are the local branches with
/// their upstreams.
fn fork_branch(
    fork: &ForkHead,
    branch: &str,
    number: u64,
    ssh: bool,
    remotes: &[Remote],
    branches: &[(String, Option<String>)],
) -> HeadBranch {
    let keys: Vec<String> = [Some(fork.https_url.as_str()), fork.ssh_url.as_deref()]
        .into_iter()
        .flatten()
        .map(url_key)
        .collect();
    let known = remotes.iter().find(|r| {
        [r.fetch_url.as_deref(), r.push_url.as_deref()]
            .into_iter()
            .flatten()
            .map(url_key)
            .any(|key| keys.contains(&key))
    });
    let (remote, add_url) = if let Some(remote) = known {
        (remote.name.clone(), None)
    } else {
        let owner = remote_name(&fork.owner);
        // There are only so many remotes, so one of these is free.
        let name = (1..=remotes.len() + 1)
            .map(|n| match n {
                1 => owner.clone(),
                n => format!("{owner}-{n}"),
            })
            .find(|name| remotes.iter().all(|r| !same_name(&r.name, name)))
            .unwrap_or(owner);
        let url = match (&fork.ssh_url, ssh) {
            (Some(url), true) => url.clone(),
            _ => fork.https_url.clone(),
        };
        (name, Some(url))
    };
    let tracking = format!("{remote}/{branch}");
    let named = format!("{}-{branch}", remote_name(&fork.owner));
    let follows = |upstream: &Option<String>| upstream.as_deref() == Some(tracking.as_str());
    // A branch here that follows the fork's already, whatever it is
    // called, is the one: the named one first.
    let following = branches
        .iter()
        .filter(|(_, upstream)| follows(upstream))
        .min_by_key(|(name, _)| !same_name(name, &named));
    // A branch `a` stands in the way of `a/b`, and `a/b` of `a`: Git keeps
    // them as a file and a folder of the same name.
    let in_the_way = |new: &str| {
        let new = new.to_lowercase();
        branches.iter().any(|(name, _)| {
            let name = name.to_lowercase();
            new.strip_prefix(&name)
                .is_some_and(|rest| rest.starts_with('/'))
                || name
                    .strip_prefix(&new)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    };
    let (local, exists) = match (
        following,
        branches.iter().find(|(name, _)| same_name(name, &named)),
    ) {
        (Some((name, _)), _) => (name.clone(), true),
        (None, None) if bonsai_git::is_valid_ref_name(&named) && !in_the_way(&named) => {
            (named, false)
        }
        _ => {
            // Check Out names a fork's branch this way too: it is this
            // pull request's either way.
            let pr = format!("pr-{number}");
            let exists = branches.iter().any(|(name, _)| *name == pr);
            (pr, exists)
        }
    };
    HeadBranch {
        remote,
        add_url,
        branch: branch.to_owned(),
        local,
        exists,
    }
}

/// Resolve Locally's steps: add the fork's remote if it needs one, fetch,
/// switch to the branch, catch it up with what was pushed, and merge
/// `remote/base` into it. Stops before touching anything when changes are
/// uncommitted or an operation is in progress, and before merging when the
/// branch here and on its remote have each moved on, since the result
/// couldn't be pushed.
fn merge_base_into_head(
    repository: &Repository,
    remote: &str,
    base: &str,
    head: &HeadBranch,
    progress: Progress,
    cancel: CancelToken,
) -> bonsai_git::Result<()> {
    let HeadBranch {
        remote: head_remote,
        branch,
        local,
        ..
    } = head;
    plain_names(&[remote, base, head_remote, branch, local])?;
    if repository.in_progress().is_some() {
        return Err(bonsai_git::Error::Refused(
            "Finish or abort the operation in progress first.".to_owned(),
        ));
    }
    let git = repository.git();
    let status = git.run(
        &git.command(["status", "--porcelain", "--untracked-files=no"])
            .cwd(repository.root()),
    )?;
    if !status.stdout.is_empty() {
        return Err(bonsai_git::Error::Refused(format!(
            "Commit or stash your changes first: resolving the conflicts switches to {local} and merges {base} into it."
        )));
    }
    repository.fetch(
        Some(remote),
        false,
        Some(progress.clone()),
        Some(cancel.clone()),
    )?;
    let fork = head_remote != remote;
    if fork {
        fetch_fork_branch(repository, head, progress, cancel)?;
    }
    switch_to_head(
        repository,
        head,
        fork,
        &format!("Pull {local} first, then merge {base} into it."),
    )?;
    // Stopping with conflicts is the point: they show in Changes to
    // resolve.
    repository.merge(&format!("refs/remotes/{remote}/{base}"), MergeMode::Default)?;
    Ok(())
}

/// Refuses names Git can't use. They are the host's word and become Git
/// arguments, refs and config keys: nothing that isn't a plain ref name
/// gets that far.
fn plain_names(names: &[&str]) -> bonsai_git::Result<()> {
    for name in names {
        if !bonsai_git::is_valid_ref_name(name) {
            return Err(bonsai_git::Error::Refused(format!(
                "\u{201c}{name}\u{201d} isn't a name Git can use for a branch or remote."
            )));
        }
    }
    Ok(())
}

/// Fetches a fork's branch into its remote-tracking branch, adding the
/// fork's remote first if no remote has it. Only the pull request's
/// branch: the fork's other branches and its tags aren't wanted here.
fn fetch_fork_branch(
    repository: &Repository,
    head: &HeadBranch,
    progress: Progress,
    cancel: CancelToken,
) -> bonsai_git::Result<()> {
    if let Some(url) = &head.add_url {
        repository.add_remote_without_tags(&head.remote, url)?;
    }
    let fetched = repository.fetch_branch(&head.remote, &head.branch, Some(progress), Some(cancel));
    // A remote that couldn't be fetched isn't left behind.
    if fetched.is_err() && head.add_url.is_some() {
        let _ = repository.remove_remote(&head.remote);
    }
    fetched
}

/// Switches to the local branch for a pull request's fetched branch,
/// creating it to track that, or catching one that is here up with what
/// was pushed. Commits made here that aren't pushed yet are fine; ones on
/// both sides aren't, and `then` says what to do about them. A fork's
/// branch is set to push back to the fork.
fn switch_to_head(
    repository: &Repository,
    head: &HeadBranch,
    fork: bool,
    then: &str,
) -> bonsai_git::Result<()> {
    let HeadBranch {
        remote,
        branch,
        local,
        exists,
        ..
    } = head;
    // Named in full, so a local branch or tag called the same can't stand
    // in for the remote's branch.
    let pushed = format!("refs/remotes/{remote}/{branch}");
    if !*exists {
        return repository.checkout_remote_branch(remote, branch, local);
    }
    repository.checkout_branch(local)?;
    let git = repository.git();
    let known = git
        .run(
            &git.command(["rev-parse", "--verify", "--quiet", &pushed])
                .cwd(repository.root()),
        )
        .is_ok();
    if !known {
        return Ok(());
    }
    if fork {
        repository.set_upstream(local, Some(&pushed))?;
    }
    repository
        .merge(&pushed, MergeMode::FastForwardOnly)
        .map(|_| ())
        .map_err(|error| match error {
            bonsai_git::Error::Failed { .. } => bonsai_git::Error::Refused(format!(
                "Switched to {local}, but it and {remote}/{branch} have each moved on. {then}"
            )),
            other => other,
        })
}

/// Fetches a fork's branch for checking out. `Ok(false)` when the fork
/// couldn't be fetched, with nothing changed: it may be private or gone,
/// and the host's own ref for the pull request still has the commits.
pub(super) fn fetch_fork_head(
    repository: &Repository,
    head: &HeadBranch,
    progress: Progress,
    cancel: CancelToken,
) -> bonsai_git::Result<bool> {
    plain_names(&[&head.remote, &head.branch, &head.local])?;
    match fetch_fork_branch(repository, head, progress, cancel) {
        Ok(()) => Ok(true),
        Err(bonsai_git::Error::Cancelled) => Err(bonsai_git::Error::Cancelled),
        Err(_) => Ok(false),
    }
}

/// Check Out in Worktree for a fork's fetched branch: a worktree at
/// `folder` on the local branch for it, made from the fork's branch and
/// following it. One that is here already catches up with what was pushed
/// first, as Check Out's does, and refuses when the two have each moved
/// on; either way it then follows the fork's branch.
pub(super) fn add_fork_worktree(
    repository: &Repository,
    head: &HeadBranch,
    folder: &std::path::Path,
) -> bonsai_git::Result<()> {
    let HeadBranch {
        remote,
        branch,
        local,
        exists,
        ..
    } = head;
    plain_names(&[remote, branch, local])?;
    // Named in full, so a local branch or tag called the same can't stand
    // in for the remote's branch.
    let pushed = format!("refs/remotes/{remote}/{branch}");
    if !*exists {
        repository.add_worktree(
            folder,
            &bonsai_git::NewWorktree::NewBranch {
                name: local.clone(),
                start: Some(pushed.clone()),
            },
        )?;
        // Said outright: whether a new branch follows its start is
        // otherwise `branch.autoSetupMerge`'s to say.
        return repository.set_upstream(local, Some(&pushed));
    }
    let git = repository.git();
    let read = |args: &[&str]| {
        git.run(&git.command(args.iter().copied()).cwd(repository.root()))
            .map(|out| out.stdout_lossy().trim().to_owned())
    };
    let ours = format!("refs/heads/{local}");
    let old = read(&[
        "rev-parse",
        "--verify",
        "--quiet",
        &format!("{ours}^{{commit}}"),
    ])?;
    if let Ok(new) = read(&[
        "rev-parse",
        "--verify",
        "--quiet",
        &format!("{pushed}^{{commit}}"),
    ]) {
        if repository.is_ancestor(&old, &new) {
            // Behind, or level: moved forward without being checked out.
            if old != new {
                read(&["update-ref", &ours, &new, &old])?;
            }
        } else if !repository.is_ancestor(&new, &old) {
            return Err(bonsai_git::Error::Refused(format!(
                "{local} and {remote}/{branch} have each moved on. Switch to {local} and pull to bring the two together, then open it in a worktree."
            )));
        }
        repository.set_upstream(local, Some(&pushed))?;
    }
    repository.add_worktree(folder, &bonsai_git::NewWorktree::Branch(local.clone()))
}

impl HeadBranch {
    /// Where the branch is fetched from without adding a remote, and
    /// its name there: the remote that has the fork, or the fork's URL.
    pub(super) fn source(&self) -> (String, String) {
        (
            self.add_url.clone().unwrap_or_else(|| self.remote.clone()),
            self.branch.clone(),
        )
    }

    /// The local branch's name.
    pub(super) fn local(&self) -> &str {
        &self.local
    }
}

/// Check Out for a fork's pull request: its branch, fetched from the
/// fork, on a local branch that follows it, so pulling brings what its
/// author pushes and pushing goes to the pull request. `Ok(false)` when
/// the fork couldn't be fetched.
pub(super) fn check_out_fork_head(
    repository: &Repository,
    head: &HeadBranch,
    progress: Progress,
    cancel: CancelToken,
) -> bonsai_git::Result<bool> {
    if !fetch_fork_head(repository, head, progress, cancel)? {
        return Ok(false);
    }
    let local = &head.local;
    switch_to_head(
        repository,
        head,
        true,
        &format!("Pull {local} to bring the two together."),
    )?;
    Ok(true)
}

/// What a fork's pull request says under its branches: whose fork the
/// branch is in, and whether a fix made here can be pushed to it.
#[must_use]
pub fn fork_push_note(fork: &ForkHead, mine: bool) -> String {
    let owner = &fork.owner;
    if mine {
        return "From your fork.".to_owned();
    }
    match fork.maintainers_can_push {
        Some(true) => format!("From {owner}'s fork. Maintainers can push to its branch."),
        Some(false) => {
            format!("From {owner}'s fork. Maintainers can't push to its branch.")
        }
        None => format!("From {owner}'s fork."),
    }
}

/// What the conflicts row adds for a branch in a fork: whose it is, and
/// whether the resolution can be pushed back to it. The flag is whether
/// it is a warning.
#[must_use]
pub fn fork_note(fork: &ForkHead, mine: bool) -> (String, bool) {
    let owner = &fork.owner;
    if mine {
        // Whoever owns the fork can push to it whatever it lets
        // maintainers do.
        return ("Its branch is in your fork.".to_owned(), false);
    }
    match fork.maintainers_can_push {
        Some(true) => (
            format!("Its branch is in {owner}'s fork, which lets maintainers push to it."),
            false,
        ),
        Some(false) => (
            format!(
                "Its branch is in {owner}'s fork, which doesn't let maintainers push to it. You can resolve the conflicts here, but pushing needs {owner} to allow edits by maintainers first."
            ),
            true,
        ),
        None => (
            format!(
                "Its branch is in {owner}'s fork. Pushing the resolution works if {owner} lets maintainers push to it."
            ),
            false,
        ),
    }
}

/// The merge button's label when the base branch has a merge queue.
#[must_use]
pub fn queue_label(readiness: &MergeReadiness, busy: bool) -> Option<String> {
    let queue = readiness.merge_queue.as_ref()?;
    Some(
        match (busy, queue.queued, queue.train) {
            (true, false, _) => "Adding…",
            (true, true, _) => "Removing…",
            (false, false, false) => "Add to Merge Queue",
            (false, false, true) => "Add to Merge Train",
            (false, true, false) => "Remove from Queue",
            (false, true, true) => "Remove from Train",
        }
        .to_owned(),
    )
}

/// What the merge box says of a pull request that is in its base
/// branch's merge queue: its place, what the queue is doing with it and
/// how long until it merges, as far as the host says.
#[must_use]
pub fn queue_note(readiness: &MergeReadiness) -> Option<String> {
    let queue = readiness.merge_queue.as_ref().filter(|q| q.queued)?;
    Some(super::queue::note(queue))
}

/// The merge box's line for a pull request the host won't merge yet.
#[must_use]
pub fn summary(readiness: &MergeReadiness) -> Option<String> {
    let count = blocking_count(readiness);
    let things = match count {
        1 => "1 thing".to_owned(),
        n => format!("{n} things"),
    };
    match (count, readiness.bypass) {
        (0, _) if shown(readiness).next().is_some() => {
            Some("Checking whether it can merge…".to_owned())
        }
        (0, _) => None,
        (_, Some(bypass)) if !blocks_merge(readiness) => Some(match bypass {
            Bypass::Admin => format!("You can merge as an admin, with {things} still to do"),
            Bypass::HostAllows => format!("You can merge, with {things} still to do"),
        }),
        (_, _) => Some(format!("Can't merge yet: {things} to do")),
    }
}

/// Whether the merge button goes inactive: while the box lists anything
/// to do, unless the host lets this viewer merge anyway, when the box is
/// advice. A conflict holds even then.
#[must_use]
pub fn blocks_merge(readiness: &MergeReadiness) -> bool {
    blocking_count(readiness) > 0
        && (readiness.bypass.is_none()
            || shown(readiness).any(|b| matches!(b, MergeBlocker::Conflicts)))
}

/// The merge button's label when it merges past the rules as an admin.
#[must_use]
pub fn admin_label(readiness: &MergeReadiness) -> Option<&'static str> {
    (readiness.bypass == Some(Bypass::Admin)
        && blocking_count(readiness) > 0
        && !blocks_merge(readiness))
    .then_some("Merge as Admin")
}

/// Whether "Merge When Checks Pass" is offered: while checks run, or the
/// host holds the merge only for checks and reviews still to come, such
/// as an approval or a required check that hasn't reported. While merging
/// itself can't, it is the merge box's primary action.
#[must_use]
pub fn offers_auto_merge(readiness: Option<&MergeReadiness>, checks_pending: bool) -> bool {
    readiness.is_none_or(waits_on_others) && (checks_pending || readiness.is_some_and(blocks_merge))
}

/// How many things the "Before this can merge" box lists. While it lists
/// any, merging can't work, so the merge button goes inactive.
#[must_use]
pub fn blocking_count(readiness: &MergeReadiness) -> usize {
    shown(readiness)
        .filter(|b| !matches!(b, MergeBlocker::Checking))
        .count()
}

/// The inactive merge button's tooltip, pointing at the box above it.
#[must_use]
pub fn blocked_tip(count: usize) -> String {
    match count {
        1 => "Finish the 1 thing above first".to_owned(),
        n => format!("Finish the {n} things above first"),
    }
}

/// Whether everything in the way clears without the author's own work:
/// checks to pass and reviews to come in. Only then is "merge when checks
/// pass" worth offering; conflicts or open conversations need someone to
/// act first.
#[must_use]
pub fn waits_on_others(readiness: &MergeReadiness) -> bool {
    shown(readiness).all(|b| {
        matches!(
            b,
            MergeBlocker::Checking
                | MergeBlocker::ChecksFailing(_)
                | MergeBlocker::ChecksPending(_)
                | MergeBlocker::Approvals { .. }
                | MergeBlocker::ChangesRequested(_)
        )
    })
}

/// The blockers the box lists: a draft has its own row above.
fn shown(readiness: &MergeReadiness) -> impl Iterator<Item = &MergeBlocker> {
    readiness
        .blockers
        .iter()
        .filter(|b| !matches!(b, MergeBlocker::Draft))
}

/// What one blocker says: its title and what to do about it.
#[must_use]
pub fn describe(blocker: &MergeBlocker, base: &str, failed_checks: &[String]) -> (String, String) {
    match blocker {
        MergeBlocker::Draft => (
            "It's still a draft.".to_owned(),
            "Mark it ready for review first.".to_owned(),
        ),
        MergeBlocker::Conflicts => (
            format!("It conflicts with {base}."),
            format!("Merge {base} into its branch and resolve the conflicts, then push."),
        ),
        MergeBlocker::Behind => (
            format!("Its branch is out of date with {base}."),
            format!("{base} only takes branches that are up to date. Update the branch."),
        ),
        MergeBlocker::ChecksFailing(names) => {
            let names = if names.is_empty() {
                failed_checks
            } else {
                names
            };
            (
                match names {
                    [] => "Required checks failed.".to_owned(),
                    [one] => format!("Required check {one} failed."),
                    more => format!("Required checks failed: {}.", list(more)),
                },
                "Fix what they found and push, or run them again from Checks above.".to_owned(),
            )
        }
        MergeBlocker::ChecksPending(names) => (
            match names.as_slice() {
                [] => "Required checks haven't finished.".to_owned(),
                [one] => format!("Waiting for required check {one}."),
                more => format!("Waiting for required checks: {}.", list(more)),
            },
            "It can merge once they pass.".to_owned(),
        ),
        MergeBlocker::Approvals {
            approved,
            required,
            requested,
        } => {
            let title = match required {
                Some(1) | None => "It needs an approving review.".to_owned(),
                Some(required) => {
                    format!("It needs {required} approving reviews ({approved} of {required}).")
                }
            };
            let detail = if requested.is_empty() {
                "Ask someone with write access to review it.".to_owned()
            } else {
                format!("Waiting on {}.", list(requested))
            };
            (title, detail)
        }
        MergeBlocker::ChangesRequested(names) => (
            if names.is_empty() {
                "Changes were requested.".to_owned()
            } else {
                format!("{} requested changes.", list(names))
            },
            "Address their review and ask them to look again.".to_owned(),
        ),
        MergeBlocker::UnresolvedConversations(count) => (
            match count {
                Some(1) => "1 conversation is unresolved.".to_owned(),
                Some(n) => format!("{n} conversations are unresolved."),
                None => "Some conversations are unresolved.".to_owned(),
            },
            format!("{base} requires every conversation resolved before merging."),
        ),
        MergeBlocker::Checking => (
            "The host is still checking whether it can merge.".to_owned(),
            "This takes a moment after a push.".to_owned(),
        ),
        MergeBlocker::Other(text) => (text.clone(), String::new()),
    }
}

/// `a`, `a and b`, `a, b and 2 more`.
fn list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [a, b] => format!("{a} and {b}"),
        [a, b, c] => format!("{a}, {b} and {c}"),
        [a, b, rest @ ..] => format!("{a}, {b} and {} more", rest.len()),
    }
}

fn icon(blocker: &MergeBlocker) -> LucideIcon {
    match blocker {
        MergeBlocker::Draft => LucideIcon::GitPullRequestDraft,
        MergeBlocker::Conflicts => LucideIcon::GitCompareArrows,
        MergeBlocker::Behind => LucideIcon::GitBranch,
        MergeBlocker::ChecksFailing(_) => LucideIcon::CircleX,
        MergeBlocker::ChecksPending(_) => LucideIcon::CircleDashed,
        MergeBlocker::Approvals { .. } => LucideIcon::UserCheck,
        MergeBlocker::ChangesRequested(_) => LucideIcon::UserX,
        MergeBlocker::UnresolvedConversations(_) => LucideIcon::MessagesSquare,
        MergeBlocker::Checking => LucideIcon::Hourglass,
        MergeBlocker::Other(_) => LucideIcon::ShieldAlert,
    }
}

/// The box listing why the selected pull request can't be merged yet, or
/// nothing when the host has no blockers to name.
pub fn render(view: &Entity<HostedView>, item: &Item, cx: &App) -> Option<AnyElement> {
    let this = view.read(cx);
    let pull = item.pull.as_ref()?;
    if item.state != ItemState::Open {
        return None;
    }
    let readiness = this.merge_readiness(item.number)?;
    let blockers: Vec<&MergeBlocker> = shown(readiness)
        .filter(|b| !matches!(b, MergeBlocker::Checking))
        .collect();
    if blockers.is_empty() {
        return None;
    }
    let c = &UiTheme::read(cx).colors;
    let failed_checks: Vec<String> = match this.checks(item.number) {
        Some(Checks::Loaded(checks)) => checks
            .iter()
            .filter(|c| c.state == CheckState::Failure)
            .map(|c| c.name.clone())
            .collect(),
        _ => Vec::new(),
    };
    let can_resolve = this.head_branch(item, cx).is_some();
    // A branch in a fork says whose it is, and whether the resolution can
    // go back to it.
    let fork_note = readiness
        .fork
        .as_ref()
        .filter(|_| pull.head_fork.is_some())
        .map(|fork| {
            if this.forks_are_named() {
                return (
                    format!(
                        "Its branch is in the fork {}. Pushing the resolution needs permission to push to that fork.",
                        fork.owner
                    ),
                    false,
                );
            }
            let mine = this
                .me()
                .is_some_and(|me| me.eq_ignore_ascii_case(&fork.owner));
            fork_note(fork, mine)
        });
    let can_update = this.can_update_branch();
    let updating = this.updating_branch == Some(item.number);
    let mut list = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .p(px(10.))
        .rounded(px(8.))
        .border_1()
        .border_color(c.border)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .text_sm()
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .child(lucide(LucideIcon::Lock).size(px(16.)).text_color(c.warning))
                .child(
                    match readiness.bypass.filter(|_| !blocks_merge(readiness)) {
                        Some(Bypass::Admin) => "Not done yet, though you can merge as an admin",
                        Some(Bypass::HostAllows) => "Not done yet, though you can merge",
                        None => "Before this can merge",
                    },
                ),
        );
    for (i, blocker) in blockers.into_iter().enumerate() {
        let (title, detail) = describe(blocker, &pull.base, &failed_checks);
        let color = match blocker {
            MergeBlocker::Conflicts
            | MergeBlocker::ChecksFailing(_)
            | MergeBlocker::ChangesRequested(_) => c.destructive,
            _ => c.warning,
        };
        let action: Option<AnyElement> = match blocker {
            MergeBlocker::Conflicts if can_resolve => Some(
                Button::new(SharedString::from(format!("hosted.blockers.resolve.{i}")))
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .label("Resolve Locally")
                    .on_click({
                        let view = view.clone();
                        move |_, _, cx| view.update(cx, HostedView::resolve_locally)
                    })
                    .into_any_element(),
            ),
            MergeBlocker::Behind if can_update => Some(
                Button::new(SharedString::from(format!("hosted.blockers.update.{i}")))
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .label(if updating {
                        "Updating…"
                    } else {
                        "Update Branch"
                    })
                    .disabled(updating)
                    .on_click({
                        let view = view.clone();
                        move |_, _, cx| view.update(cx, HostedView::update_branch)
                    })
                    .into_any_element(),
            ),
            // To the first of them, in Files. Before, the line named a
            // count and left finding them to the reader.
            MergeBlocker::UnresolvedConversations(_) => Some(
                div()
                    .debug_selector(|| "hosted.blockers.unresolved".into())
                    .child(
                        Button::new(SharedString::from(format!("hosted.blockers.threads.{i}")))
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .label("Show")
                            .on_click({
                                let view = view.clone();
                                move |_, _, cx| view.update(cx, HostedView::show_first_unresolved)
                            }),
                    )
                    .into_any_element(),
            ),
            _ => None,
        };
        list = list.child(
            div()
                .flex()
                .items_start()
                .gap(px(8.))
                .child(
                    div()
                        .pt(px(1.))
                        .child(lucide(icon(blocker)).size(px(14.)).text_color(color)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().text_sm().child(title))
                        .when(!detail.is_empty(), |this| {
                            this.child(div().text_xs().text_color(c.muted_foreground).child(detail))
                        })
                        .when_some(
                            fork_note
                                .clone()
                                .filter(|_| matches!(blocker, MergeBlocker::Conflicts)),
                            |this, (note, warning)| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(if warning {
                                            c.warning
                                        } else {
                                            c.muted_foreground
                                        })
                                        .child(note),
                                )
                            },
                        ),
                )
                .children(action),
        );
    }
    Some(list.into_any_element())
}

#[cfg(test)]
mod tests {
    use bonsai_providers::{Bypass, MergeBlocker, MergeQueue, MergeReadiness};

    use bonsai_git::Remote;
    use bonsai_providers::ForkHead;

    use super::{
        HeadBranch, admin_label, blocked_tip, blocking_count, blocks_merge, describe, fork_branch,
        fork_note, fork_push_note, is_fetchable_url, is_ssh_url, offers_auto_merge, queue_label,
        queue_note, settle_gitea, summary, waits_on_others,
    };

    fn git(dir: &std::path::Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(status.status.success(), "git {args:?}: {status:?}");
    }

    #[test]
    fn resolving_locally_leaves_uncommitted_changes_alone() {
        use bonsai_git::{CancelToken, Git, InProgress, Repository};

        let dir = tempfile::tempdir().unwrap();
        let origin = dir.path().join("origin");
        std::fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        std::fs::write(origin.join("a.txt"), "one\n").unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-q", "-m", "one"]);
        git(dir.path(), &["clone", "-q", "origin", "work"]);
        // The pull request's branch and its base change the same line.
        git(&origin, &["switch", "-q", "-c", "fast"]);
        std::fs::write(origin.join("a.txt"), "fast\n").unwrap();
        git(&origin, &["commit", "-q", "-am", "fast"]);
        git(&origin, &["switch", "-q", "main"]);
        std::fs::write(origin.join("a.txt"), "main\n").unwrap();
        git(&origin, &["commit", "-q", "-am", "main"]);

        let work = dir.path().join("work");
        // The merge commits as the repository's user, so CI machines with
        // no global identity can run it.
        git(&work, &["config", "user.name", "Ada"]);
        git(&work, &["config", "user.email", "ada@example.com"]);
        let repository = Repository::open(&Git::locate(None).unwrap(), &work).unwrap();
        let run = || {
            super::merge_base_into_head(
                &repository,
                "origin",
                "main",
                &super::HeadBranch {
                    remote: "origin".into(),
                    add_url: None,
                    branch: "fast".into(),
                    local: "fast".into(),
                    exists: false,
                },
                std::sync::Arc::new(|_| {}),
                CancelToken::new(),
            )
        };
        let branch = || {
            let out = std::process::Command::new("git")
                .args(["symbolic-ref", "--short", "HEAD"])
                .current_dir(&work)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };

        std::fs::write(work.join("a.txt"), "mine\n").unwrap();
        let refused = run().unwrap_err().to_string();
        assert!(refused.starts_with("Commit or stash your changes first"));
        assert_eq!(branch(), "main");
        assert_eq!(
            std::fs::read_to_string(work.join("a.txt")).unwrap(),
            "mine\n"
        );

        git(&work, &["checkout", "-q", "--", "a.txt"]);
        run().unwrap();
        assert_eq!(branch(), "fast");
        assert_eq!(repository.in_progress(), Some(InProgress::Merge));
    }

    fn current_branch(dir: &std::path::Path) -> String {
        let out = std::process::Command::new("git")
            .args(["symbolic-ref", "--short", "HEAD"])
            .current_dir(dir)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn git_out(dir: &std::path::Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn grace() -> ForkHead {
        ForkHead {
            owner: "grace".into(),
            https_url: "https://github.com/grace/engine.git".into(),
            ssh_url: Some("git@github.com:grace/engine.git".into()),
            maintainers_can_push: Some(true),
        }
    }

    fn remote(name: &str, url: &str) -> Remote {
        Remote {
            name: name.into(),
            fetch_url: Some(url.into()),
            push_url: None,
            more_push_urls: 0,
            renamed_default_from: None,
        }
    }

    #[test]
    fn a_forks_branch_gets_a_remote_and_a_branch_of_its_own() {
        let origin = remote("origin", "https://github.com/ada/engine.git");
        // A new remote named after the owner, reached the way origin is.
        assert_eq!(
            fork_branch(
                &grace(),
                "fast",
                7,
                false,
                std::slice::from_ref(&origin),
                &[]
            ),
            HeadBranch {
                remote: "grace".into(),
                add_url: Some("https://github.com/grace/engine.git".into()),
                branch: "fast".into(),
                local: "grace-fast".into(),
                exists: false,
            }
        );
        assert_eq!(
            fork_branch(
                &grace(),
                "fast",
                7,
                true,
                std::slice::from_ref(&origin),
                &[]
            )
            .add_url
            .as_deref(),
            Some("git@github.com:grace/engine.git")
        );
        // A remote that has the fork, in any form, is used as it is.
        let known = remote("upstream-grace", "ssh://git@GitHub.com/grace/engine");
        let reused = fork_branch(&grace(), "fast", 7, false, &[origin.clone(), known], &[]);
        assert_eq!(
            (reused.remote.as_str(), reused.add_url),
            ("upstream-grace", None)
        );
        // A remote called grace that is something else isn't.
        let other = remote("grace", "https://github.com/grace/other.git");
        assert_eq!(
            fork_branch(&grace(), "fast", 7, false, &[origin.clone(), other], &[]).remote,
            "grace-2"
        );
        // The branch made last time is used again; one tracking something
        // else gives way to pr-7.
        let ours = [("grace-fast".to_owned(), Some("grace/fast".to_owned()))];
        let head = fork_branch(
            &grace(),
            "fast",
            7,
            false,
            std::slice::from_ref(&origin),
            &ours,
        );
        assert_eq!((head.local.as_str(), head.exists), ("grace-fast", true));
        let theirs = [(
            "grace-fast".to_owned(),
            Some("origin/grace-fast".to_owned()),
        )];
        let head = fork_branch(
            &grace(),
            "fast",
            7,
            false,
            std::slice::from_ref(&origin),
            &theirs,
        );
        assert_eq!((head.local.as_str(), head.exists), ("pr-7", false));
        // A GitLab group's path makes one name.
        let group = ForkHead {
            owner: "grace/labs".into(),
            ..grace()
        };
        let head = fork_branch(&group, "fast", 7, false, &[origin], &[]);
        assert_eq!(
            (head.remote.as_str(), head.local.as_str()),
            ("grace-labs", "grace-labs-fast")
        );
    }

    #[test]
    fn a_branch_that_follows_the_forks_already_is_used_whatever_its_name() {
        let origin = remote("origin", "https://github.com/ada/engine.git");
        let theirs = remote("grace", "https://github.com/grace/engine.git");
        let remotes = [origin, theirs];
        let mine = [
            ("main".to_owned(), Some("origin/main".to_owned())),
            ("review-fast".to_owned(), Some("grace/fast".to_owned())),
        ];
        let head = fork_branch(&grace(), "fast", 7, false, &remotes, &mine);
        assert_eq!(
            (head.local.as_str(), head.exists, head.add_url),
            ("review-fast", true, None)
        );
        // The one named for it first, when both follow it.
        let both = [
            ("review-fast".to_owned(), Some("grace/fast".to_owned())),
            ("grace-fast".to_owned(), Some("grace/fast".to_owned())),
        ];
        let head = fork_branch(&grace(), "fast", 7, false, &remotes, &both);
        assert_eq!((head.local.as_str(), head.exists), ("grace-fast", true));
    }

    #[test]
    fn a_forks_branch_with_a_slash_doesnt_collide_with_a_branch_here() {
        let origin = remote("origin", "https://github.com/ada/engine.git");
        let remotes = std::slice::from_ref(&origin);
        // `grace-feat` here stands in the way of `grace-feat/x`.
        let short = [("grace-feat".to_owned(), None)];
        let head = fork_branch(&grace(), "feat/x", 7, false, remotes, &short);
        assert_eq!((head.local.as_str(), head.exists), ("pr-7", false));
        // And `grace-feat/x/y` of `grace-feat/x`, whatever its case.
        let long = [("Grace-Feat/x/y".to_owned(), None)];
        let head = fork_branch(&grace(), "feat/x", 7, false, remotes, &long);
        assert_eq!((head.local.as_str(), head.exists), ("pr-7", false));
        // A name that only starts the same is no trouble.
        let near = [
            ("grace-fea".to_owned(), None),
            ("grace-feat/xy".to_owned(), None),
        ];
        let head = fork_branch(&grace(), "feat/x", 7, false, remotes, &near);
        assert_eq!((head.local.as_str(), head.exists), ("grace-feat/x", false));
    }

    #[test]
    fn a_fork_is_reached_by_ssh_only_where_origin_is() {
        for url in [
            "ssh://git@github.com/ada/engine.git",
            "git@github.com:ada/engine.git",
            "github.com:ada/engine.git",
        ] {
            assert!(is_ssh_url(url), "{url}");
        }
        for url in [
            "https://github.com/ada/engine.git",
            "http://gitea.example.com/ada/engine.git",
            "git://github.com/ada/engine.git",
            "file:///srv/engine.git",
            "/srv/engine.git",
            "../engine",
            "C:\\repos\\engine",
            "C:/repos/engine",
            "./a:b",
        ] {
            assert!(!is_ssh_url(url), "{url}");
        }
        // So a fork of a repository cloned from disk comes over HTTPS.
        let disk = remote("origin", "/srv/engine.git");
        let head = fork_branch(&grace(), "fast", 7, false, &[disk], &[]);
        assert_eq!(
            head.add_url.as_deref(),
            Some("https://github.com/grace/engine.git")
        );
    }

    #[test]
    fn a_forks_worktree_catches_its_branch_up_and_follows_the_fork() {
        use bonsai_git::{Git, Repository};

        let dir = tempfile::tempdir().unwrap();
        let origin = dir.path().join("origin");
        std::fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        std::fs::write(origin.join("a.txt"), "one\n").unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-q", "-m", "one"]);
        git(dir.path(), &["clone", "-q", "origin", "work"]);
        git(dir.path(), &["clone", "-q", "origin", "fork"]);
        let fork = dir.path().join("fork");
        git(&fork, &["switch", "-q", "-c", "fast"]);
        git(&fork, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let first = git_out(&fork, &["rev-parse", "HEAD"]);
        git(&fork, &["commit", "-q", "--allow-empty", "-m", "second"]);
        let second = git_out(&fork, &["rev-parse", "HEAD"]);

        let work = dir.path().join("work");
        git(&work, &["config", "user.name", "Ada"]);
        git(&work, &["config", "user.email", "ada@example.com"]);
        git(&work, &["remote", "add", "grace", &fork.to_string_lossy()]);
        git(&work, &["fetch", "-q", "grace"]);
        let repository = Repository::open(&Git::locate(None).unwrap(), &work).unwrap();
        let head = |local: &str, exists: bool| HeadBranch {
            remote: "grace".into(),
            add_url: None,
            branch: "fast".into(),
            local: local.into(),
            exists,
        };
        let upstream = |local: &str| {
            let remote = git_out(&work, &["config", &format!("branch.{local}.remote")]);
            let merge = git_out(&work, &["config", &format!("branch.{local}.merge")]);
            format!(
                "{remote}/{}",
                merge.strip_prefix("refs/heads/").unwrap_or(&merge)
            )
        };
        let worktree_on = |local: &str| {
            git_out(&work, &["worktree", "list", "--porcelain"])
                .lines()
                .any(|line| line == format!("branch refs/heads/{local}"))
        };

        // A branch made last time, behind what the author pushed since,
        // catches up and follows the fork.
        git(&work, &["branch", "grace-fast", &first]);
        super::add_fork_worktree(
            &repository,
            &head("grace-fast", true),
            &dir.path().join("a"),
        )
        .unwrap();
        assert_eq!(git_out(&work, &["rev-parse", "grace-fast"]), second);
        assert_eq!(upstream("grace-fast"), "grace/fast");
        assert!(worktree_on("grace-fast"));

        // An old `pr-7`, fetched from the host's ref and following nothing.
        git(&work, &["branch", "pr-7", &first]);
        super::add_fork_worktree(&repository, &head("pr-7", true), &dir.path().join("b")).unwrap();
        assert_eq!(git_out(&work, &["rev-parse", "pr-7"]), second);
        assert_eq!(upstream("pr-7"), "grace/fast");
        assert!(worktree_on("pr-7"));

        // One with commits of its own beyond the fork's is used as it is.
        git(&work, &["branch", "ahead", &second]);
        let ahead = git_out(
            &work,
            &[
                "commit-tree",
                "-p",
                &second,
                "-m",
                "mine",
                &format!("{second}^{{tree}}"),
            ],
        );
        git(&work, &["update-ref", "refs/heads/ahead", &ahead]);
        super::add_fork_worktree(&repository, &head("ahead", true), &dir.path().join("c")).unwrap();
        assert_eq!(git_out(&work, &["rev-parse", "ahead"]), ahead);
        assert_eq!(upstream("ahead"), "grace/fast");

        // One that has moved on apart from the fork's is refused, and no
        // worktree is added.
        let apart = git_out(
            &work,
            &[
                "commit-tree",
                "-p",
                &first,
                "-m",
                "apart",
                &format!("{first}^{{tree}}"),
            ],
        );
        git(&work, &["branch", "apart", &apart]);
        let refused =
            super::add_fork_worktree(&repository, &head("apart", true), &dir.path().join("d"))
                .unwrap_err()
                .to_string();
        assert!(refused.contains("have each moved on"), "{refused}");
        assert_eq!(git_out(&work, &["rev-parse", "apart"]), apart);
        assert!(!dir.path().join("d").exists());

        // A new branch starts from the fork's branch, not from a local
        // branch named like it, and follows it with Git told not to.
        git(&work, &["branch", "grace/fast", "main"]);
        git(&work, &["config", "branch.autoSetupMerge", "false"]);
        super::add_fork_worktree(&repository, &head("new-fast", false), &dir.path().join("e"))
            .unwrap();
        assert_eq!(git_out(&work, &["rev-parse", "new-fast"]), second);
        assert_eq!(upstream("new-fast"), "grace/fast");
        assert!(worktree_on("new-fast"));
    }

    #[test]
    fn says_whether_a_fork_takes_the_resolution() {
        assert!(!fork_note(&grace(), false).1);
        let closed = ForkHead {
            maintainers_can_push: Some(false),
            ..grace()
        };
        let (note, warning) = fork_note(&closed, false);
        assert!(warning);
        assert!(note.contains("pushing needs grace to allow edits by maintainers"));
        // Its owner can push to it either way.
        assert_eq!(
            fork_note(&closed, true),
            ("Its branch is in your fork.".to_owned(), false)
        );
        // Under the branches it says so whether or not anything conflicts.
        assert_eq!(
            fork_push_note(&grace(), false),
            "From grace's fork. Maintainers can push to its branch."
        );
        assert_eq!(
            fork_push_note(&closed, false),
            "From grace's fork. Maintainers can't push to its branch."
        );
        assert_eq!(fork_push_note(&closed, true), "From your fork.");
    }

    #[test]
    fn only_https_and_ssh_urls_become_a_forks_remote() {
        for url in [
            "https://github.com/grace/engine.git",
            "ssh://git@gitea.example.com:2222/grace/engine.git",
            "git@github.com:grace/engine.git",
        ] {
            assert!(is_fetchable_url(url, false), "{url}");
        }
        for url in [
            "",
            "ext::sh -c 'touch /tmp/pwned'",
            "ext::touch%20/tmp/pwned",
            "fd::3",
            "file:///etc",
            "/etc",
            "../elsewhere",
            "git://github.com/grace/engine.git",
            "http://gitea.example.com/grace/engine.git",
            "--upload-pack=touch /tmp/pwned",
            "-oProxyCommand=id:x",
            "ssh://-oProxyCommand=id/x",
            "git@-oProxyCommand=id:x",
            "https://github.com",
            "https://github.com/grace/engine.git\n[core]",
        ] {
            assert!(!is_fetchable_url(url, false), "{url}");
        }
        // Plain HTTP only where this repository's remote is too.
        assert!(is_fetchable_url(
            "http://gitea.example.com/grace/engine.git",
            true
        ));
        assert!(!is_fetchable_url("file:///etc", true));
    }

    #[test]
    fn a_forks_names_dont_collide_by_case() {
        let origin = remote("origin", "https://github.com/ada/engine.git");
        let other = remote("Grace", "https://github.com/grace/other.git");
        let mine = [("Grace-Fast".to_owned(), Some("grace-2/fast".to_owned()))];
        let head = fork_branch(&grace(), "fast", 7, false, &[origin, other], &mine);
        assert_eq!(
            (head.remote.as_str(), head.local.as_str(), head.exists),
            ("grace-2", "Grace-Fast", true)
        );
    }

    #[test]
    fn a_fork_that_cant_be_fetched_leaves_nothing_behind() {
        use bonsai_git::{CancelToken, Git, Repository};

        let dir = tempfile::tempdir().unwrap();
        let origin = dir.path().join("origin");
        std::fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        std::fs::write(origin.join("a.txt"), "one\n").unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-q", "-m", "one"]);
        git(dir.path(), &["clone", "-q", "origin", "work"]);
        git(dir.path(), &["clone", "-q", "origin", "fork"]);
        let fork = dir.path().join("fork");
        git(&fork, &["switch", "-q", "-c", "fast"]);
        std::fs::write(fork.join("b.txt"), "fast\n").unwrap();
        git(&fork, &["add", "."]);
        git(&fork, &["commit", "-q", "-m", "fast"]);
        git(&fork, &["tag", "v9"]);
        git(&fork, &["branch", "other"]);

        let work = dir.path().join("work");
        git(&work, &["config", "user.name", "Ada"]);
        git(&work, &["config", "user.email", "ada@example.com"]);
        // A local branch named like the fork's remote branch doesn't
        // stand in for it.
        git(&work, &["branch", "grace/fast"]);
        let repository = Repository::open(&Git::locate(None).unwrap(), &work).unwrap();
        let run = |branch: &str, local: &str, remote: &str| {
            super::merge_base_into_head(
                &repository,
                "origin",
                "main",
                &HeadBranch {
                    remote: remote.into(),
                    add_url: Some(fork.to_string_lossy().into_owned()),
                    branch: branch.into(),
                    local: local.into(),
                    exists: false,
                },
                std::sync::Arc::new(|_| {}),
                CancelToken::new(),
            )
        };

        // Names that aren't ref names never reach Git.
        for (branch, local, remote) in [
            ("--upload-pack=id", "grace-fast", "grace"),
            ("fast", "-f", "grace"),
            ("fast", "grace-fast", "--mirror"),
            ("fast:refs/heads/main", "grace-fast", "grace"),
            ("fast..main", "grace-fast", "grace"),
            ("fast@{1}", "grace-fast", "grace"),
        ] {
            let error = run(branch, local, remote).unwrap_err().to_string();
            assert!(error.contains("isn't a name Git can use"), "{error}");
        }
        assert_eq!(git_out(&work, &["remote"]), "origin");

        // The fork has no such branch: its remote isn't left behind.
        run("gone", "grace-gone", "grace").unwrap_err();
        assert_eq!(git_out(&work, &["remote"]), "origin");
        assert_eq!(current_branch(&work), "main");

        // Only the pull request's branch comes, and no tags.
        run("fast", "grace-fast", "grace").unwrap();
        assert_eq!(current_branch(&work), "grace-fast");
        assert!(work.join("b.txt").exists());
        assert_eq!(
            git_out(
                &work,
                &["for-each-ref", "--format=%(refname)", "refs/remotes/grace"]
            ),
            "refs/remotes/grace/fast"
        );
        assert_eq!(git_out(&work, &["tag"]), "");
        assert_eq!(
            git_out(&work, &["config", "branch.grace-fast.merge"]),
            "refs/heads/fast"
        );
        assert_eq!(
            git_out(&work, &["config", "branch.grace-fast.remote"]),
            "grace"
        );
    }

    #[test]
    fn resolving_a_forks_conflicts_adds_its_remote_and_tracks_its_branch() {
        use bonsai_git::{CancelToken, Git, InProgress, Repository};

        let dir = tempfile::tempdir().unwrap();
        let origin = dir.path().join("origin");
        std::fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        std::fs::write(origin.join("a.txt"), "one\n").unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-q", "-m", "one"]);
        git(dir.path(), &["clone", "-q", "origin", "work"]);
        git(dir.path(), &["clone", "-q", "origin", "fork"]);
        let fork = dir.path().join("fork");
        // The fork's branch and the base change the same line.
        git(&fork, &["switch", "-q", "-c", "fast"]);
        std::fs::write(fork.join("a.txt"), "fast\n").unwrap();
        git(&fork, &["commit", "-q", "-am", "fast"]);
        std::fs::write(origin.join("a.txt"), "main\n").unwrap();
        git(&origin, &["commit", "-q", "-am", "main"]);

        let work = dir.path().join("work");
        // The merge commits as the repository's user, so CI machines with
        // no global identity can run it.
        git(&work, &["config", "user.name", "Ada"]);
        git(&work, &["config", "user.email", "ada@example.com"]);
        let repository = Repository::open(&Git::locate(None).unwrap(), &work).unwrap();
        let fork_url = fork.to_string_lossy().into_owned();
        let head = fork_branch(
            &ForkHead {
                owner: "grace".into(),
                https_url: fork_url.clone(),
                ssh_url: None,
                maintainers_can_push: Some(false),
            },
            "fast",
            7,
            false,
            &[remote(
                "origin",
                &dir.path().join("origin").to_string_lossy(),
            )],
            &[],
        );
        let run = |head: &HeadBranch| {
            super::merge_base_into_head(
                &repository,
                "origin",
                "main",
                head,
                std::sync::Arc::new(|_| {}),
                CancelToken::new(),
            )
        };

        // Uncommitted changes stop it before the remote is added.
        std::fs::write(work.join("a.txt"), "mine\n").unwrap();
        assert!(
            run(&head)
                .unwrap_err()
                .to_string()
                .starts_with("Commit or stash your changes first")
        );
        assert_eq!(git_out(&work, &["remote"]), "origin");
        git(&work, &["checkout", "-q", "--", "a.txt"]);

        run(&head).unwrap();
        assert_eq!(git_out(&work, &["remote", "get-url", "grace"]), fork_url);
        assert_eq!(current_branch(&work), "grace-fast");
        assert_eq!(
            git_out(
                &work,
                &["rev-parse", "--abbrev-ref", "grace-fast@{upstream}"]
            ),
            "grace/fast"
        );
        assert_eq!(repository.in_progress(), Some(InProgress::Merge));

        // Again after the author pushed more: the remote and branch are
        // used again, and the branch catches up before the merge.
        git(&work, &["merge", "--abort"]);
        git(&work, &["switch", "-q", "main"]);
        std::fs::write(fork.join("b.txt"), "more\n").unwrap();
        git(&fork, &["add", "."]);
        git(&fork, &["commit", "-q", "-m", "more"]);
        let again = fork_branch(
            &ForkHead {
                owner: "grace".into(),
                https_url: fork_url.clone(),
                ssh_url: None,
                maintainers_can_push: Some(false),
            },
            "fast",
            7,
            false,
            &[
                remote("origin", &dir.path().join("origin").to_string_lossy()),
                remote("grace", &format!("{fork_url}/")),
            ],
            &[("grace-fast".to_owned(), Some("grace/fast".to_owned()))],
        );
        assert_eq!((again.add_url.as_ref(), again.exists), (None, true));
        run(&again).unwrap();
        assert_eq!(current_branch(&work), "grace-fast");
        assert!(work.join("b.txt").exists());
        assert_eq!(repository.in_progress(), Some(InProgress::Merge));
    }

    #[test]
    fn says_what_each_blocker_needs() {
        let approvals = MergeBlocker::Approvals {
            approved: 1,
            required: Some(2),
            requested: vec!["grace".into(), "core".into()],
        };
        assert_eq!(
            describe(&approvals, "main", &[]),
            (
                "It needs 2 approving reviews (1 of 2).".to_owned(),
                "Waiting on grace and core.".to_owned()
            )
        );
        let failing = MergeBlocker::ChecksFailing(Vec::new());
        assert_eq!(
            describe(&failing, "main", &["test".into(), "lint".into()]).0,
            "Required checks failed: test and lint."
        );
        assert_eq!(
            describe(
                &MergeBlocker::ChecksPending(vec!["ci/docs".into()]),
                "main",
                &[]
            )
            .0,
            "Waiting for required check ci/docs."
        );
        assert_eq!(
            describe(&MergeBlocker::Conflicts, "main", &[]).0,
            "It conflicts with main."
        );
        assert_eq!(
            describe(
                &MergeBlocker::ChangesRequested(vec![
                    "a".into(),
                    "b".into(),
                    "c".into(),
                    "d".into()
                ]),
                "main",
                &[]
            )
            .0,
            "a, b and 2 more requested changes."
        );
    }

    #[test]
    fn sums_up_and_labels_the_merge_button() {
        let mut readiness = MergeReadiness {
            blockers: vec![MergeBlocker::Draft, MergeBlocker::Conflicts],
            merge_queue: None,
            fork: None,
            bypass: None,
            state: None,
        };
        assert_eq!(
            summary(&readiness).as_deref(),
            Some("Can't merge yet: 1 thing to do")
        );
        assert_eq!(queue_label(&readiness, false), None);
        assert_eq!(blocking_count(&readiness), 1);
        assert!(!waits_on_others(&readiness));
        assert_eq!(blocked_tip(1), "Finish the 1 thing above first");
        assert_eq!(blocked_tip(3), "Finish the 3 things above first");
        readiness.blockers = vec![
            MergeBlocker::Checking,
            MergeBlocker::ChecksPending(Vec::new()),
            MergeBlocker::Approvals {
                approved: 1,
                required: Some(2),
                requested: Vec::new(),
            },
        ];
        assert_eq!(blocking_count(&readiness), 2);
        assert!(waits_on_others(&readiness));
        assert_eq!(
            summary(&readiness).as_deref(),
            Some("Can't merge yet: 2 things to do")
        );
        readiness.blockers = vec![MergeBlocker::Checking];
        assert_eq!(
            summary(&readiness).as_deref(),
            Some("Checking whether it can merge…")
        );
        assert_eq!(blocking_count(&readiness), 0);
        readiness.blockers.clear();
        assert_eq!(summary(&readiness), None);
        readiness.merge_queue = Some(MergeQueue::default());
        assert_eq!(
            queue_label(&readiness, false).as_deref(),
            Some("Add to Merge Queue")
        );
        assert_eq!(queue_label(&readiness, true).as_deref(), Some("Adding…"));
        assert_eq!(queue_note(&readiness), None);
        // In the queue it can be taken out, and the note says where it is.
        readiness.merge_queue = Some(MergeQueue {
            queued: true,
            position: Some(2),
            ..MergeQueue::default()
        });
        assert_eq!(
            queue_label(&readiness, false).as_deref(),
            Some("Remove from Queue")
        );
        assert_eq!(queue_label(&readiness, true).as_deref(), Some("Removing…"));
        assert_eq!(
            queue_note(&readiness).as_deref(),
            Some("In the merge queue, #2 in line")
        );
        // Queued before the host gives it a place: still queued.
        readiness.merge_queue = Some(MergeQueue {
            queued: true,
            position: None,
            ..MergeQueue::default()
        });
        assert_eq!(
            queue_label(&readiness, false).as_deref(),
            Some("Remove from Queue")
        );
        assert_eq!(
            queue_note(&readiness).as_deref(),
            Some("In the merge queue")
        );
    }

    fn approvals() -> MergeBlocker {
        MergeBlocker::Approvals {
            approved: 0,
            required: Some(1),
            requested: Vec::new(),
        }
    }

    #[test]
    fn lets_an_admin_or_a_host_that_allows_it_merge_past_the_rules() {
        let mut readiness = MergeReadiness {
            blockers: vec![approvals(), MergeBlocker::UnresolvedConversations(Some(1))],
            bypass: Some(Bypass::Admin),
            state: None,
            ..MergeReadiness::default()
        };
        assert!(!blocks_merge(&readiness));
        assert_eq!(admin_label(&readiness), Some("Merge as Admin"));
        assert_eq!(
            summary(&readiness).as_deref(),
            Some("You can merge as an admin, with 2 things still to do")
        );
        assert!(!offers_auto_merge(Some(&readiness), false));

        readiness.bypass = Some(Bypass::HostAllows);
        assert!(!blocks_merge(&readiness));
        assert_eq!(admin_label(&readiness), None);
        assert_eq!(
            summary(&readiness).as_deref(),
            Some("You can merge, with 2 things still to do")
        );

        // A conflict holds whoever merges.
        readiness.blockers.push(MergeBlocker::Conflicts);
        assert!(blocks_merge(&readiness));
        assert_eq!(
            summary(&readiness).as_deref(),
            Some("Can't merge yet: 3 things to do")
        );

        // Nothing to bypass: an ordinary merge.
        readiness.blockers.clear();
        readiness.bypass = Some(Bypass::Admin);
        assert!(!blocks_merge(&readiness));
        assert_eq!(admin_label(&readiness), None);
        assert_eq!(summary(&readiness), None);

        readiness.blockers = vec![approvals()];
        readiness.bypass = None;
        assert!(blocks_merge(&readiness));
        assert_eq!(admin_label(&readiness), None);
    }

    #[test]
    fn offers_auto_merge_while_only_reviews_or_unreported_checks_hold_it() {
        let only = |blockers: Vec<MergeBlocker>| MergeReadiness {
            blockers,
            ..MergeReadiness::default()
        };
        // Reviews alone, with every reported check done.
        assert!(offers_auto_merge(Some(&only(vec![approvals()])), false));
        // A required check that hasn't reported yet.
        assert!(offers_auto_merge(
            Some(&only(vec![MergeBlocker::ChecksPending(vec!["ci".into()])])),
            false
        ));
        assert!(offers_auto_merge(None, true));
        assert!(offers_auto_merge(Some(&only(Vec::new())), true));
        // Nothing in the way: merge now instead.
        assert!(!offers_auto_merge(None, false));
        assert!(!offers_auto_merge(Some(&only(Vec::new())), false));
        assert!(!offers_auto_merge(
            Some(&only(vec![MergeBlocker::Checking])),
            false
        ));
        // Something only the author can clear.
        let conflicts = only(vec![approvals(), MergeBlocker::Conflicts]);
        assert!(!offers_auto_merge(Some(&conflicts), false));
        assert!(!offers_auto_merge(Some(&conflicts), true));
    }

    #[test]
    fn takes_giteas_lasting_no_for_a_conflict() {
        let checking = || MergeReadiness {
            blockers: vec![MergeBlocker::Checking, approvals()],
            ..MergeReadiness::default()
        };
        // A first "no", whether it merges cleanly here or that isn't known
        // yet, is asked again.
        for here in [None, Some(false)] {
            let mut readiness = checking();
            settle_gitea(&mut readiness, here, false);
            assert_eq!(readiness, checking());
        }
        let conflicts = vec![MergeBlocker::Conflicts, approvals()];
        // Merging here meets conflicts too.
        let mut readiness = checking();
        settle_gitea(&mut readiness, Some(true), false);
        assert_eq!(readiness.blockers, conflicts);
        // Still "no" after every re-ask, or already taken for a conflict.
        let mut readiness = checking();
        settle_gitea(&mut readiness, Some(false), true);
        assert_eq!(readiness.blockers, conflicts);
    }
}

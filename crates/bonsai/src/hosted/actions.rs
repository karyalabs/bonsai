//! What can be done to an item from its detail: marking a pull request a
//! draft or ready, closing and reopening, forking, checking out a pull
//! request (here or in a new worktree), starting a branch for an issue, and
//! deleting a merged branch.

use std::path::PathBuf;

use bonsai_git::NewWorktree;
use bonsai_providers::{ItemState, ProviderKind, hosted_repository};
use gpui_kit::{App, Context, SharedString};

use crate::accounts::account_provider;

use super::{Availability, HostedEvent, HostedKind, HostedView, Item};

/// A merged pull request's branch still on the remote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeftoverBranch {
    pub remote: String,
    pub branch: String,
    /// Whether the local branch of the same name is deleted too.
    pub local: bool,
}

/// Forking the repository into the account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ForkState {
    Idle,
    Forking,
    /// Whether it worked, and the fork and its remote or why it failed.
    Done(bool, SharedString),
}

impl HostedView {
    /// Whether this account can make pull requests drafts, or ready.
    #[must_use]
    pub fn can_set_draft(&self) -> bool {
        self.session()
            .is_ok_and(|(_, _, provider)| provider.can_set_draft())
    }

    /// Makes the selected pull request a draft, or marks it ready for
    /// review.
    pub fn set_draft(&mut self, draft: bool, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        let number = item.number;
        if item.pull.is_none() || self.drafting.is_some() {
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
        self.drafting = Some(number);
        self.action_error = None;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .set_draft(&api, &target.full_name, number, draft)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.drafting = None;
                match result {
                    Ok(title) => {
                        if let Some(item) = this.item_mut(number) {
                            item.state = if draft {
                                ItemState::Draft
                            } else {
                                ItemState::Open
                            };
                            if let Some(title) = title {
                                item.title = title;
                            }
                        }
                        this.changed_here(number, cx);
                        cx.emit(HostedEvent::PullsChanged);
                    }
                    Err(error) => {
                        let what = if draft {
                            "make this a draft"
                        } else {
                            "mark this ready for review"
                        };
                        this.action_error =
                            Some((number, format!("Couldn't {what}: {error}").into()));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Whether the selected item can be closed, or reopened, from Bonsai.
    pub(super) fn can_change_state(&self, item: &Item) -> bool {
        match item.state {
            ItemState::Open | ItemState::Draft => true,
            ItemState::Merged => false,
            // Bitbucket can't reopen a declined pull request.
            ItemState::Closed => {
                !(item.pull.is_some()
                    && matches!(&self.availability, Availability::Ready(t)
                    if t.connected.account.kind == ProviderKind::Bitbucket))
            }
        }
    }

    /// Whether the repository can be forked into the signed-in account: it
    /// isn't the account's own and no remote points at its fork yet.
    #[must_use]
    pub fn can_fork(&self, cx: &App) -> bool {
        let Ok((target, _, provider)) = self.session() else {
            return false;
        };
        if !provider.can_fork() {
            return false;
        }
        let me = &target.connected.account.username;
        let Some((owner, name)) = target.full_name.rsplit_once('/') else {
            return false;
        };
        if owner.eq_ignore_ascii_case(me) {
            return false;
        }
        let mine = format!("{me}/{name}");
        !self.model.read(cx).snapshot().is_some_and(|snapshot| {
            snapshot.remotes.iter().any(|remote| {
                [remote.fetch_url.as_deref(), remote.push_url.as_deref()]
                    .into_iter()
                    .flatten()
                    .filter_map(hosted_repository)
                    .any(|(host, full_name)| {
                        host.eq_ignore_ascii_case(&target.host)
                            && full_name.eq_ignore_ascii_case(&mine)
                    })
            })
        })
    }

    /// What the last fork did, if one ran: whether it worked, and a note.
    #[must_use]
    pub fn fork_notice(&self) -> Option<(bool, &SharedString)> {
        match &self.fork {
            ForkState::Done(ok, text) => Some((*ok, text)),
            _ => None,
        }
    }

    /// Forks the repository into the signed-in account and adds the fork
    /// as a remote named after the account, over the same protocol as the
    /// repository's remote.
    pub fn fork(&mut self, cx: &mut Context<Self>) {
        if self.fork == ForkState::Forking || !self.can_fork(cx) {
            return;
        }
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.fork = ForkState::Done(false, error);
                cx.notify();
                return;
            }
        };
        let snapshot = self.model.read(cx).snapshot();
        let ssh = snapshot
            .and_then(|s| s.remotes.iter().find(|r| r.name == target.remote))
            .and_then(bonsai_git::Remote::push_destination)
            .is_some_and(|url| url.starts_with("git@") || url.starts_with("ssh://"));
        let me = target.connected.account.username.clone();
        let taken = |name: &str| snapshot.is_some_and(|s| s.remotes.iter().any(|r| r.name == name));
        let remote = [me.as_str(), "fork"]
            .into_iter()
            .map(str::to_owned)
            .chain((2..100).map(|n| format!("fork-{n}")))
            .find(|name| !taken(name))
            .unwrap_or_else(|| "fork".to_owned());
        self.fork = ForkState::Forking;
        cx.notify();
        let model = self.model.clone();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider.fork(&api, &target.full_name).await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(fork) => {
                        let url = if ssh {
                            fork.clone_ssh.clone().unwrap_or(fork.clone_https.clone())
                        } else {
                            fork.clone_https.clone()
                        };
                        let name = remote.clone();
                        model.update(cx, |model, cx| {
                            model.run(
                                format!("Add remote {name}"),
                                move |repository| repository.add_remote(&name, &url),
                                cx,
                            );
                        });
                        this.fork = ForkState::Done(
                            true,
                            format!(
                                "Forked to {}. It's the remote {remote}: push a branch there to open a pull request from it.",
                                fork.full_name
                            )
                            .into(),
                        );
                    }
                    Err(error) => {
                        this.fork =
                            ForkState::Done(false, format!("Couldn't fork: {error}").into());
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Whether the selected issue can be closed as not planned.
    pub(super) fn can_close_not_planned(&self, item: &Item) -> bool {
        self.kind == HostedKind::Issues
            && item.state.is_open()
            && self
                .session()
                .is_ok_and(|(_, _, provider)| provider.can_close_not_planned())
    }

    /// Closes the selected issue as not planned rather than done.
    pub fn close_not_planned(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        if !self.can_close_not_planned(&item) || self.changing_state.is_some() {
            return;
        }
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((item.number, error));
                cx.notify();
                return;
            }
        };
        let number = item.number;
        self.changing_state = Some(number);
        self.action_error = None;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .close_not_planned(&api, &target.full_name, number)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.changing_state = None;
                match result {
                    Ok(()) => {
                        if let Some(item) = this.item_mut(number) {
                            item.state = ItemState::Closed;
                            item.not_planned = true;
                        }
                        this.changed_here(number, cx);
                    }
                    Err(error) => this.action_error = Some((number, error.to_string().into())),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Closes the selected item when it is open, and reopens it when closed.
    pub fn toggle_open(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        if !self.can_change_state(&item) || self.changing_state.is_some() {
            return;
        }
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((item.number, error));
                cx.notify();
                return;
            }
        };
        let number = item.number;
        let open = !item.state.is_open();
        let kind = self.item_kind();
        self.changing_state = Some(number);
        self.action_error = None;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .set_open(&api, &target.full_name, kind, number, open)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.changing_state = None;
                match result {
                    Ok(()) => {
                        if let Some(item) = this.item_mut(number) {
                            item.state = if open {
                                ItemState::Open
                            } else {
                                ItemState::Closed
                            };
                            item.not_planned = false;
                        }
                        this.changed_here(number, cx);
                        if kind == bonsai_providers::ItemKind::PullRequest {
                            cx.emit(HostedEvent::PullsChanged);
                        }
                    }
                    Err(error) => this.action_error = Some((number, error.to_string().into())),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Whether the selected pull request can be checked out. One from a
    /// fork comes from a ref the provider publishes for it, or, on
    /// Bitbucket and Azure DevOps, which publish none, from the fork
    /// itself: not from one that is gone.
    pub(super) fn can_check_out(&self, item: &Item) -> bool {
        let (Some(pull), Availability::Ready(target)) = (&item.pull, &self.availability) else {
            return false;
        };
        pull.head_fork.is_none()
            || !matches!(
                target.connected.account.kind,
                ProviderKind::Bitbucket | ProviderKind::AzureDevOps
            )
            || pull.head_fork.as_deref() != Some(bonsai_providers::UNKNOWN_FORK)
    }

    /// [`Self::can_check_out`], for the tests.
    #[cfg(test)]
    pub(crate) fn can_check_out_item(&self, item: &Item) -> bool {
        self.can_check_out(item)
    }

    /// Says why a fork's pull request can't be checked out: the host has
    /// no ref for it, and couldn't say where the fork is.
    fn no_fork_to_check_out(&mut self, number: u64, cx: &mut Context<Self>) {
        self.action_error = Some((
            number,
            "Bonsai can't check this out: its branch is in a fork, and the host didn't say where the fork is. It may be in a project this account can't see."
                .into(),
        ));
        cx.notify();
    }

    /// Fetches the selected pull request's branch and switches to it. One
    /// from the same repository becomes its own tracking branch; one from a
    /// fork becomes `pr-<number>`.
    /// The branch a merged pull request came from, while it is still on
    /// the remote: the remote, the branch, and whether a local branch of the
    /// same name goes too. The local one goes only when it isn't checked out
    /// and points where the remote one does, so nothing unpushed is lost.
    #[must_use]
    pub fn leftover_branch(&self, item: &Item, cx: &App) -> Option<LeftoverBranch> {
        let pull = item.pull.as_ref()?;
        if item.state != ItemState::Merged || pull.head_fork.is_some() {
            return None;
        }
        let Availability::Ready(target) = &self.availability else {
            return None;
        };
        let snapshot = self.model.read(cx).snapshot()?;
        let remote = snapshot
            .remote_branches
            .iter()
            .find(|b| b.remote == target.remote && b.name == pull.head)?;
        let local = snapshot
            .branches
            .iter()
            .any(|b| b.name == pull.head && !b.is_head && b.oid == remote.oid);
        Some(LeftoverBranch {
            remote: target.remote.clone(),
            branch: pull.head.clone(),
            local,
        })
    }

    /// Deletes the selected merged pull request's branch on the remote, and
    /// here when that loses nothing.
    pub fn delete_merged_branch(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        let Some(leftover) = self.leftover_branch(&item, cx) else {
            return;
        };
        let LeftoverBranch {
            remote,
            branch,
            local,
        } = leftover;
        self.model.update(cx, |model, cx| {
            model.run_network(
                format!("Delete {branch} on {remote}"),
                move |repository, _, _| {
                    repository.delete_remote_branch(&remote, &branch)?;
                    if local {
                        repository.delete_branch(&branch, true)?;
                    }
                    Ok(())
                },
                cx,
            );
        });
    }

    pub fn check_out(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        let (Some(pull), Availability::Ready(target)) = (item.pull.clone(), &self.availability)
        else {
            return;
        };
        if !self.can_check_out(&item) {
            return;
        }
        let remote = target.remote.clone();
        let number = item.number;
        let name = format!("Switch to #{number}");
        if pull.head_fork.is_none() {
            let exists = self
                .model
                .read(cx)
                .snapshot()
                .is_some_and(|s| s.branches.iter().any(|b| b.name == pull.head));
            let head = pull.head;
            self.model.update(cx, |model, cx| {
                model.run_network(
                    name,
                    move |repository, progress, cancel| {
                        repository.fetch(Some(&remote), false, Some(progress), Some(cancel))?;
                        if exists {
                            repository.checkout_branch(&head)
                        } else {
                            repository.checkout_remote_branch(&remote, &head, &head)
                        }
                    },
                    cx,
                );
            });
            return;
        }
        let provider = account_provider(&target.connected.account, self.env.client.clone());
        // The host's own ref for the pull request, where it has one.
        let source = provider.pull_request_ref(number);
        if self.waits_for_fork(number, false, cx) {
            return;
        }
        // The fork's own branch when the host said where the fork is, so
        // the branch here follows it: a push from it goes to the pull
        // request, not to a new branch of this repository.
        let head = self.head_branch(&item, cx);
        if source.is_none() && head.is_none() {
            self.no_fork_to_check_out(number, cx);
            return;
        }
        let local = format!("pr-{number}");
        let unfetched = unfetched_fork(&pull);
        self.model.update(cx, |model, cx| {
            model.run_network(
                name,
                move |repository, progress, cancel| {
                    if let Some(head) = &head
                        && super::merge_blockers::check_out_fork_head(
                            repository,
                            head,
                            progress.clone(),
                            cancel.clone(),
                        )?
                    {
                        return Ok(());
                    }
                    let Some(source) = source else {
                        return Err(bonsai_git::Error::Refused(unfetched));
                    };
                    repository.fetch_into_branch(
                        &remote,
                        &format!("refs/{source}"),
                        &local,
                        Some(progress),
                        Some(cancel),
                    )
                },
                cx,
            );
        });
    }

    /// Starts work on the selected issue: switches to a branch named after
    /// it, from the hosted remote's default branch, whose description says
    /// the work closes the issue, so its pull request starts with that. A
    /// branch for the issue that exists already is switched to.
    pub fn start_branch(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        if item.pull.is_some() {
            return;
        }
        let Availability::Ready(target) = &self.availability else {
            return;
        };
        let Some(snapshot) = self.model.read(cx).snapshot() else {
            return;
        };
        let name = issue_branch(item.number, &item.title);
        let exists = snapshot.branches.iter().any(|b| b.name == name);
        // The remote's default branch, as `origin/HEAD` points at it.
        let default = format!("{}/HEAD", target.remote);
        let description = format!("{}\n\nCloses #{}", item.title.trim(), item.number);
        self.model.update(cx, |model, cx| {
            model.run(
                format!("Switch to {name}"),
                move |repository| {
                    if exists {
                        return repository.checkout_branch(&name);
                    }
                    let git = repository.git();
                    let known = git
                        .run(
                            &git.command(["rev-parse", "--verify", "--quiet", &default])
                                .cwd(repository.root()),
                        )
                        .is_ok();
                    let start = known.then_some(default.as_str());
                    repository.create_branch(&name, start, true)?;
                    repository.set_branch_description(&name, &description)
                },
                cx,
            );
        });
    }

    /// Whether the selected pull request's branch is the one checked out
    /// here, so its suggested changes can be applied to the files.
    pub(crate) fn on_pull_branch(&self, cx: &App) -> bool {
        let Some(item) = self.selected() else {
            return false;
        };
        let Some(pull) = &item.pull else {
            return false;
        };
        // A fork's branch is checked out under a name of its own.
        let locals = if pull.head_fork.is_none() {
            vec![pull.head.clone()]
        } else {
            self.fork_branch_names(item, cx)
        };
        self.model.read(cx).snapshot().is_some_and(
            |s| matches!(&s.head, bonsai_git::Head::Branch { name, .. } if locals.contains(name)),
        )
    }

    /// Checks the selected pull request out in a worktree of its own, next
    /// to the repository's folder, and opens it in a tab, leaving the
    /// current branch and its changes alone. One already checked out in a
    /// worktree just opens.
    pub fn check_out_in_worktree(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        if item.pull.as_ref().is_some_and(|p| p.head_fork.is_some())
            && self.can_check_out(&item)
            && self.waits_for_fork(item.number, true, cx)
        {
            return;
        }
        let (Some(pull), Availability::Ready(target)) = (item.pull.clone(), &self.availability)
        else {
            return;
        };
        if !self.can_check_out(&item) {
            return;
        }
        let number = item.number;
        let remote = target.remote.clone();
        // A fork's branch is followed where the host said where the fork
        // is, as Check Out does; `pr-<number>` otherwise.
        let head = pull
            .head_fork
            .is_some()
            .then(|| self.head_branch(&item, cx))
            .flatten();
        let fetched = format!("pr-{number}");
        let local = if pull.head_fork.is_none() {
            pull.head.clone()
        } else {
            head.as_ref()
                .map_or_else(|| fetched.clone(), |head| head.local().to_owned())
        };
        // A fork's comes from the host's own ref for the pull request
        // when the fork can't be fetched, where the host has one.
        let source = if pull.head_fork.is_none() {
            Some(format!("refs/heads/{}", pull.head))
        } else {
            let provider = account_provider(&target.connected.account, self.env.client.clone());
            let source = provider.pull_request_ref(number);
            if source.is_none() && head.is_none() {
                self.no_fork_to_check_out(number, cx);
                return;
            }
            source.map(|source| format!("refs/{source}"))
        };
        let unfetched = unfetched_fork(&pull);
        let model = self.model.read(cx);
        let root = model.repository().root().to_path_buf();
        let Some(snapshot) = model.snapshot() else {
            return;
        };
        if let Some(worktree) = snapshot.worktrees.iter().find(|w| {
            w.branch.as_deref().is_some_and(|branch| {
                branch == local || (pull.head_fork.is_some() && branch == fetched)
            })
        }) {
            if worktree.main {
                // It is this folder's own branch already.
                return;
            }
            cx.emit(HostedEvent::OpenRepository(worktree.path.clone()));
            return;
        }
        let exists = snapshot.branches.iter().any(|b| b.name == local);
        let main = snapshot
            .worktrees
            .iter()
            .find(|w| w.main)
            .map_or(root, |w| w.path.clone());
        let folder = free_folder(&crate::refs::default_worktree_folder(&main, &local));
        let name = SharedString::from(format!("Check out #{number} in a worktree"));
        if let Ok(mut slot) = self.open_after.lock() {
            *slot = Some((name.clone(), folder.clone()));
        }
        let fork = pull.head_fork.is_some();
        self.model.update(cx, |model, cx| {
            model.run_network(
                name.to_string(),
                move |repository, progress, cancel| {
                    let what = if fork {
                        // A fork's head comes in as its own branch.
                        let followed = match &head {
                            Some(head) => super::merge_blockers::fetch_fork_head(
                                repository,
                                head,
                                progress.clone(),
                                cancel.clone(),
                            )?,
                            None => false,
                        };
                        match &head {
                            Some(head) if followed => {
                                return super::merge_blockers::add_fork_worktree(
                                    repository, head, &folder,
                                );
                            }
                            _ => {
                                let Some(source) = &source else {
                                    return Err(bonsai_git::Error::Refused(unfetched));
                                };
                                repository.fetch_to_branch(
                                    &remote,
                                    source,
                                    &fetched,
                                    Some(progress),
                                    Some(cancel),
                                )?;
                                NewWorktree::Branch(fetched)
                            }
                        }
                    } else if exists {
                        // A branch here already is used as it is.
                        NewWorktree::Branch(local.clone())
                    } else {
                        repository.fetch(Some(&remote), false, Some(progress), Some(cancel))?;
                        NewWorktree::NewBranch {
                            name: local.clone(),
                            start: Some(format!("{remote}/{local}")),
                        }
                    };
                    repository.add_worktree(&folder, &what)
                },
                cx,
            );
        });
    }
}

/// Why a fork's pull request wasn't checked out, on a host with no ref
/// of its own for it to fall back on.
fn unfetched_fork(pull: &super::PullInfo) -> String {
    format!(
        "Couldn't fetch {} from the fork it is in ({}). The fork may be private, or gone, or this account can't read it.",
        pull.head,
        pull.known_fork().unwrap_or("its fork")
    )
}

/// A branch name for work on an issue, such as `42-crash-on-empty-repo`:
/// its number, then its title's first few words in lowercase.
fn issue_branch(number: u64, title: &str) -> String {
    let number = number.to_string();
    let words = crate::refs::branch_name_from_title(title, 48 - number.len());
    if words.is_empty() {
        number
    } else {
        format!("{number}-{words}")
    }
}

/// `folder`, or the first of `folder-2`, `folder-3`… that doesn't exist yet.
fn free_folder(folder: &std::path::Path) -> PathBuf {
    if !folder.exists() {
        return folder.to_path_buf();
    }
    let name = folder.file_name().unwrap_or_default().to_string_lossy();
    (2..1000)
        .map(|n| folder.with_file_name(format!("{name}-{n}")))
        .find(|candidate| !candidate.exists())
        .unwrap_or_else(|| folder.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_a_branch_after_an_issue() {
        assert_eq!(
            issue_branch(9, "Crash on empty repo"),
            "9-crash-on-empty-repo"
        );
        assert_eq!(
            issue_branch(42, "Can't open: \"Häagen\" folder!"),
            "42-can-t-open-h-agen-folder"
        );
        assert_eq!(
            issue_branch(7, "one two three four five six seven eight"),
            "7-one-two-three-four-five-six"
        );
        assert_eq!(issue_branch(3, "???"), "3");
    }
}

//! Why a pull request can't be merged yet, from its host (CONTEXT.md:
//! Merge blocker): loading it, the box listing each blocker with what to
//! do about it, and the actions they offer that the merge box doesn't:
//! resolving conflicts locally and adding to a merge queue.

use bonsai_git::{CancelToken, MergeMode, Progress, Repository};
use bonsai_providers::{CheckState, ItemState, MergeBlocker, MergeReadiness, ProviderKind};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, Context, Entity, IntoElement as _, ParentElement as _, SharedString,
    Styled as _, div, prelude::FluentBuilder as _, px,
};

use super::{Availability, Checks, HostedView, Item, RERUN_SETTLE};
use crate::ui::{
    button::{Button, ButtonSize, ButtonVariant},
    theme::UiTheme,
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
            return;
        }
        self.readiness.insert(number, Readiness::Loading);
        self.fetch_readiness(number, cx);
    }

    /// Asks again, keeping what was said until the answer comes.
    pub(super) fn fetch_readiness(&mut self, number: u64, cx: &mut Context<Self>) {
        self.ask_readiness(number, CHECKING_RETRIES, cx);
    }

    /// Asks the host, and again after a moment, up to `retries` times,
    /// while it is still working out whether the pull request can merge:
    /// GitHub starts working that out when first asked.
    fn ask_readiness(&mut self, number: u64, retries: u8, cx: &mut Context<Self>) {
        let Ok((target, api, provider)) = self.session() else {
            self.readiness.insert(number, Readiness::Loaded(None));
            return;
        };
        let gitea = target.connected.account.kind == ProviderKind::Gitea;
        self.tasks.push(cx.spawn(async move |this, cx| {
            // A host that can't say leaves the merge box as it was.
            let mut result = provider
                .merge_readiness(&api, &target.full_name, number)
                .await
                .ok()
                .flatten();
            let checking = this
                .update(cx, |this, cx| {
                    if let Some(readiness) = &mut result {
                        // Gitea says "not mergeable" both for a conflict
                        // and while it checks. A merge that is clean here
                        // means it is probably checking, so it is asked
                        // again before its word is taken for a conflict.
                        let clean_here = this.selected == Some(number)
                            && this.merge_preview().is_some_and(|p| p.conflicts.is_empty());
                        let taken = matches!(
                            this.readiness.get(&number),
                            Some(Readiness::Loaded(Some(was)))
                                if was.blockers.contains(&MergeBlocker::Conflicts)
                        );
                        if gitea && clean_here && !taken && retries > 0 {
                            for blocker in &mut readiness.blockers {
                                if *blocker == MergeBlocker::Conflicts {
                                    *blocker = MergeBlocker::Checking;
                                }
                            }
                        }
                    }
                    let checking = result
                        .as_ref()
                        .is_some_and(|r| r.blockers.contains(&MergeBlocker::Checking));
                    this.readiness.insert(number, Readiness::Loaded(result));
                    cx.notify();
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

    /// Switches to the selected pull request's branch and merges its base
    /// into it, so its conflicts can be resolved here and pushed. Refuses
    /// with uncommitted changes, which the merge's conflicts would mix
    /// with.
    pub fn resolve_locally(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected().cloned() else {
            return;
        };
        let (Some(pull), Availability::Ready(target)) = (item.pull, &self.availability) else {
            return;
        };
        if pull.head_fork.is_some() {
            return;
        }
        let remote = target.remote.clone();
        let exists = self
            .model
            .read(cx)
            .snapshot()
            .is_some_and(|s| s.branches.iter().any(|b| b.name == pull.head));
        let (head, base) = (pull.head, pull.base);
        self.model.update(cx, |model, cx| {
            model.run_network(
                format!("Switch to {head} and merge {base} into it"),
                move |repository, progress, cancel| {
                    merge_base_into_head(
                        repository, &remote, &head, &base, exists, progress, cancel,
                    )
                },
                cx,
            );
        });
    }

    /// Adds the selected pull request to its base branch's merge queue.
    pub fn enqueue(&mut self, cx: &mut Context<Self>) {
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
        self.merging = Some(number);
        self.action_error = None;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .enqueue_pull_request(&api, &target.full_name, number)
                .await;
            if result.is_ok() {
                cx.background_executor().timer(RERUN_SETTLE).await;
            }
            let _ = this.update(cx, |this, cx| {
                this.merging = None;
                match result {
                    Ok(()) => this.fetch_readiness(number, cx),
                    Err(error) => this.action_error = Some((number, error.to_string().into())),
                }
                cx.notify();
            });
        }));
    }
}

/// How many more times a host still checking is asked, a few seconds
/// apart.
const CHECKING_RETRIES: u8 = 5;

/// Resolve Locally's steps: fetch, switch to `head`, catch it up with
/// what was pushed, and merge `remote/base` into it. Stops before
/// touching anything when changes are uncommitted or an operation is in
/// progress, and before merging when `head` here and on the remote have
/// each moved on, since the result couldn't be pushed.
fn merge_base_into_head(
    repository: &Repository,
    remote: &str,
    head: &str,
    base: &str,
    exists: bool,
    progress: Progress,
    cancel: CancelToken,
) -> bonsai_git::Result<()> {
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
            "Commit or stash your changes first: resolving the conflicts switches to {head} and merges {base} into it."
        )));
    }
    repository.fetch(Some(remote), false, Some(progress), Some(cancel))?;
    if exists {
        repository.checkout_branch(head)?;
        // Catch up with what was pushed. Commits made here that aren't
        // pushed yet are fine; ones on both sides aren't.
        let pushed = format!("{remote}/{head}");
        let known = git
            .run(
                &git.command(["rev-parse", "--verify", "--quiet", &pushed])
                    .cwd(repository.root()),
            )
            .is_ok();
        if known && let Err(error) = repository.merge(&pushed, MergeMode::FastForwardOnly) {
            return Err(match error {
                bonsai_git::Error::Failed { .. } => bonsai_git::Error::Refused(format!(
                    "Switched to {head}, but it and {remote}/{head} have each moved on. Pull {head} first, then merge {base} into it."
                )),
                other => other,
            });
        }
    } else {
        repository.checkout_remote_branch(remote, head, head)?;
    }
    // Stopping with conflicts is the point: they show in Changes to
    // resolve.
    repository.merge(&format!("{remote}/{base}"), MergeMode::Default)?;
    Ok(())
}

/// The merge button's label when the base branch has a merge queue.
#[must_use]
pub fn queue_label(readiness: &MergeReadiness, busy: bool) -> Option<String> {
    let queue = readiness.merge_queue.as_ref()?;
    Some(match (busy, queue.position) {
        (true, _) => "Adding…".to_owned(),
        (false, Some(position)) => format!("In Merge Queue (#{position})"),
        (false, None) => "Add to Merge Queue".to_owned(),
    })
}

/// The merge box's line for a pull request the host won't merge yet.
#[must_use]
pub fn summary(readiness: &MergeReadiness) -> Option<String> {
    let blockers: Vec<_> = shown(readiness).collect();
    match blockers.as_slice() {
        [] => None,
        [MergeBlocker::Checking] => Some("Checking whether it can merge…".to_owned()),
        [_] => Some("Can't merge yet: 1 thing to do".to_owned()),
        more => Some(format!("Can't merge yet: {} things to do", more.len())),
    }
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
    let can_resolve = pull.head_fork.is_none() && this.can_check_out(item);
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
                .child("Before this can merge"),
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
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().text_sm().child(title))
                        .when(!detail.is_empty(), |this| {
                            this.child(div().text_xs().text_color(c.muted_foreground).child(detail))
                        }),
                )
                .children(action),
        );
    }
    Some(list.into_any_element())
}

#[cfg(test)]
mod tests {
    use bonsai_providers::{MergeBlocker, MergeQueue, MergeReadiness};

    use super::{describe, queue_label, summary};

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
                "fast",
                "main",
                false,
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
        };
        assert_eq!(
            summary(&readiness).as_deref(),
            Some("Can't merge yet: 1 thing to do")
        );
        assert_eq!(queue_label(&readiness, false), None);
        readiness.blockers.clear();
        assert_eq!(summary(&readiness), None);
        readiness.merge_queue = Some(MergeQueue { position: None });
        assert_eq!(
            queue_label(&readiness, false).as_deref(),
            Some("Add to Merge Queue")
        );
        readiness.merge_queue = Some(MergeQueue { position: Some(2) });
        assert_eq!(
            queue_label(&readiness, false).as_deref(),
            Some("In Merge Queue (#2)")
        );
    }
}

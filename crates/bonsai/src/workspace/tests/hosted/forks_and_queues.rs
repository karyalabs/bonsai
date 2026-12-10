//! A pull request from a fork, and a base branch with a merge queue, end
//! to end against a fake GitHub: what Check Out leaves here and where a
//! push from it goes, what merging a fork's pull request does to
//! branches, and adding to the queue, the queued state and leaving it.

use bonsai_providers::{ItemState, ProviderKind};
use gpui_kit::{TestAppContext, VisualTestContext};

use super::hosts::{Fake, Queue, api, open_pulls};
use super::open_requests::{asked, settle};
use crate::{commands, hosted::HostedView};

const KIND: ProviderKind = ProviderKind::GitHub;

/// Grace's fork beside the repository in `dir`, with her branch `head`
/// one commit past `main`, reached where GitHub would have it; the
/// repository's own remote has the pull request's ref for it. Returns
/// the fork, the repository's remote, and her commit.
fn a_fork(dir: &tempfile::TempDir, head: &str) -> (std::path::PathBuf, std::path::PathBuf, String) {
    let root = dir.path().canonicalize().unwrap();
    let local = root.join("engine");
    let upstream = root.join("upstream.git");
    let fork = root.join("fork.git");
    std::fs::create_dir(&fork).unwrap();
    super::git(&fork, &["init", "-q", "--bare", "-b", "main"]);
    super::git(&local, &["switch", "-q", "-c", "graces-work"]);
    super::git(
        &local,
        &["commit", "-q", "--allow-empty", "-m", "Grace's work"],
    );
    let commit = super::git(&local, &["rev-parse", "HEAD"]);
    let fork_path = fork.display().to_string();
    let upstream_path = upstream.display().to_string();
    super::git(
        &local,
        &[
            "push",
            "-q",
            &fork_path,
            &format!("graces-work:refs/heads/{head}"),
        ],
    );
    super::git(
        &local,
        &["push", "-q", &upstream_path, "graces-work:refs/pull/1/head"],
    );
    super::git(&local, &["switch", "-q", "main"]);
    super::git(&local, &["branch", "-q", "-D", "graces-work"]);
    super::git(
        &local,
        &[
            "config",
            &format!("url.{fork_path}.insteadOf"),
            "https://github.com/grace/engine.git",
        ],
    );
    (fork, upstream, commit)
}

/// The branch checked out in the repository in `dir`.
fn branch(dir: &tempfile::TempDir) -> String {
    let local = dir.path().canonicalize().unwrap().join("engine");
    super::git(&local, &["symbolic-ref", "--short", "HEAD"])
}

/// The branches of the bare repository at `path`.
fn branches(path: &std::path::Path) -> Vec<String> {
    super::git(path, &["branch", "--format=%(refname:short)"])
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Runs what was started, Git's work included.
fn finish(cx: &mut VisualTestContext) {
    settle(cx);
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(100));
    settle(cx);
}

/// Reads the repository again after Git was run behind its back.
fn reread(cx: &mut VisualTestContext) {
    cx.dispatch_action(commands::Refresh);
    finish(cx);
}

#[gpui_kit::test]
fn a_forks_pull_request_checks_out_on_a_branch_that_pushes_to_the_fork(cx: &mut TestAppContext) {
    let fake = Fake::new(KIND);
    fake.change(|world| world.fork = Some(true));
    let (_workspace, view, cx, dir) = open_pulls(cx, KIND, &fake.host);
    let (fork, upstream, graces) = a_fork(&dir, "feature");
    let local = dir.path().canonicalize().unwrap().join("engine");
    view.read_with(cx, |view, _| {
        let pull = view.selected().and_then(|item| item.pull.clone()).unwrap();
        assert_eq!(pull.head_fork.as_deref(), Some("grace/engine"));
    });
    view.update(cx, HostedView::check_out);
    finish(cx);
    // Grace's commit, on a branch of its own here that follows hers.
    assert_eq!(super::git(&local, &["rev-parse", "HEAD"]), graces);
    assert_eq!(branch(&dir), "grace-feature");
    assert_eq!(
        super::git(&local, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
        "grace/feature"
    );
    // A fix made here and pushed goes to her branch, which the pull
    // request is from: before, Push published a `pr-1` branch to the
    // repository itself and the pull request never saw the fix.
    super::git(&local, &["commit", "-q", "--allow-empty", "-m", "A fix"]);
    let fix = super::git(&local, &["rev-parse", "HEAD"]);
    cx.dispatch_action(commands::Push);
    finish(cx);
    assert_eq!(super::git(&fork, &["rev-parse", "feature"]), fix);
    assert_eq!(branches(&upstream), ["main"]);
    // Checked out again once she has pushed more, it catches up.
    super::git(&local, &["switch", "-q", "main"]);
    super::git(&local, &["switch", "-q", "-c", "more"]);
    super::git(&local, &["reset", "-q", "--hard", &fix]);
    super::git(&local, &["commit", "-q", "--allow-empty", "-m", "More"]);
    let more = super::git(&local, &["rev-parse", "HEAD"]);
    super::git(
        &local,
        &["push", "-q", &fork.display().to_string(), "more:feature"],
    );
    super::git(&local, &["switch", "-q", "main"]);
    super::git(&local, &["branch", "-q", "-D", "more"]);
    view.update(cx, HostedView::check_out);
    finish(cx);
    assert_eq!(branch(&dir), "grace-feature");
    assert_eq!(super::git(&local, &["rev-parse", "HEAD"]), more);
}

#[gpui_kit::test]
fn merging_a_forks_pull_request_leaves_every_branch_alone(cx: &mut TestAppContext) {
    // The repository deletes merged branches, and has a branch of its
    // own with the name of the fork's.
    let fake = Fake::new(KIND);
    fake.change(|world| {
        world.fork = Some(true);
        world.deletes_merged_branches = true;
    });
    let (_workspace, view, cx, dir) = open_pulls(cx, KIND, &fake.host);
    let (_fork, upstream, _) = a_fork(&dir, "feature");
    let local = dir.path().canonicalize().unwrap().join("engine");
    super::git(&local, &["push", "-q", "origin", "main:feature"]);
    super::git(&local, &["fetch", "-q", "origin"]);
    fake.host.take();
    view.update(cx, HostedView::merge);
    finish(cx);
    let sent = asked(&fake.host.take(), api(KIND));
    assert_eq!(fake.world().state, "merged", "{sent:?}");
    // Merged, and nothing but the merge was written: the branch named
    // the same here isn't the pull request's to delete.
    assert_eq!(
        sent.iter()
            .filter(|asked| asked.starts_with("POST ") && !asked.ends_with("/graphql"))
            .collect::<Vec<_>>(),
        ["POST /pulls/1/merge"]
    );
    assert_eq!(
        fake.world().merged_with,
        Some(serde_json::json!({"merge_method": "merge", "sha": "abc1"}))
    );
    assert_eq!(branches(&upstream), ["feature", "main"]);
    view.read_with(cx, |view, cx| {
        let item = view.selected().cloned().unwrap();
        assert_eq!(item.state, ItemState::Merged);
        // Nor is it offered for deleting afterwards.
        assert_eq!(view.leftover_branch(&item, cx), None);
        assert_eq!(view.action_error(1), None);
    });
}

#[gpui_kit::test]
fn a_fork_that_cant_be_fetched_checks_out_from_the_pull_requests_ref(cx: &mut TestAppContext) {
    let fake = Fake::new(KIND);
    fake.change(|world| world.fork = Some(false));
    let (_workspace, view, cx, dir) = open_pulls(cx, KIND, &fake.host);
    let (fork, _upstream, graces) = a_fork(&dir, "feature");
    let local = dir.path().canonicalize().unwrap().join("engine");
    // The fork is private, or gone.
    std::fs::remove_dir_all(&fork).unwrap();
    view.update(cx, HostedView::check_out);
    finish(cx);
    assert_eq!(super::git(&local, &["rev-parse", "HEAD"]), graces);
    assert_eq!(branch(&dir), "pr-1");
    // No remote is left behind for a fork that gave nothing.
    assert_eq!(super::git(&local, &["remote"]), "origin");
}

#[gpui_kit::test]
fn a_forks_pull_request_in_a_worktree_follows_the_fork_too(cx: &mut TestAppContext) {
    let fake = Fake::new(KIND);
    fake.change(|world| world.fork = Some(true));
    let (_workspace, view, cx, dir) = open_pulls(cx, KIND, &fake.host);
    let (_fork, _upstream, graces) = a_fork(&dir, "feature");
    let local = dir.path().canonicalize().unwrap().join("engine");
    view.update(cx, HostedView::check_out_in_worktree);
    finish(cx);
    assert_eq!(branch(&dir), "main");
    assert_eq!(super::git(&local, &["rev-parse", "grace-feature"]), graces);
    assert_eq!(
        super::git(
            &local,
            &["rev-parse", "--abbrev-ref", "grace-feature@{upstream}"]
        ),
        "grace/feature"
    );
    let worktrees = super::git(&local, &["worktree", "list", "--porcelain"]);
    assert!(
        worktrees.contains("branch refs/heads/grace-feature"),
        "{worktrees}"
    );
}

/// The worktrees of the repository in `dir` other than its own folder, as
/// the branches they are on.
fn linked_worktrees(dir: &tempfile::TempDir) -> Vec<String> {
    let local = dir.path().canonicalize().unwrap().join("engine");
    super::git(&local, &["worktree", "list", "--porcelain"])
        .split("\n\n")
        .skip(1)
        .filter_map(|entry| {
            entry
                .lines()
                .find_map(|line| line.strip_prefix("branch refs/heads/"))
                .map(str::to_owned)
        })
        .collect()
}

#[gpui_kit::test]
fn a_forks_branch_behind_the_fork_catches_up_in_a_worktree(cx: &mut TestAppContext) {
    let fake = Fake::new(KIND);
    fake.change(|world| world.fork = Some(true));
    let (_workspace, view, cx, dir) = open_pulls(cx, KIND, &fake.host);
    let (fork, _upstream, _graces) = a_fork(&dir, "feature");
    let local = dir.path().canonicalize().unwrap().join("engine");
    // Checked out once, then left.
    view.update(cx, HostedView::check_out);
    finish(cx);
    assert_eq!(branch(&dir), "grace-feature");
    super::git(&local, &["switch", "-q", "main"]);
    // She pushes more since.
    super::git(&local, &["switch", "-q", "-c", "more", "grace-feature"]);
    super::git(&local, &["commit", "-q", "--allow-empty", "-m", "More"]);
    let more = super::git(&local, &["rev-parse", "HEAD"]);
    super::git(
        &local,
        &["push", "-q", &fork.display().to_string(), "more:feature"],
    );
    super::git(&local, &["switch", "-q", "main"]);
    super::git(&local, &["branch", "-q", "-D", "more"]);
    reread(cx);
    view.update(cx, HostedView::check_out_in_worktree);
    finish(cx);
    // The worktree has what she pushed, not the branch as it was.
    assert_eq!(linked_worktrees(&dir), ["grace-feature"]);
    assert_eq!(super::git(&local, &["rev-parse", "grace-feature"]), more);
    assert_eq!(
        super::git(
            &local,
            &["rev-parse", "--abbrev-ref", "grace-feature@{upstream}"]
        ),
        "grace/feature"
    );
}

#[gpui_kit::test]
fn checking_out_at_once_after_selecting_still_follows_the_fork(cx: &mut TestAppContext) {
    let fake = Fake::new(KIND);
    fake.change(|world| world.fork = Some(true));
    let (_workspace, view, cx, dir) = open_pulls(cx, KIND, &fake.host);
    let (_fork, _upstream, graces) = a_fork(&dir, "feature");
    let local = dir.path().canonicalize().unwrap().join("engine");
    // Pressed before the host has said where the fork is.
    view.update(cx, |view, cx| {
        view.select(1, cx);
        assert_eq!(view.merge_readiness(1), None);
        view.check_out(cx);
    });
    finish(cx);
    assert_eq!(branch(&dir), "grace-feature");
    assert_eq!(super::git(&local, &["rev-parse", "HEAD"]), graces);
    assert_eq!(
        super::git(&local, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
        "grace/feature"
    );
    // And so in a worktree.
    super::git(&local, &["switch", "-q", "main"]);
    super::git(&local, &["branch", "-q", "-D", "grace-feature"]);
    reread(cx);
    view.update(cx, |view, cx| {
        view.select(1, cx);
        view.check_out_in_worktree(cx);
    });
    finish(cx);
    assert_eq!(linked_worktrees(&dir), ["grace-feature"]);
    assert_eq!(super::git(&local, &["branch", "--list", "pr-1"]), "");
}

#[gpui_kit::test]
fn a_branch_here_that_follows_the_forks_is_the_pull_requests(cx: &mut TestAppContext) {
    let fake = Fake::new(KIND);
    fake.change(|world| world.fork = Some(true));
    let (_workspace, view, cx, dir) = open_pulls(cx, KIND, &fake.host);
    let (_fork, _upstream, graces) = a_fork(&dir, "feature");
    let local = dir.path().canonicalize().unwrap().join("engine");
    view.update(cx, HostedView::check_out);
    finish(cx);
    // Renamed here, it still follows her branch.
    super::git(&local, &["branch", "-m", "grace-feature", "review"]);
    reread(cx);
    view.read_with(cx, |view, cx| assert!(view.on_pull_branch(cx)));
    // Checked out again, it is the one used, and no other is made.
    super::git(&local, &["switch", "-q", "main"]);
    reread(cx);
    view.read_with(cx, |view, cx| assert!(!view.on_pull_branch(cx)));
    view.update(cx, HostedView::check_out);
    finish(cx);
    assert_eq!(branch(&dir), "review");
    assert_eq!(super::git(&local, &["rev-parse", "HEAD"]), graces);
    assert_eq!(
        super::git(&local, &["branch", "--format=%(refname:short)"]),
        "main\nreview"
    );
}

#[gpui_kit::test]
fn a_forks_pull_request_says_whether_maintainers_can_push_to_it(cx: &mut TestAppContext) {
    for (allows, says) in [
        (
            true,
            "From grace's fork. Maintainers can push to its branch.",
        ),
        (
            false,
            "From grace's fork. Maintainers can't push to its branch.",
        ),
    ] {
        let fake = Fake::new(KIND);
        fake.change(|world| world.fork = Some(allows));
        let (_workspace, view, cx, _dir) = open_pulls(cx, KIND, &fake.host);
        view.read_with(cx, |view, _| {
            let item = view.selected().cloned().unwrap();
            // Said of every fork's pull request, not only one whose
            // conflicts are being resolved.
            assert_eq!(view.fork_push_note(&item).as_deref(), Some(says));
        });
    }
    // A branch of the repository itself says nothing of forks.
    let fake = Fake::new(KIND);
    let (_workspace, view, cx, _dir) = open_pulls(cx, KIND, &fake.host);
    view.read_with(cx, |view, _| {
        let item = view.selected().cloned().unwrap();
        assert_eq!(view.fork_push_note(&item), None);
    });
}

/// A pull request whose fork the host no longer names (or, on Azure
/// DevOps, names apart from its branch) is still a fork's: the
/// repository's own branch of the same name is neither checked out for
/// it nor offered for deleting once it has merged.
fn a_forks_branch_is_never_the_repositorys_of_that_name(
    cx: &mut TestAppContext,
    kind: ProviderKind,
) {
    let fake = Fake::new(kind);
    fake.change(|world| {
        world.fork = Some(false);
        world.fork_gone = kind != ProviderKind::AzureDevOps;
    });
    let (_workspace, view, cx, dir) = open_pulls(cx, kind, &fake.host);
    let (_fork, upstream, graces) = a_fork(&dir, "feature");
    let local = dir.path().canonicalize().unwrap().join("engine");
    // The repository has a `feature` of its own, which isn't Grace's.
    super::git(&local, &["push", "-q", "origin", "main:feature"]);
    super::git(&local, &["fetch", "-q", "origin"]);
    let own = super::git(&local, &["rev-parse", "origin/feature"]);
    assert_ne!(own, graces);
    if kind == ProviderKind::GitLab {
        super::git(
            &local,
            &[
                "push",
                "-q",
                &upstream.display().to_string(),
                &format!("{graces}:refs/merge-requests/1/head"),
            ],
        );
    }
    view.read_with(cx, |view, _| {
        let pull = view.selected().and_then(|item| item.pull.clone()).unwrap();
        assert!(
            pull.head_fork.is_some(),
            "{kind:?} took it for a branch here"
        );
    });
    view.update(cx, HostedView::check_out);
    finish(cx);
    match kind {
        // The host keeps the pull request's commits under a ref of its
        // own, whatever became of the fork.
        ProviderKind::GitHub | ProviderKind::Gitea | ProviderKind::GitLab => {
            assert_eq!(branch(&dir), "pr-1");
            assert_eq!(super::git(&local, &["rev-parse", "HEAD"]), graces);
        }
        // These publish no such ref: nothing to check out, and never
        // the repository's `feature`.
        ProviderKind::Bitbucket | ProviderKind::AzureDevOps => {
            assert_eq!(branch(&dir), "main");
        }
    }
    // From the repository's own branch, so the worktree is a new one.
    super::git(&local, &["switch", "-q", "main"]);
    reread(cx);
    view.update(cx, HostedView::check_out_in_worktree);
    finish(cx);
    let worktrees = super::git(&local, &["worktree", "list", "--porcelain"]);
    assert!(!worktrees.contains("refs/heads/feature"), "{worktrees}");
    match kind {
        ProviderKind::GitHub | ProviderKind::Gitea | ProviderKind::GitLab => {
            assert_eq!(linked_worktrees(&dir), ["pr-1"], "{worktrees}");
        }
        ProviderKind::Bitbucket | ProviderKind::AzureDevOps => {
            assert_eq!(linked_worktrees(&dir), Vec::<String>::new());
        }
    }
    // A merge's message doesn't name a fork the host doesn't.
    if kind == ProviderKind::Gitea {
        view.update_in(cx, HostedView::toggle_merge_message);
        settle(cx);
        let title = view.read_with(cx, |view, cx| {
            view.merge_message()
                .unwrap()
                .title
                .read(cx)
                .value()
                .to_string()
        });
        assert_eq!(
            title,
            "Merge pull request 'Pull 1' (#1) from feature into main"
        );
        view.update_in(cx, HostedView::toggle_merge_message);
        settle(cx);
    }
    // Merged, the repository's `feature` isn't a leftover of it.
    view.update(cx, HostedView::merge);
    finish(cx);
    assert_eq!(fake.world().state, "merged");
    view.read_with(cx, |view, cx| {
        let item = view.selected().cloned().unwrap();
        assert_eq!(item.state, ItemState::Merged);
        assert_eq!(view.leftover_branch(&item, cx), None);
    });
    assert!(branches(&upstream).contains(&"feature".to_owned()));
    assert_eq!(super::git(&upstream, &["rev-parse", "feature"]), own);
}

#[gpui_kit::test]
fn a_gone_forks_branch_is_never_the_repositorys_on_github(cx: &mut TestAppContext) {
    a_forks_branch_is_never_the_repositorys_of_that_name(cx, ProviderKind::GitHub);
}

#[gpui_kit::test]
fn a_gone_forks_branch_is_never_the_repositorys_on_gitlab(cx: &mut TestAppContext) {
    a_forks_branch_is_never_the_repositorys_of_that_name(cx, ProviderKind::GitLab);
}

#[gpui_kit::test]
fn a_gone_forks_branch_is_never_the_repositorys_on_bitbucket(cx: &mut TestAppContext) {
    a_forks_branch_is_never_the_repositorys_of_that_name(cx, ProviderKind::Bitbucket);
}

#[gpui_kit::test]
fn a_gone_forks_branch_is_never_the_repositorys_on_gitea(cx: &mut TestAppContext) {
    a_forks_branch_is_never_the_repositorys_of_that_name(cx, ProviderKind::Gitea);
}

#[gpui_kit::test]
fn a_forks_branch_is_never_the_repositorys_on_azure_devops(cx: &mut TestAppContext) {
    a_forks_branch_is_never_the_repositorys_of_that_name(cx, ProviderKind::AzureDevOps);
}

/// The merge box's button and note for pull request 1, as it is queued
/// or not.
fn queue(
    view: &gpui_kit::Entity<HostedView>,
    cx: &mut VisualTestContext,
) -> (String, Option<String>) {
    view.read_with(cx, |view, _| view.queue_state(1).expect("a merge queue"))
}

/// Lets the host settle after a change to the queue, then the re-read.
fn requeue(cx: &mut VisualTestContext) {
    settle(cx);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(4));
    settle(cx);
}

#[gpui_kit::test]
fn a_pull_request_joins_the_merge_queue_and_leaves_it(cx: &mut TestAppContext) {
    let fake = Fake::new(KIND);
    fake.change(|world| world.queue = Queue::Empty);
    let (_workspace, view, cx, _dir) = open_pulls(cx, KIND, &fake.host);
    assert_eq!(queue(&view, cx), ("Add to Merge Queue".to_owned(), None));
    view.update(cx, HostedView::enqueue);
    requeue(cx);
    assert_eq!(fake.world().mutations, ["enqueuePullRequest"]);
    // Queued: the box says where it is, and the button takes it out.
    assert_eq!(
        queue(&view, cx),
        (
            "Remove from Queue".to_owned(),
            Some("In the merge queue, #1 in line".to_owned())
        )
    );
    view.read_with(cx, |view, _| assert_eq!(view.action_error(1), None));
    view.update(cx, HostedView::dequeue);
    requeue(cx);
    assert_eq!(
        fake.world().mutations,
        ["enqueuePullRequest", "dequeuePullRequest"]
    );
    assert_eq!(queue(&view, cx), ("Add to Merge Queue".to_owned(), None));
    view.read_with(cx, |view, _| assert_eq!(view.action_error(1), None));
}

#[gpui_kit::test]
fn a_queue_change_the_host_refuses_says_why(cx: &mut TestAppContext) {
    // Somebody else took it out of the queue since it was read.
    let fake = Fake::new(KIND);
    fake.change(|world| world.queue = Queue::At(2));
    let (_workspace, view, cx, _dir) = open_pulls(cx, KIND, &fake.host);
    assert_eq!(
        queue(&view, cx),
        (
            "Remove from Queue".to_owned(),
            Some("In the merge queue, #2 in line".to_owned())
        )
    );
    fake.change(|world| world.queue = Queue::Empty);
    view.update(cx, HostedView::dequeue);
    requeue(cx);
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.action_error(1),
            Some("The pull request is not in the merge queue")
        );
    });
    // And the box shows where the host says it is now, not where it was
    // when the button was pressed.
    assert_eq!(queue(&view, cx), ("Add to Merge Queue".to_owned(), None));
}

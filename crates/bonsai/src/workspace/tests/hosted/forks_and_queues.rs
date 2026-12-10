//! A pull request from a fork, and a base branch with a merge queue, end
//! to end against a fake GitHub: what Check Out leaves here and where a
//! push from it goes, what merging a fork's pull request does to
//! branches, and adding to the queue, the queued state and leaving it.

use bonsai_providers::{ItemState, ProviderKind};
use gpui_kit::{TestAppContext, VisualTestContext};

use super::hosts::{Fake, Queue, api, open_pulls, remote, sign_in};
use super::open_requests::{asked, open_repository_as, settle};
use crate::{
    accounts::{Accounts, accounts_path},
    commands,
    hosted::HostedView,
};

const KIND: ProviderKind = ProviderKind::GitHub;

/// Grace's fork beside the repository in `dir`, with her branch `head`
/// one commit past `main`, reached where GitHub would have it; the
/// repository's own remote has the pull request's ref for it. Returns
/// the fork, the repository's remote, and her commit.
fn a_fork(dir: &tempfile::TempDir, head: &str) -> (std::path::PathBuf, std::path::PathBuf, String) {
    a_fork_at(dir, head, "https://github.com/grace/engine.git")
}

/// [`a_fork`], reached at `url`: where the host says the fork is.
fn a_fork_at(
    dir: &tempfile::TempDir,
    head: &str,
    url: &str,
) -> (std::path::PathBuf, std::path::PathBuf, String) {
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
        &["config", &format!("url.{fork_path}.insteadOf"), url],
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

/// Lets `seconds` pass, with what that starts, and returns how often the
/// host was asked about the merge meanwhile.
fn asks_in(cx: &mut VisualTestContext, fake: &Fake, kind: ProviderKind, seconds: u64) -> usize {
    settle(cx);
    fake.host.take();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(seconds));
    settle(cx);
    merge_asks(cx, fake, kind)
}

/// How often the host was asked about the merge since the last look,
/// once everything started is done.
fn merge_asks(cx: &mut VisualTestContext, fake: &Fake, kind: ProviderKind) -> usize {
    settle(cx);
    let seen = fake.host.take();
    if kind == ProviderKind::GitHub {
        // The one query about the merge, not the one after it about how
        // the queue numbers its places.
        return seen
            .iter()
            .filter(|seen| seen.url().ends_with("/graphql") && seen.sent("mergeStateStatus"))
            .count();
    }
    asked(&seen, api(kind))
        .iter()
        .filter(|asked| asked.trim_end_matches(" 304") == "GET /merge_requests/1")
        .count()
}

/// A pull request in the queue is read again every little while as long
/// as it shows, so the box says where it is now and, once the queue has
/// merged it, that it merged: before, "In the merge queue" stayed until
/// the list was read again.
fn a_queued_pull_request_is_followed_until_the_queue_merges_it(
    cx: &mut TestAppContext,
    kind: ProviderKind,
) {
    let fake = Fake::new(kind);
    fake.change(|world| world.queue = Queue::At(3));
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    cx.update(|window, _| window.activate_window());
    let line = if kind == ProviderKind::GitLab {
        "In the merge train"
    } else {
        "In the merge queue"
    };
    assert_eq!(queue(&view, cx).1, Some(format!("{line}, #3 in line")));
    // It moves up.
    fake.change(|world| world.queue = Queue::At(1));
    assert_eq!(asks_in(cx, &fake, kind, 31), 1);
    assert_eq!(queue(&view, cx).1, Some(format!("{line}, #1 in line")));
    // The queue merges it.
    fake.change(|world| {
        world.state = "merged";
        world.queue = Queue::Empty;
    });
    asks_in(cx, &fake, kind, 31);
    asks_in(cx, &fake, kind, 5);
    view.read_with(cx, |view, _| {
        let item = view.selected().expect("it stays selected");
        assert_eq!((item.number, item.state), (1, ItemState::Merged));
        assert_eq!(view.action_error(1), None);
    });
    // Merged, it isn't asked about any more.
    assert_eq!(asks_in(cx, &fake, kind, 300), 0);
}

#[gpui_kit::test]
fn a_queued_pull_request_is_followed_until_the_queue_merges_it_on_github(cx: &mut TestAppContext) {
    a_queued_pull_request_is_followed_until_the_queue_merges_it(cx, ProviderKind::GitHub);
}

#[gpui_kit::test]
fn a_merge_request_on_a_train_is_followed_until_the_train_merges_it(cx: &mut TestAppContext) {
    a_queued_pull_request_is_followed_until_the_queue_merges_it(cx, ProviderKind::GitLab);
}

#[gpui_kit::test]
fn a_pull_request_out_of_the_queue_is_not_followed(cx: &mut TestAppContext) {
    // The base has a queue, and the pull request isn't in it: nothing
    // to follow.
    let fake = Fake::new(KIND);
    fake.change(|world| world.queue = Queue::Empty);
    let (_workspace, view, cx, _dir) = open_pulls(cx, KIND, &fake.host);
    cx.update(|window, _| window.activate_window());
    assert_eq!(asks_in(cx, &fake, KIND, 120), 0);
    // Added, it is; taken out again, it no longer is.
    view.update(cx, HostedView::enqueue);
    requeue(cx);
    assert_eq!(asks_in(cx, &fake, KIND, 62), 2);
    view.update(cx, HostedView::dequeue);
    requeue(cx);
    assert_eq!(queue(&view, cx), ("Add to Merge Queue".to_owned(), None));
    assert_eq!(asks_in(cx, &fake, KIND, 120), 0);
    // The queue drops it, as when its checks fail there: the box says
    // it's out, and it stays open.
    view.update(cx, HostedView::enqueue);
    requeue(cx);
    fake.change(|world| world.queue = Queue::Empty);
    assert_eq!(asks_in(cx, &fake, KIND, 31), 1);
    assert_eq!(queue(&view, cx), ("Add to Merge Queue".to_owned(), None));
    view.read_with(cx, |view, _| {
        assert_eq!(view.selected().unwrap().state, ItemState::Open);
    });
    assert_eq!(asks_in(cx, &fake, KIND, 120), 0);
}

#[gpui_kit::test]
fn a_queued_pull_request_is_followed_only_while_it_shows(cx: &mut TestAppContext) {
    let fake = Fake::new(KIND);
    fake.change(|world| world.queue = Queue::At(2));
    let (_workspace, view, cx, _dir) = open_pulls(cx, KIND, &fake.host);
    cx.update(|window, _| window.activate_window());
    assert_eq!(asks_in(cx, &fake, KIND, 62), 2);
    // Behind another screen it isn't asked about.
    cx.dispatch_action(commands::ShowChanges);
    assert_eq!(asks_in(cx, &fake, KIND, 300), 0);
    // Shown again, it is asked about at once, having moved up
    // meanwhile, and followed again.
    fake.change(|world| world.queue = Queue::At(1));
    cx.dispatch_action(commands::ShowPullRequests);
    assert_eq!(merge_asks(cx, &fake, KIND), 1);
    assert_eq!(
        queue(&view, cx).1.as_deref(),
        Some("In the merge queue, #1 in line")
    );
    assert_eq!(asks_in(cx, &fake, KIND, 31), 1);
    // Nor once the window has been behind others for half an hour: 59
    // reads in the first half hour, and none in the next.
    cx.deactivate_window();
    assert_eq!(asks_in(cx, &fake, KIND, 30 * 60), 59);
    assert_eq!(asks_in(cx, &fake, KIND, 30 * 60), 0);
    // Back in front, it is asked about again.
    cx.update(|window, _| window.activate_window());
    assert_eq!(merge_asks(cx, &fake, KIND), 1);
    assert_eq!(asks_in(cx, &fake, KIND, 31), 1);
}

#[gpui_kit::test]
fn a_queue_read_that_fails_keeps_the_box_and_is_made_again_later(cx: &mut TestAppContext) {
    let fake = Fake::new(KIND);
    fake.change(|world| world.queue = Queue::At(2));
    let (_workspace, view, cx, _dir) = open_pulls(cx, KIND, &fake.host);
    cx.update(|window, _| window.activate_window());
    let queued = (
        "Remove from Queue".to_owned(),
        Some("In the merge queue, #2 in line".to_owned()),
    );
    assert_eq!(queue(&view, cx), queued);
    // The host fails one read. The box stays as it was: before, a failed
    // read left a plain Merge button, which GitHub refuses on a queue's
    // branch.
    fake.host.fail_once("/graphql");
    assert_eq!(asks_in(cx, &fake, KIND, 31), 1);
    assert_eq!(queue(&view, cx), queued);
    // The next waits twice as long, then all is well again.
    assert_eq!(asks_in(cx, &fake, KIND, 31), 0);
    fake.change(|world| world.queue = Queue::At(1));
    assert_eq!(asks_in(cx, &fake, KIND, 30), 1);
    assert_eq!(
        queue(&view, cx).1.as_deref(),
        Some("In the merge queue, #1 in line")
    );
    assert_eq!(asks_in(cx, &fake, KIND, 31), 1);
}

#[gpui_kit::test]
fn the_box_says_what_the_queue_is_doing_and_when_it_reckons_to_merge(cx: &mut TestAppContext) {
    let fake = Fake::new(KIND);
    fake.change(|world| {
        world.queue = Queue::At(2);
        world.queue_entry = Some(("AWAITING_CHECKS", Some(540)));
    });
    let (_workspace, view, cx, _dir) = open_pulls(cx, KIND, &fake.host);
    cx.update(|window, _| window.activate_window());
    assert_eq!(
        queue(&view, cx).1.as_deref(),
        Some("In the merge queue, #2 in line, waiting for its checks. About 9 minutes to go.")
    );
    fake.change(|world| world.queue_entry = Some(("UNMERGEABLE", None)));
    asks_in(cx, &fake, KIND, 31);
    assert_eq!(
        queue(&view, cx).1.as_deref(),
        Some(
            "In the merge queue, #2 in line, but it can't merge as it is: the queue will drop it."
        )
    );
    // Being merged, it can no longer be taken out.
    fake.change(|world| {
        world.queue = Queue::At(1);
        world.queue_entry = Some(("LOCKED", Some(30)));
    });
    asks_in(cx, &fake, KIND, 31);
    assert_eq!(
        queue(&view, cx).1.as_deref(),
        Some("In the merge queue, #1 in line, being merged now. Under a minute to go.")
    );
}

#[gpui_kit::test]
fn a_merge_request_boards_the_merge_train_and_leaves_it(cx: &mut TestAppContext) {
    let kind = ProviderKind::GitLab;
    let fake = Fake::new(kind);
    fake.change(|world| world.queue = Queue::Empty);
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    assert_eq!(queue(&view, cx), ("Add to Merge Train".to_owned(), None));
    view.update(cx, HostedView::enqueue);
    requeue(cx);
    assert_eq!(fake.world().mutations, ["board"]);
    assert_eq!(
        queue(&view, cx),
        (
            "Remove from Train".to_owned(),
            Some("In the merge train, #1 in line".to_owned())
        )
    );
    view.read_with(cx, |view, _| assert_eq!(view.action_error(1), None));
    view.update(cx, HostedView::dequeue);
    requeue(cx);
    assert_eq!(fake.world().mutations, ["board", "leave"]);
    assert_eq!(queue(&view, cx), ("Add to Merge Train".to_owned(), None));
    view.read_with(cx, |view, _| assert_eq!(view.action_error(1), None));
    // A project without trains merges as ever.
    let fake = Fake::new(kind);
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    view.read_with(cx, |view, _| assert_eq!(view.queue_state(1), None));
}

#[gpui_kit::test]
fn a_merge_request_set_to_board_once_its_pipeline_passes_shows_as_boarding(
    cx: &mut TestAppContext,
) {
    let kind = ProviderKind::GitLab;
    let fake = Fake::new(kind);
    fake.change(|world| {
        world.queue = Queue::Empty;
        world.lint = "pending";
    });
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    let auto_merge = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| {
            view.selected()
                .and_then(|item| item.pull.as_ref())
                .is_some_and(|pull| pull.auto_merge)
        })
    };
    assert_eq!(queue(&view, cx), ("Add to Merge Train".to_owned(), None));
    assert!(!auto_merge(cx));
    // Its pipeline is running: refused now, and asked to board once it
    // passes, which GitLab accepts with 202. Its car isn't on the train
    // yet: before, it read as off the train, with nothing to say it
    // would board, nor a way to take it back.
    view.update(cx, HostedView::enqueue);
    requeue(cx);
    assert_eq!(fake.world().mutations, ["board when its pipeline passes"]);
    assert_eq!(fake.world().queue, Queue::Boarding);
    assert_eq!(
        queue(&view, cx),
        (
            "Remove from Train".to_owned(),
            Some("Boards the merge train once its checks pass".to_owned())
        )
    );
    view.read_with(cx, |view, _| assert_eq!(view.action_error(1), None));
    // The merge request is read again: it is set to merge, as GitLab
    // says. Before, it said it wasn't until something else read it.
    assert!(auto_merge(cx));
    // Taken back off: GitLab cancels its auto-merge.
    view.update(cx, HostedView::dequeue);
    requeue(cx);
    assert_eq!(
        fake.world().mutations,
        ["board when its pipeline passes", "leave"]
    );
    assert_eq!(queue(&view, cx), ("Add to Merge Train".to_owned(), None));
    view.read_with(cx, |view, _| assert_eq!(view.action_error(1), None));
    assert!(!auto_merge(cx));
}

#[gpui_kit::test]
fn a_failed_read_doesnt_say_the_branch_has_no_train(cx: &mut TestAppContext) {
    let kind = ProviderKind::GitLab;
    let fake = Fake::new(kind);
    fake.change(|world| world.queue = Queue::Empty);
    // The project's settings, which say whether it has trains, can't be
    // read for a while.
    fake.host.fail("/projects/ada%2Fengine", 20, 503, &[]);
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    fake.host.recover();
    // As it was set up: its car off the train.
    fake.change(|_| {});
    let item = view.read_with(cx, |view, _| view.selected().cloned().unwrap());
    // Asked again, the answer slow to come: the merge still waits for
    // it. Before, the failed read was taken for a branch without a
    // train, and a plain merge would have jumped it.
    let answer = fake.host.hold_once("/merge_requests/1");
    view.update(cx, |view, cx| view.select(1, cx));
    settle(cx);
    view.read_with(cx, |view, _| assert!(view.merge_waits_for_host(&item)));
    answer.send(()).unwrap();
    settle(cx);
    assert_eq!(queue(&view, cx), ("Add to Merge Train".to_owned(), None));
}

#[gpui_kit::test]
fn a_merge_asked_for_before_the_host_said_goes_once_it_has(cx: &mut TestAppContext) {
    // The branch has no queue, and the host is slow to say so.
    let fake = Fake::new(KIND);
    let answer = fake.host.hold_once("/graphql");
    let (_workspace, view, cx, _dir) = open_pulls(cx, KIND, &fake.host);
    let item = view.read_with(cx, |view, _| view.selected().cloned().unwrap());
    view.read_with(cx, |view, _| assert!(view.merge_waits_for_host(&item)));
    view.update(cx, HostedView::merge);
    settle(cx);
    assert_eq!(fake.world().state, "open");
    // Once it has said a plain merge may go, it goes. Before, the click
    // was lost.
    answer.send(()).unwrap();
    finish(cx);
    assert_eq!(fake.world().state, "merged");
    view.read_with(cx, |view, _| assert_eq!(view.action_error(1), None));
}

#[gpui_kit::test]
fn a_pull_request_merged_elsewhere_is_read_again_only_while_that_can_help(cx: &mut TestAppContext) {
    for (status, asks) in [
        // Gone: asking again can't help. Before, it was asked every 30
        // seconds for as long as it showed.
        (404, [0, 0, 0, 0]),
        // The host's trouble: asked again, later each time.
        (500, [0, 1, 0, 0]),
    ] {
        let fake = Fake::new(KIND);
        fake.change(|world| world.queue = Queue::At(1));
        let (_workspace, view, cx, _dir) = open_pulls(cx, KIND, &fake.host);
        assert_eq!(
            queue(&view, cx),
            (
                "Remove from Queue".to_owned(),
                Some("In the merge queue, #1 in line".to_owned())
            )
        );
        // The queue merges it, and the pull request can't be read.
        fake.host.fail("/pulls/1", 100, status, &[]);
        fake.change(|world| world.state = "merged");
        assert_eq!(
            asks_in(cx, &fake, KIND, 31),
            1,
            "{status}: the queue's read"
        );
        let later: Vec<usize> = (0..4).map(|_| asks_in(cx, &fake, KIND, 31)).collect();
        assert_eq!(later, asks, "{status}");
    }
}

#[gpui_kit::test]
fn what_another_sign_in_said_of_a_branchs_queue_is_forgotten(cx: &mut TestAppContext) {
    let fake = Fake::new(KIND);
    let mut kept = None;
    let (workspace, cx, dir) = open_repository_as(
        cx,
        remote(KIND),
        |root, store| {
            sign_in(KIND, root, store);
            kept = Some(store.clone());
        },
        &fake.host,
    );
    let store = kept.unwrap();
    cx.dispatch_action(commands::ShowPullRequests);
    settle(cx);
    let view = workspace.read_with(cx, |w, _| w.hosted_view()).unwrap();
    // Read: `main` has no queue.
    let item = view.read_with(cx, |view, _| view.selected().cloned().unwrap());
    view.read_with(cx, |view, _| assert!(!view.merge_waits_for_host(&item)));
    // Signed out and in again, to an account that sees a queue there.
    let root = dir.path().canonicalize().unwrap();
    let mut accounts = Accounts::load(accounts_path(&root), store.clone());
    let key = accounts.list()[0].key();
    accounts.remove(&key).unwrap();
    view.update(cx, HostedView::activate);
    settle(cx);
    fake.change(|world| world.queue = Queue::Empty);
    sign_in(KIND, &root, &store);
    fake.host.take();
    let answer = fake.host.hold_once("/graphql");
    view.update(cx, HostedView::activate);
    settle(cx);
    view.update(cx, |view, cx| view.select(1, cx));
    settle(cx);
    // What is held is this sign-in's read of the merge, and it is the
    // only GraphQL asked. Before, the page asking to sign in, read up
    // to two seconds before, could still cover the list: nothing was
    // asked, and the answer let go below was to no request.
    let graphql: Vec<_> = fake
        .host
        .take()
        .into_iter()
        .filter(|seen| seen.url().ends_with("/graphql"))
        .collect();
    assert_eq!(graphql.len(), 1, "{graphql:?}");
    assert!(graphql[0].sent("isMergeQueueEnabled"));
    // The merge waits for this sign-in's answer. Before, what was said
    // before signing out held, and a plain merge would have gone to a
    // queue's branch.
    let item = view.read_with(cx, |view, _| view.selected().cloned().unwrap());
    view.read_with(cx, |view, _| {
        assert!(view.merge_waits_for_host(&item));
        assert_eq!(view.waiting_merge_label(&item), None);
    });
    answer.send(()).unwrap();
    settle(cx);
    assert_eq!(queue(&view, cx), ("Add to Merge Queue".to_owned(), None));
}

#[gpui_kit::test]
fn merging_waits_until_the_host_has_said_whether_the_branch_has_a_queue(cx: &mut TestAppContext) {
    let fake = Fake::new(KIND);
    fake.change(|world| world.queue = Queue::Empty);
    // The host is slow to say what stands before the merge.
    let answer = fake.host.hold_once("/graphql");
    let (_workspace, view, cx, _dir) = open_pulls(cx, KIND, &fake.host);
    let item = view.read_with(cx, |view, _| view.selected().cloned().unwrap());
    view.read_with(cx, |view, _| {
        assert_eq!(view.merge_readiness(1), None);
        assert!(view.merge_waits_for_host(&item));
        // Nothing said yet of this base: the button doesn't claim a
        // queue.
        assert_eq!(view.waiting_merge_label(&item), None);
    });
    // Merging meanwhile sends nothing: before, the plain merge went out,
    // and GitHub refused it on a queue's branch.
    fake.host.take();
    view.update(cx, HostedView::merge);
    settle(cx);
    assert_eq!(
        asked(&fake.host.take(), api(KIND))
            .iter()
            .filter(|asked| asked.starts_with("POST "))
            .collect::<Vec<_>>(),
        Vec::<&String>::new()
    );
    assert_eq!(fake.world().state, "open");
    // Answered: the queue's button, and the merge asked for meanwhile
    // doesn't go, and says why.
    answer.send(()).unwrap();
    settle(cx);
    view.read_with(cx, |view, _| assert!(!view.merge_waits_for_host(&item)));
    assert_eq!(queue(&view, cx), ("Add to Merge Queue".to_owned(), None));
    assert_eq!(fake.world().state, "open");
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.action_error(1),
            Some(
                "This branch merges through its merge queue: it wasn't merged. Add it to the queue instead."
            )
        );
    });
    // Selected again, the base is known to have a queue while the host
    // is asked again, and the button says so.
    let answer = fake.host.hold_once("/graphql");
    view.update(cx, |view, cx| view.select(1, cx));
    settle(cx);
    view.read_with(cx, |view, _| {
        assert!(view.merge_waits_for_host(&item));
        assert_eq!(view.waiting_merge_label(&item), Some("Add to Merge Queue"));
    });
    answer.send(()).unwrap();
    settle(cx);
    view.read_with(cx, |view, _| assert!(!view.merge_waits_for_host(&item)));
}

#[gpui_kit::test]
fn a_branch_known_to_have_no_queue_merges_without_waiting(cx: &mut TestAppContext) {
    let fake = Fake::new(KIND);
    let (_workspace, view, cx, _dir) = open_pulls(cx, KIND, &fake.host);
    let item = view.read_with(cx, |view, _| view.selected().cloned().unwrap());
    view.read_with(cx, |view, _| assert!(!view.merge_waits_for_host(&item)));
    // Asked again, as on selecting it: the host has said `main` has no
    // queue, so merging doesn't wait for it to say so again.
    let _answer = fake.host.hold_once("/graphql");
    view.update(cx, |view, cx| view.select(1, cx));
    settle(cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.merge_readiness(1), None);
        assert!(!view.merge_waits_for_host(&item));
    });
    view.update(cx, HostedView::merge);
    finish(cx);
    assert_eq!(fake.world().state, "merged");
    // A host that couldn't say doesn't hold the merge back either.
    let fake = Fake::new(KIND);
    fake.host.fail("/graphql", 100, 500, &[]);
    let (_workspace, view, cx, _dir) = open_pulls(cx, KIND, &fake.host);
    view.read_with(cx, |view, _| {
        let item = view.selected().cloned().unwrap();
        assert!(!view.merge_waits_for_host(&item));
    });
    // Nor one without merge queues at all, while it is asked.
    let fake = Fake::new(ProviderKind::Gitea);
    let _answer = fake.host.hold_once("/pulls/1");
    let (_workspace, view, cx, _dir) = open_pulls(cx, ProviderKind::Gitea, &fake.host);
    view.read_with(cx, |view, _| {
        let item = view.selected().cloned().unwrap();
        assert!(!view.merge_waits_for_host(&item));
    });
}

/// Where `kind`'s fake says Grace's fork is, and what its remote and the
/// branch for its `feature` are called here.
fn fork_of(kind: ProviderKind) -> (&'static str, &'static str, &'static str) {
    match kind {
        ProviderKind::Bitbucket => (
            "https://bitbucket.org/grace/engine.git",
            "grace",
            "grace-feature",
        ),
        ProviderKind::AzureDevOps => (
            "https://fabrikam@dev.azure.com/fabrikam/Fiber/_git/engine-fork",
            "engine-fork",
            "engine-fork-feature",
        ),
        other => panic!("{other:?} has a ref for a fork's pull request"),
    }
}

/// Bitbucket and Azure DevOps publish no ref for a pull request, so one
/// from a fork couldn't be checked out at all: Check Out was off. It is
/// fetched from the fork itself, on a branch that follows the fork's, as
/// on GitHub.
fn a_forks_pull_request_checks_out_from_the_fork_itself(
    cx: &mut TestAppContext,
    kind: ProviderKind,
) {
    let (url, remote, local_branch) = fork_of(kind);
    let fake = Fake::new(kind);
    fake.change(|world| world.fork = Some(true));
    let (_workspace, view, cx, dir) = open_pulls(cx, kind, &fake.host);
    let (fork, upstream, graces) = a_fork_at(&dir, "feature", url);
    let local = dir.path().canonicalize().unwrap().join("engine");
    view.read_with(cx, |view, _| {
        let item = view.selected().cloned().unwrap();
        assert!(item.pull.as_ref().unwrap().head_fork.is_some());
        assert_eq!(view.action_error(1), None);
    });
    view.update(cx, HostedView::check_out);
    finish(cx);
    view.read_with(cx, |view, _| assert_eq!(view.action_error(1), None));
    assert_eq!(super::git(&local, &["rev-parse", "HEAD"]), graces);
    assert_eq!(branch(&dir), local_branch);
    assert_eq!(
        super::git(&local, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
        format!("{remote}/feature")
    );
    assert_eq!(
        super::git(&local, &["config", &format!("remote.{remote}.url")]),
        url,
        "the remote is the fork's, as the host gave it"
    );
    // A fix pushed from it goes to her branch, not to the repository.
    super::git(&local, &["commit", "-q", "--allow-empty", "-m", "A fix"]);
    let fix = super::git(&local, &["rev-parse", "HEAD"]);
    cx.dispatch_action(commands::Push);
    finish(cx);
    assert_eq!(super::git(&fork, &["rev-parse", "feature"]), fix);
    assert_eq!(branches(&upstream), ["main"]);
    // In a worktree too, from the repository's own branch.
    super::git(&local, &["switch", "-q", "main"]);
    super::git(&local, &["branch", "-q", "-D", local_branch]);
    reread(cx);
    view.update(cx, HostedView::check_out_in_worktree);
    finish(cx);
    assert_eq!(linked_worktrees(&dir), [local_branch]);
    assert_eq!(super::git(&local, &["rev-parse", local_branch]), fix);
    assert_eq!(
        super::git(
            &local,
            &[
                "rev-parse",
                "--abbrev-ref",
                &format!("{local_branch}@{{upstream}}")
            ]
        ),
        format!("{remote}/feature")
    );
}

#[gpui_kit::test]
fn a_forks_pull_request_checks_out_from_the_fork_on_bitbucket(cx: &mut TestAppContext) {
    a_forks_pull_request_checks_out_from_the_fork_itself(cx, ProviderKind::Bitbucket);
}

#[gpui_kit::test]
fn a_forks_pull_request_checks_out_from_the_fork_on_azure_devops(cx: &mut TestAppContext) {
    a_forks_pull_request_checks_out_from_the_fork_itself(cx, ProviderKind::AzureDevOps);
}

/// With no ref of the host's to fall back on, a fork that can't be
/// fetched says so, and leaves nothing behind.
fn a_fork_that_cant_be_fetched_says_so(cx: &mut TestAppContext, kind: ProviderKind) {
    let (url, _, _) = fork_of(kind);
    let fake = Fake::new(kind);
    fake.change(|world| world.fork = Some(true));
    let (workspace, view, cx, dir) = open_pulls(cx, kind, &fake.host);
    let (fork, _upstream, _graces) = a_fork_at(&dir, "feature", url);
    let local = dir.path().canonicalize().unwrap().join("engine");
    // The fork is private, or gone.
    std::fs::remove_dir_all(&fork).unwrap();
    for worktree in [false, true] {
        if worktree {
            view.update(cx, HostedView::check_out_in_worktree);
        } else {
            view.update(cx, HostedView::check_out);
        }
        finish(cx);
        assert_eq!(branch(&dir), "main");
        assert_eq!(super::git(&local, &["remote"]), "origin");
        assert_eq!(linked_worktrees(&dir), Vec::<String>::new());
        let failed = workspace
            .read_with(cx, |w, _| w.message.as_ref().map(ToString::to_string))
            .expect("the failure shows");
        assert!(
            failed.contains("feature") && failed.contains("fork"),
            "{failed}"
        );
    }
}

#[gpui_kit::test]
fn a_fork_that_cant_be_fetched_says_so_on_bitbucket(cx: &mut TestAppContext) {
    a_fork_that_cant_be_fetched_says_so(cx, ProviderKind::Bitbucket);
}

#[gpui_kit::test]
fn a_fork_that_cant_be_fetched_says_so_on_azure_devops(cx: &mut TestAppContext) {
    a_fork_that_cant_be_fetched_says_so(cx, ProviderKind::AzureDevOps);
}

#[gpui_kit::test]
fn a_fork_the_host_cant_place_says_why_it_isnt_checked_out(cx: &mut TestAppContext) {
    // Azure DevOps names the fork, and can't read it: in a project this
    // account can't see, say.
    let kind = ProviderKind::AzureDevOps;
    let fake = Fake::new(kind);
    fake.change(|world| world.fork = Some(false));
    let (_workspace, view, cx, dir) = open_pulls(cx, kind, &fake.host);
    view.update(cx, HostedView::check_out);
    finish(cx);
    assert_eq!(branch(&dir), "main");
    view.read_with(cx, |view, _| {
        let error = view.action_error(1).expect("it says why");
        assert!(error.contains("fork"), "{error}");
    });
    // A fork that is gone has nothing to check out: the buttons are off.
    let kind = ProviderKind::Bitbucket;
    let fake = Fake::new(kind);
    fake.change(|world| {
        world.fork = Some(false);
        world.fork_gone = true;
    });
    let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
    view.read_with(cx, |view, _| {
        let item = view.selected().cloned().unwrap();
        assert!(!view.can_check_out_item(&item));
    });
}

#[gpui_kit::test]
fn a_forks_pull_request_says_whose_fork_it_is_on_bitbucket_and_azure_devops(
    cx: &mut TestAppContext,
) {
    for (kind, says) in [
        (ProviderKind::Bitbucket, "From grace's fork."),
        (ProviderKind::AzureDevOps, "From the fork engine-fork."),
    ] {
        let fake = Fake::new(kind);
        fake.change(|world| world.fork = Some(true));
        let (_workspace, view, cx, _dir) = open_pulls(cx, kind, &fake.host);
        view.read_with(cx, |view, _| {
            let item = view.selected().cloned().unwrap();
            assert_eq!(
                view.fork_push_note(&item).as_deref(),
                Some(says),
                "{kind:?}"
            );
        });
    }
}

use std::path::{Path, PathBuf};

use bonsai_git::{CheckoutBlocker, Git, Head, Repository};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str]) -> String {
    let mut full = vec![
        "-c",
        "user.name=Ada",
        "-c",
        "user.email=ada@example.com",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "tag.gpgsign=false",
    ];
    full.extend_from_slice(args);
    git()
        .run(&git().command(full).cwd(path))
        .unwrap()
        .stdout_lossy()
}

fn commit(root: &Path, file: &str, contents: &str, message: &str) {
    std::fs::write(root.join(file), contents).unwrap();
    run(root, &["add", "--all"]);
    run(root, &["commit", "-qm", message]);
}

fn repo() -> (tempfile::TempDir, Repository) {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    run(dir.path(), &["config", "user.name", "Ada"]);
    run(dir.path(), &["config", "user.email", "ada@example.com"]);
    run(dir.path(), &["config", "commit.gpgsign", "false"]);
    run(dir.path(), &["config", "tag.gpgsign", "false"]);
    commit(dir.path(), "a.txt", "1\n", "base");
    (dir, repository)
}

fn head(repository: &Repository) -> String {
    match repository.snapshot().unwrap().head {
        Head::Branch { name, .. } => name,
        Head::Detached { oid } => format!("detached {}", oid.short()),
    }
}

#[test]
fn creates_renames_and_deletes_branches() {
    let (dir, repository) = repo();
    let root = dir.path();
    repository.create_branch("topic", None, false).unwrap();
    assert_eq!(head(&repository), "main");
    repository
        .create_branch("work", Some("topic"), true)
        .unwrap();
    assert_eq!(head(&repository), "work");
    commit(root, "b.txt", "2\n", "work");

    repository.rename_branch("topic", "renamed").unwrap();
    let names: Vec<String> = repository
        .snapshot()
        .unwrap()
        .branches
        .into_iter()
        .map(|b| b.name)
        .collect();
    assert_eq!(names, ["main", "renamed", "work"]);

    repository.checkout_branch("main").unwrap();
    // `work` has a commit main lacks.
    let error = repository.delete_branch("work", false).unwrap_err();
    assert!(error.is_not_fully_merged(), "{error}");
    repository.delete_branch("work", true).unwrap();
    repository.delete_branch("renamed", false).unwrap();
    assert_eq!(repository.snapshot().unwrap().branches.len(), 1);
    assert!(repository.create_branch("bad name", None, false).is_err());
}

#[test]
fn checkout_reports_changes_that_would_be_overwritten() {
    let (dir, repository) = repo();
    let root = dir.path();
    repository.create_branch("other", None, true).unwrap();
    commit(root, "a.txt", "other\n", "other");
    std::fs::write(root.join("new.txt"), "x").unwrap();
    run(root, &["add", "new.txt"]);
    run(root, &["commit", "-qm", "add new"]);
    repository.checkout_branch("main").unwrap();

    std::fs::write(root.join("a.txt"), "local edit\n").unwrap();
    let error = repository.checkout_branch("other").unwrap_err();
    assert_eq!(
        error.checkout_blocker(),
        Some(CheckoutBlocker::LocalChanges(vec![PathBuf::from("a.txt")]))
    );
    assert_eq!(head(&repository), "main");

    run(root, &["checkout", "--", "a.txt"]);
    std::fs::write(root.join("new.txt"), "untracked").unwrap();
    let error = repository.checkout_branch("other").unwrap_err();
    assert_eq!(
        error.checkout_blocker(),
        Some(CheckoutBlocker::UntrackedFiles(vec![PathBuf::from(
            "new.txt"
        )]))
    );

    // Stashing clears the way, untracked files included.
    std::fs::write(root.join("a.txt"), "local edit\n").unwrap();
    repository.stash_all("Before switching to other").unwrap();
    repository.checkout_branch("other").unwrap();
    assert_eq!(head(&repository), "other");
    assert_eq!(repository.snapshot().unwrap().stashes.len(), 1);
    assert!(
        repository
            .checkout_branch("missing")
            .unwrap_err()
            .checkout_blocker()
            .is_none()
    );

    repository.checkout_detached("main").unwrap();
    assert!(head(&repository).starts_with("detached "));
}

#[test]
fn tracks_remote_branches_and_pushes_tags() {
    let (dir, repository) = repo();
    let root = dir.path();
    let remote = tempfile::tempdir().unwrap();
    run(remote.path(), &["init", "-q", "--bare"]);
    run(
        root,
        &["remote", "add", "origin", remote.path().to_str().unwrap()],
    );
    run(root, &["push", "-q", "origin", "main", "main:shared"]);
    run(root, &["fetch", "-q", "origin"]);

    repository
        .checkout_remote_branch("origin", "shared", "shared")
        .unwrap();
    commit(root, "c.txt", "3\n", "ahead");
    let snapshot = repository.snapshot().unwrap();
    let shared = snapshot
        .branches
        .iter()
        .find(|b| b.name == "shared")
        .unwrap();
    let upstream = shared.upstream.as_ref().unwrap();
    assert_eq!(
        (upstream.name.as_str(), upstream.ahead, upstream.behind),
        ("origin/shared", 1, 0)
    );

    repository
        .set_upstream("main", Some("origin/main"))
        .unwrap();
    repository.set_upstream("shared", None).unwrap();
    let snapshot = repository.snapshot().unwrap();
    let upstream = |name: &str| {
        snapshot
            .branches
            .iter()
            .find(|b| b.name == name)
            .unwrap()
            .upstream
            .clone()
            .map(|u| u.name)
    };
    assert_eq!(upstream("main").as_deref(), Some("origin/main"));
    assert_eq!(upstream("shared"), None);

    repository.create_tag("light", None, None).unwrap();
    repository
        .create_tag("v1", Some("main"), Some("First release\n\nNotes."))
        .unwrap();
    let tags = repository.snapshot().unwrap().tags;
    let kinds: Vec<(&str, bool)> = tags
        .iter()
        .map(|t| (t.name.as_str(), t.annotated))
        .collect();
    assert_eq!(kinds, [("light", false), ("v1", true)]);
    assert_eq!(
        run(root, &["tag", "-l", "--format=%(contents)", "v1"]).trim(),
        "First release\n\nNotes."
    );

    repository.push_tag("origin", "v1").unwrap();
    assert!(run(remote.path(), &["tag", "-l"]).contains("v1"));
    repository.delete_remote_tag("origin", "v1").unwrap();
    assert!(!run(remote.path(), &["tag", "-l"]).contains("v1"));
    assert!(run(root, &["tag", "-l"]).contains("v1"));
    repository.delete_tag("light").unwrap();
    assert_eq!(repository.snapshot().unwrap().tags.len(), 1);
}

#[test]
fn finds_merged_branches_and_ones_whose_upstream_is_gone() {
    use bonsai_git::{StaleBranch, StaleReason};
    let (dir, repository) = repo();
    let root = dir.path();
    let remote = tempfile::tempdir().unwrap();
    run(remote.path(), &["init", "-q", "--bare"]);
    run(
        root,
        &["remote", "add", "origin", &remote.path().to_string_lossy()],
    );

    run(root, &["branch", "done"]);
    run(root, &["switch", "-q", "-c", "gone"]);
    commit(root, "b.txt", "b\n", "gone work");
    run(root, &["push", "-q", "-u", "origin", "gone"]);
    run(root, &["switch", "-q", "-c", "wip", "main"]);
    commit(root, "c.txt", "c\n", "wip work");
    run(root, &["switch", "-q", "main"]);
    run(remote.path(), &["branch", "-D", "gone"]);
    run(root, &["fetch", "-q", "--prune", "origin"]);

    assert_eq!(
        repository.stale_branches("main").unwrap(),
        [
            StaleBranch {
                name: "done".into(),
                reason: StaleReason::Merged,
                into: Some("main".into()),
            },
            StaleBranch {
                name: "gone".into(),
                reason: StaleReason::UpstreamGone,
                into: None,
            },
        ]
    );
}

#[test]
fn branch_descriptions_show_in_the_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let git = Git::locate(None).unwrap();
    let repository = Repository::init(&git, root, Some("main")).unwrap();
    let run = |args: &[&str]| {
        let mut all = vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
        ];
        all.extend_from_slice(args);
        git.run(&git.command(all).cwd(root)).unwrap();
    };
    run(&["commit", "-q", "--allow-empty", "-m", "base"]);
    run(&["branch", "feature/login"]);

    repository
        .set_branch_description("feature/login", "Sign in with GitHub\n\nBehind a flag.\n")
        .unwrap();
    let snapshot = repository.snapshot().unwrap();
    assert_eq!(
        snapshot
            .descriptions
            .get("feature/login")
            .map(String::as_str),
        Some("Sign in with GitHub\n\nBehind a flag.")
    );
    assert_eq!(snapshot.remotes, []);

    repository
        .set_branch_description("feature/login", "  ")
        .unwrap();
    // Removing a description that's already gone is fine too.
    repository
        .set_branch_description("feature/login", "")
        .unwrap();
    assert_eq!(
        repository.snapshot().unwrap().descriptions,
        std::collections::BTreeMap::new()
    );
}

#[test]
fn creates_branches_with_no_history() {
    let (dir, repository) = repo();
    let root = dir.path();
    commit(root, "b.txt", "2\n", "second");
    std::fs::write(root.join("loose.txt"), "untracked\n").unwrap();

    // Empty: no files, no commits; untracked files stay.
    repository.create_orphan_branch("pages", false).unwrap();
    assert_eq!(head(&repository), "pages");
    assert!(repository.head_is_unborn().unwrap());
    assert!(!root.join("a.txt").exists());
    assert!(root.join("loose.txt").exists());
    assert_eq!(run(root, &["ls-files"]), "");
    commit(root, "index.html", "hi\n", "pages");
    assert_eq!(run(root, &["rev-list", "--count", "HEAD"]).trim(), "1");

    // Empty refuses changes it would lose.
    run(root, &["switch", "-q", "main"]);
    std::fs::write(root.join("a.txt"), "changed\n").unwrap();
    assert!(repository.create_orphan_branch("other", false).is_err());
    assert_eq!(head(&repository), "main");

    // Files only: HEAD's files staged, the changes left as they are.
    repository.create_orphan_branch("fresh", true).unwrap();
    assert_eq!(head(&repository), "fresh");
    assert!(repository.head_is_unborn().unwrap());
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "changed\n"
    );
    run(root, &["add", "a.txt"]);
    run(root, &["commit", "-qm", "fresh start"]);
    assert_eq!(run(root, &["rev-list", "--count", "HEAD"]).trim(), "1");
    assert_eq!(run(root, &["ls-files"]), "a.txt\nb.txt\n");

    // A name that's taken is refused.
    assert!(repository.create_orphan_branch("main", true).is_err());

    // Not while a bisect (or merge, rebase…) is in progress.
    run(root, &["commit", "-qm", "again", "--allow-empty"]);
    run(root, &["bisect", "start"]);
    assert!(repository.create_orphan_branch("during", true).is_err());
    run(root, &["bisect", "reset"]);
}

#[test]
fn fast_forwards_a_branch_without_switching() {
    let (dir, repository) = repo();
    let root = dir.path();
    run(root, &["branch", "--track", "old", "main"]);
    commit(root, "a.txt", "2\n", "second");
    commit(root, "a.txt", "3\n", "third");
    let rev = |spec: &str| run(root, &["rev-parse", spec]).trim().to_owned();

    repository.fast_forward_branch("old").unwrap();
    assert_eq!(rev("old"), rev("main"));
    assert_eq!(head(&repository), "main");
    assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "3\n");
    let log = run(root, &["reflog", "-1", "--format=%gs", "refs/heads/old"]);
    assert_eq!(log.trim(), "bonsai: fast-forward to main");
    let error = repository
        .fast_forward_branch("old")
        .unwrap_err()
        .to_string();
    assert!(error.contains("already up to date"), "{error}");

    // Diverged: refused, and left alone.
    let tree = rev("old^{tree}");
    let own = run(root, &["commit-tree", &tree, "-p", "old", "-m", "own work"]);
    run(root, &["update-ref", "refs/heads/old", own.trim()]);
    commit(root, "a.txt", "4\n", "fourth");
    let error = repository
        .fast_forward_branch("old")
        .unwrap_err()
        .to_string();
    assert!(error.contains("can't just move forward"), "{error}");
    assert_eq!(rev("old"), own.trim());

    let error = repository
        .fast_forward_branch("main")
        .unwrap_err()
        .to_string();
    assert!(error.contains("doesn't track"), "{error}");
}

#[test]
fn leaves_a_branch_in_use_elsewhere_alone() {
    let (dir, repository) = repo();
    let root = dir.path();
    run(root, &["branch", "--track", "old", "main"]);
    run(root, &["branch", "--track", "rebasing", "main"]);
    commit(root, "a.txt", "2\n", "second");
    let rev = |spec: &str| run(root, &["rev-parse", spec]).trim().to_owned();

    // Checked out in a linked worktree.
    let elsewhere = dir.path().join("..").join(format!(
        "{}-old",
        dir.path().file_name().unwrap().to_string_lossy()
    ));
    run(
        root,
        &["worktree", "add", "-q", elsewhere.to_str().unwrap(), "old"],
    );
    let error = repository
        .fast_forward_branch("old")
        .unwrap_err()
        .to_string();
    assert!(error.contains("checked out in"), "{error}");
    run(
        root,
        &["worktree", "remove", "--force", elsewhere.to_str().unwrap()],
    );

    // Mid-rebase in this worktree, which Git shows as detached.
    let before = rev("rebasing");
    run(root, &["switch", "-q", "rebasing"]);
    commit(root, "b.txt", "mine\n", "mine");
    let mine = rev("rebasing");
    run(
        root,
        &[
            "-c",
            "sequence.editor=perl -pi -e s/^pick/edit/",
            "rebase",
            "-q",
            "-i",
            "main",
        ],
    );
    let error = repository
        .fast_forward_branch("rebasing")
        .unwrap_err()
        .to_string();
    assert!(error.contains("being rebased"), "{error}");
    assert_eq!(rev("refs/heads/rebasing"), mine);
    assert_ne!(mine, before);
    run(root, &["rebase", "--abort"]);
}

#[test]
fn finds_branches_whose_changes_were_squash_merged() {
    use bonsai_git::{StaleBranch, StaleReason};
    let (dir, repository) = repo();
    let root = dir.path();
    run(root, &["switch", "-q", "-c", "squashed"]);
    commit(root, "b.txt", "b\n", "first");
    commit(root, "b.txt", "b\nmore\n", "second");
    run(root, &["switch", "-q", "-c", "unmerged", "main"]);
    commit(root, "c.txt", "c\n", "not landed");
    run(root, &["switch", "-q", "-c", "reverted", "main"]);
    commit(root, "e.txt", "e\n", "landed then reverted");
    run(root, &["switch", "-q", "main"]);
    run(root, &["merge", "-q", "--squash", "squashed"]);
    run(root, &["commit", "-q", "-m", "Squash of squashed"]);
    run(root, &["merge", "-q", "--squash", "reverted"]);
    run(root, &["commit", "-q", "-m", "Squash of reverted"]);
    run(root, &["revert", "--no-edit", "HEAD"]);
    // main changes the squashed lines again, so only the patch matches.
    commit(root, "b.txt", "b\nmore\nlater\n", "later");
    run(root, &["switch", "-q", "-c", "rebased", "main"]);
    commit(root, "a.txt", "1\n2\n", "a two");
    run(root, &["switch", "-q", "main"]);
    commit(root, "d.txt", "d\n", "unrelated");
    // Like a rebase merge on the remote: the same change, another commit.
    run(root, &["cherry-pick", "rebased"]);
    commit(root, "a.txt", "0\n1\n2\n", "edit the top of a");

    assert_eq!(
        repository.stale_branches("main").unwrap(),
        [
            StaleBranch {
                name: "rebased".into(),
                reason: StaleReason::ChangesInBase,
                into: Some("main".into()),
            },
            StaleBranch {
                name: "squashed".into(),
                reason: StaleReason::PatchInBase,
                into: Some("main".into()),
            },
        ]
    );
}

#[test]
fn finds_work_that_landed_only_on_the_upstream() {
    use bonsai_git::{StaleBranch, StaleReason};
    let (dir, repository) = repo();
    let root = dir.path();
    let remote = tempfile::tempdir().unwrap();
    run(remote.path(), &["init", "-q", "--bare"]);
    run(
        root,
        &["remote", "add", "origin", &remote.path().to_string_lossy()],
    );
    run(root, &["push", "-q", "-u", "origin", "main"]);
    run(root, &["switch", "-q", "-c", "topic"]);
    commit(root, "t.txt", "t\n", "topic");
    run(root, &["switch", "-q", "-c", "landed", "main"]);
    commit(root, "l.txt", "l\n", "landed");
    // The pull requests merge on the remote; local main stays behind.
    run(root, &["switch", "-q", "--detach", "main"]);
    run(root, &["merge", "-q", "--squash", "topic"]);
    run(root, &["commit", "-q", "-m", "Squash of topic"]);
    run(root, &["merge", "-q", "--no-edit", "landed"]);
    run(root, &["push", "-q", "origin", "HEAD:main"]);
    run(root, &["switch", "-q", "main"]);
    run(root, &["fetch", "-q", "origin"]);

    let stale = repository.stale_branches("main").unwrap();
    assert_eq!(
        stale,
        [
            StaleBranch {
                name: "landed".into(),
                reason: StaleReason::Merged,
                into: Some("origin/main".into()),
            },
            StaleBranch {
                name: "topic".into(),
                reason: StaleReason::ChangesInBase,
                into: Some("origin/main".into()),
            },
        ]
    );
}

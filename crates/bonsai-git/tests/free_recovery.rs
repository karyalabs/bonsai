use std::path::Path;

use bonsai_git::{Git, Repository};

fn git_status(root: &Path, args: &[&str]) -> (bool, String) {
    let mut full = vec![
        "-c",
        "user.name=Ada",
        "-c",
        "user.email=ada@example.com",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "init.defaultBranch=main",
    ];
    full.extend_from_slice(args);
    let git = Git::locate(None).unwrap();
    let output = git.run_unchecked(&git.command(full).cwd(root)).unwrap();
    (
        output.status.success(),
        output.stdout_lossy().trim().to_owned(),
    )
}

fn git(root: &Path, args: &[&str]) -> String {
    let (ok, out) = git_status(root, args);
    assert!(ok, "git {args:?} failed");
    out
}

fn has_object(root: &Path, oid: &str) -> bool {
    git_status(root, &["cat-file", "-e", oid]).0
}

#[test]
fn frees_what_only_recovery_history_holds() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "Start"]);

    // A commit reset away: only the recovery history reaches it.
    std::fs::write(root.join("gone.txt"), "reset away\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "Reset away"]);
    let reset_away = git(root, &["rev-parse", "HEAD"]);
    git(root, &["reset", "-q", "--hard", "HEAD~1"]);

    // A deleted branch, which was checked out once.
    git(root, &["switch", "-qc", "deleted"]);
    std::fs::write(root.join("deleted.txt"), "deleted\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "On a deleted branch"]);
    let deleted = git(root, &["rev-parse", "HEAD"]);
    git(root, &["switch", "-q", "main"]);
    git(root, &["branch", "-qD", "deleted"]);

    // A branch that stays, and the way back to it.
    git(root, &["switch", "-qc", "kept"]);
    std::fs::write(root.join("kept.txt"), "kept\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "Kept"]);
    let kept = git(root, &["rev-parse", "HEAD"]);
    git(root, &["switch", "-q", "main"]);

    // Two stashes: the older one lives only in the stash's reflog.
    std::fs::write(root.join("a.txt"), "first stash\n").unwrap();
    git(root, &["stash", "-q"]);
    std::fs::write(root.join("a.txt"), "second stash\n").unwrap();
    git(root, &["stash", "-q"]);
    let stashes = git(root, &["stash", "list", "--format=%H"]);
    assert_eq!(stashes.lines().count(), 2);

    // A commit made in another worktree and reset away there.
    let other = root.join("other");
    git(
        root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "side",
            other.to_str().unwrap(),
        ],
    );
    std::fs::write(other.join("side.txt"), "side\n").unwrap();
    git(&other, &["add", "."]);
    git(&other, &["commit", "-qm", "Side, reset away"]);
    let side_away = git(&other, &["rev-parse", "HEAD"]);
    git(&other, &["reset", "-q", "--hard", "HEAD~1"]);

    for oid in [&reset_away, &deleted, &side_away] {
        assert!(has_object(root, oid));
    }

    // Recovery entries are timed to the second: let these be older than now.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let repository = Repository::open(&Git::locate(None).unwrap(), root).unwrap();
    repository.free_recovery_history(false).unwrap();

    for oid in [&reset_away, &deleted, &side_away] {
        assert!(!has_object(root, oid), "{oid} should be gone");
    }
    // Branches, both stashes and the way back to a branch stay.
    assert!(has_object(root, &kept));
    assert_eq!(git(root, &["stash", "list", "--format=%H"]), stashes);
    for stash in stashes.lines() {
        assert!(has_object(root, stash));
    }
    assert_eq!(git(root, &["rev-parse", "--abbrev-ref", "@{-1}"]), "kept");
    assert!(git_status(root, &["fsck", "--no-progress"]).0);
}

#[test]
fn keeps_what_settings_ask_to_keep() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "Start"]);
    git(
        root,
        &["config", "gc.refs/heads/*.reflogExpireUnreachable", "never"],
    );
    std::fs::write(root.join("b.txt"), "b\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "Reset away"]);
    let reset_away = git(root, &["rev-parse", "HEAD"]);
    git(root, &["reset", "-q", "--hard", "HEAD~1"]);
    std::thread::sleep(std::time::Duration::from_millis(1100));

    Repository::open(&Git::locate(None).unwrap(), root)
        .unwrap()
        .free_recovery_history(false)
        .unwrap();
    // main's own recovery history still has it.
    assert!(has_object(root, &reset_away));
}

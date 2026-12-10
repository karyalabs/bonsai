use std::path::Path;

use bonsai_git::{Git, Repository, UnpushedBranch, Upstream, WorktreeWork, is_local_url};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn open(path: &Path) -> Repository {
    Repository::open(&Git::locate(None).unwrap(), path).unwrap()
}

/// A clone of a pushed repository whose remote looks like it's elsewhere:
/// its fetch URL is rewritten, so reads stay local.
fn clone_with_remote(base: &Path) -> std::path::PathBuf {
    let origin = base.join("origin.git");
    git(base, &["init", "-q", "--bare", origin.to_str().unwrap()]);
    let mine = base.join("mine");
    git(
        base,
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            mine.to_str().unwrap(),
        ],
    );
    std::fs::write(mine.join("a.txt"), "a\n").unwrap();
    git(&mine, &["add", "."]);
    git(&mine, &["commit", "-qm", "Start"]);
    git(&mine, &["push", "-q", "-u", "origin", "main"]);
    git(
        &mine,
        &[
            "remote",
            "set-url",
            "origin",
            "git@example.com:team/mine.git",
        ],
    );
    mine
}

#[test]
fn tells_remotes_on_this_computer() {
    for url in [
        "/Users/ada/backup.git",
        "../shared",
        "file:///srv/x.git",
        "~/r.git",
        "C/x:y",
        "a.bundle",
    ] {
        assert!(is_local_url(url), "{url}");
    }
    for url in [
        "git@github.com:a/b.git",
        "https://example.com/a.git",
        "ssh://h/x",
        "host:repo",
    ] {
        assert!(!is_local_url(url), "{url}");
    }
}

#[test]
fn finds_what_no_remote_has() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let mine = clone_with_remote(base);
    let repository = open(&mine);
    let found = repository.only_here(None).unwrap();
    assert!(found.is_empty(), "{found:?}");
    assert!(found.last_update.is_some(), "the push updated origin/main");

    // Two commits ahead on main, a branch never pushed off it, one whose
    // remote branch is gone, a tag on a commit no branch has, a stash, a
    // change and a new folder.
    for message in ["One", "Two"] {
        git(&mine, &["commit", "-q", "--allow-empty", "-m", message]);
    }
    git(&mine, &["checkout", "-q", "-b", "idea"]);
    git(&mine, &["commit", "-q", "--allow-empty", "-m", "Three"]);
    git(&mine, &["checkout", "-q", "-b", "merged", "origin/main"]);
    git(&mine, &["commit", "-q", "--allow-empty", "-m", "Merged"]);
    git(
        &mine,
        &["update-ref", "refs/remotes/origin/merged", "HEAD~1"],
    );
    git(&mine, &["branch", "-q", "--set-upstream-to=origin/merged"]);
    git(&mine, &["update-ref", "-d", "refs/remotes/origin/merged"]);
    git(&mine, &["commit", "-q", "--allow-empty", "-m", "Tagged"]);
    git(&mine, &["tag", "v1"]);
    git(&mine, &["reset", "-q", "--hard", "HEAD~1"]);
    git(&mine, &["checkout", "-q", "main"]);
    std::fs::write(mine.join("a.txt"), "stashed\n").unwrap();
    git(&mine, &["stash", "-q"]);
    std::fs::write(mine.join("a.txt"), "changed\n").unwrap();
    std::fs::create_dir_all(mine.join("new/deep")).unwrap();
    std::fs::write(mine.join("new/deep/x.txt"), "x\n").unwrap();
    std::fs::write(mine.join("new/y.txt"), "y\n").unwrap();
    // A worktree with a commit on no branch.
    let linked = base.join("linked");
    git(
        &mine,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            linked.to_str().unwrap(),
        ],
    );
    git(
        &linked,
        &["commit", "-q", "--allow-empty", "-m", "Detached"],
    );
    std::fs::write(linked.join("b.txt"), "b\n").unwrap();

    let found = repository.only_here(None).unwrap();
    assert!(found.has_remote);
    assert_eq!(
        found.branches,
        [
            UnpushedBranch {
                name: "idea".into(),
                commits: 3,
                upstream: Upstream::None
            },
            UnpushedBranch {
                name: "main".into(),
                commits: 2,
                upstream: Upstream::Tracking
            },
            UnpushedBranch {
                name: "merged".into(),
                commits: 1,
                upstream: Upstream::Gone
            },
        ]
    );
    assert_eq!((found.tagged, found.stashes), (1, 1));
    let linked = std::fs::canonicalize(&linked).unwrap();
    let worktrees: Vec<WorktreeWork> = found
        .worktrees
        .iter()
        .map(|work| WorktreeWork {
            path: std::fs::canonicalize(&work.path).unwrap(),
            ..work.clone()
        })
        .collect();
    assert_eq!(
        worktrees,
        [
            WorktreeWork {
                path: std::fs::canonicalize(&mine).unwrap(),
                detached: 0,
                changed: 1,
                untracked: 1,
                error: None,
            },
            WorktreeWork {
                path: linked,
                detached: 1,
                changed: 0,
                untracked: 1,
                error: None,
            },
        ]
    );
}

#[test]
fn a_remote_on_this_computer_or_none_keeps_everything_here() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let mine = clone_with_remote(base);
    git(
        &mine,
        &[
            "remote",
            "set-url",
            "origin",
            base.join("origin.git").to_str().unwrap(),
        ],
    );
    let found = open(&mine).only_here(None).unwrap();
    assert!(!found.has_remote);
    assert_eq!(found.local_remotes, ["origin"]);
    assert!(!found.is_empty());

    let alone = base.join("alone");
    git(base, &["init", "-q", alone.to_str().unwrap()]);
    let found = open(&alone).only_here(None).unwrap();
    assert!(!found.has_remote && found.local_remotes.is_empty());
    assert_eq!(found.last_update, None);
}

#[test]
fn reads_a_bare_repository() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let mine = clone_with_remote(base);
    let mirror = base.join("mirror.git");
    git(
        base,
        &[
            "clone",
            "-q",
            "--bare",
            mine.to_str().unwrap(),
            mirror.to_str().unwrap(),
        ],
    );
    let found = open(&mirror).only_here(None).unwrap();
    assert_eq!(found.worktrees, []);
    assert!(!found.has_remote, "its remote is a folder here");
    // With a remote elsewhere but no remote branches, what it has can't
    // be told.
    git(
        &mirror,
        &[
            "remote",
            "set-url",
            "origin",
            "git@example.com:team/mine.git",
        ],
    );
    let found = open(&mirror).only_here(None).unwrap();
    assert!(found.has_remote);
    assert_eq!(found.unfetched, ["origin"]);
    assert_eq!(found.branches, []);
    assert!(!found.is_empty());
}

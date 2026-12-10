use std::path::Path;

use bonsai_git::{Git, Repository, UnpushedBranch};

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

#[test]
fn finds_what_no_remote_has() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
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
    let repository = Repository::open(&Git::locate(None).unwrap(), &mine).unwrap();
    let found = repository.only_here(None).unwrap();
    assert!(found.is_empty(), "{found:?}");
    assert!(found.last_fetch.is_none());

    // Two commits ahead on main, a branch never pushed, a stash, a change
    // and a new file.
    for message in ["One", "Two"] {
        git(&mine, &["commit", "-q", "--allow-empty", "-m", message]);
    }
    git(&mine, &["branch", "spike"]);
    git(&mine, &["checkout", "-q", "-b", "idea"]);
    git(&mine, &["commit", "-q", "--allow-empty", "-m", "Three"]);
    git(&mine, &["checkout", "-q", "main"]);
    std::fs::write(mine.join("a.txt"), "stashed\n").unwrap();
    git(&mine, &["stash", "-q"]);
    std::fs::write(mine.join("a.txt"), "changed\n").unwrap();
    git(&mine, &["mv", "a.txt", "b.txt"]);
    std::fs::write(mine.join("new.txt"), "new\n").unwrap();
    git(&mine, &["fetch", "-q"]);

    let found = repository.only_here(None).unwrap();
    assert!(found.has_remote);
    assert_eq!(
        found.branches,
        [
            UnpushedBranch {
                name: "idea".into(),
                commits: 3,
                no_upstream: true
            },
            UnpushedBranch {
                name: "main".into(),
                commits: 2,
                no_upstream: false
            },
            UnpushedBranch {
                name: "spike".into(),
                commits: 2,
                no_upstream: true
            },
        ]
    );
    assert_eq!(found.commits(), 7);
    assert_eq!((found.stashes, found.changed, found.untracked), (1, 1, 1));
    assert!(found.last_fetch.is_some());
    assert!(!found.is_empty());

    // A repository with no remote has everything only here.
    let alone = base.join("alone");
    git(base, &["init", "-q", alone.to_str().unwrap()]);
    let found = Repository::open(&Git::locate(None).unwrap(), &alone)
        .unwrap()
        .only_here(None)
        .unwrap();
    assert!(!found.has_remote && !found.is_empty());
}

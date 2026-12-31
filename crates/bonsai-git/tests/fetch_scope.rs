use std::path::Path;

use bonsai_git::{Git, Repository};

fn run(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn tracking(dir: &Path) -> Vec<String> {
    run(
        dir,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/remotes/origin/",
        ],
    )
    .lines()
    .map(str::to_owned)
    .collect()
}

#[test]
fn chooses_which_branches_fetch_brings_in() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let origin = base.join("origin");
    run(base, &["init", "-q", "-b", "main", "origin"]);
    run(&origin, &["commit", "-q", "--allow-empty", "-m", "one"]);
    for branch in ["feature", "release/1.0"] {
        run(&origin, &["branch", branch]);
    }
    run(
        base,
        &[
            "clone",
            "-q",
            "--single-branch",
            origin.to_str().unwrap(),
            "clone",
        ],
    );
    let clone = base.join("clone");
    run(
        &clone,
        &[
            "config",
            "--add",
            "remote.origin.fetch",
            "+refs/pull/*/head:refs/pull/*",
        ],
    );
    let git = Git::locate(None).unwrap();
    let repository = Repository::open(&git, &clone).unwrap();

    let scope = repository.fetch_scope("origin").unwrap();
    assert!(!scope.all);
    assert_eq!(scope.chosen, ["main"]);
    assert_eq!(scope.summary(), "Only main");
    assert!(scope.listed_by_remote);
    assert_eq!(scope.available, ["feature", "main", "release/1.0"]);
    assert_eq!(scope.other, ["+refs/pull/*/head:refs/pull/*"]);

    // Widen to everything: the pull request line stays.
    repository
        .set_fetch_branches("origin", None, false)
        .unwrap();
    run(&clone, &["fetch", "-q", "origin"]);
    assert_eq!(
        tracking(&clone),
        [
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/feature",
            "refs/remotes/origin/main",
            "refs/remotes/origin/release/1.0"
        ]
    );
    let scope = repository.fetch_scope("origin").unwrap();
    assert!(scope.all);
    assert_eq!(scope.other, ["+refs/pull/*/head:refs/pull/*"]);

    // Narrow again, removing the copies left out, except main, which
    // the local main follows.
    let chosen = ["feature".to_owned()];
    repository
        .set_fetch_branches("origin", Some(&chosen), true)
        .unwrap();
    assert_eq!(
        tracking(&clone),
        [
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/feature",
            "refs/remotes/origin/main"
        ]
    );
    assert_eq!(
        repository.fetch_scope("origin").unwrap().summary(),
        "Only feature"
    );
    assert!(
        repository
            .set_fetch_branches("origin", Some(&[]), false)
            .is_err()
    );

    // Unreachable: the copies here stand in for the remote's list.
    run(&clone, &["remote", "set-url", "origin", "/nowhere"]);
    let scope = repository.fetch_scope("origin").unwrap();
    assert!(!scope.listed_by_remote);
    assert_eq!(scope.available, ["feature", "main"]);
}

#[test]
fn handles_deleted_branches_followed_copies_and_odd_settings() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let origin = base.join("origin");
    run(base, &["init", "-q", "-b", "main", "origin"]);
    run(&origin, &["commit", "-q", "--allow-empty", "-m", "one"]);
    for branch in ["feature", "old"] {
        run(&origin, &["branch", branch]);
    }
    run(base, &["clone", "-q", origin.to_str().unwrap(), "clone"]);
    let clone = base.join("clone");
    let git = Git::locate(None).unwrap();
    let repository = Repository::open(&git, &clone).unwrap();
    // A remote whose name starts with this one's keeps its copies. Git
    // 2.54 no longer adds one (`git remote add` refuses the name), but
    // repositories that have one keep it, so it's written as Git wrote it.
    run(
        &clone,
        &["config", "remote.origin/fork.url", origin.to_str().unwrap()],
    );
    run(
        &clone,
        &[
            "config",
            "remote.origin/fork.fetch",
            "+refs/heads/*:refs/remotes/origin/fork/*",
        ],
    );
    run(&clone, &["fetch", "-q", "origin/fork"]);

    // A line without "+" is still the standard one.
    run(
        &clone,
        &[
            "config",
            "remote.origin.fetch",
            "refs/heads/*:refs/remotes/origin/*",
        ],
    );
    assert!(repository.fetch_scope("origin").unwrap().all);

    // Pull requests under origin/pr/ belong to their own line.
    std::fs::create_dir_all(origin.join(".git/refs/pull/7")).unwrap();
    run(&origin, &["update-ref", "refs/pull/7/head", "HEAD"]);
    run(
        &clone,
        &[
            "config",
            "--add",
            "remote.origin.fetch",
            "+refs/pull/*/head:refs/remotes/origin/pr/*",
        ],
    );
    run(&clone, &["fetch", "-q", "origin"]);
    // Narrow to old; main's copy is followed, so it stays.
    let chosen = ["old".to_owned()];
    repository
        .set_fetch_branches("origin", Some(&chosen), true)
        .unwrap();
    let copies = tracking(&clone);
    assert!(
        copies.contains(&"refs/remotes/origin/main".to_owned()),
        "{copies:?}"
    );
    assert!(copies.contains(&"refs/remotes/origin/old".to_owned()));
    assert!(copies.contains(&"refs/remotes/origin/pr/7".to_owned()));
    assert!(
        !repository
            .fetch_scope("origin")
            .unwrap()
            .available
            .contains(&"pr/7".to_owned())
    );
    assert!(!copies.contains(&"refs/remotes/origin/feature".to_owned()));
    assert!(
        run(
            &clone,
            &[
                "for-each-ref",
                "--format=%(refname)",
                "refs/remotes/origin/fork/"
            ]
        )
        .contains("refs/remotes/origin/fork/feature")
    );

    // The remote deletes old: it is reported, so it can be left out.
    run(&origin, &["branch", "-D", "old"]);
    let scope = repository.fetch_scope("origin").unwrap();
    assert_eq!(scope.gone, ["old"]);
    assert_eq!(scope.followed, ["main"]);

    // A global fetch line for branches can't be changed here.
    let global = base.join("global");
    std::fs::write(
        &global,
        "[remote \"origin\"]\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n",
    )
    .unwrap();
    run(
        &clone,
        &["config", "include.path", global.to_str().unwrap()],
    );
    assert!(repository.fetch_scope("origin").is_err());
    run(&clone, &["config", "--unset", "include.path"]);

    // Mirrors are refused.
    run(&clone, &["config", "remote.origin/fork.mirror", "true"]);
    assert!(repository.fetch_scope("origin/fork").is_err());
    assert!(
        repository
            .set_fetch_branches("origin/fork", None, false)
            .is_err()
    );
}

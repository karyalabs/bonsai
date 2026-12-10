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

    // Narrow again, removing the copies left out (and HEAD with main).
    let chosen = ["feature".to_owned()];
    repository
        .set_fetch_branches("origin", Some(&chosen), true)
        .unwrap();
    assert_eq!(tracking(&clone), ["refs/remotes/origin/feature"]);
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
    assert_eq!(scope.available, ["feature"]);
}

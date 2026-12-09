//! Copying everything to another remote.

use std::path::Path;

use bonsai_git::{Git, Repository};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(root: &Path, args: &[&str]) -> String {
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
        .run(&git().command(full).cwd(root))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned()
}

#[test]
fn copies_branches_tags_and_remote_only_branches_without_deleting() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.git");
    let new = dir.path().join("new.git");
    let work = dir.path().join("work");
    run(
        dir.path(),
        &["init", "-q", "--bare", "-b", "main", old.to_str().unwrap()],
    );
    run(
        dir.path(),
        &["init", "-q", "--bare", "-b", "main", new.to_str().unwrap()],
    );
    // The old host has main and a branch nobody checked out here.
    let seed = dir.path().join("seed");
    run(
        dir.path(),
        &["clone", "-q", old.to_str().unwrap(), seed.to_str().unwrap()],
    );
    run(&seed, &["commit", "-q", "--allow-empty", "-m", "One"]);
    run(
        &seed,
        &[
            "push",
            "-q",
            "origin",
            "HEAD:main",
            "HEAD:refs/heads/release",
        ],
    );
    run(
        dir.path(),
        &["clone", "-q", old.to_str().unwrap(), work.to_str().unwrap()],
    );
    run(&work, &["commit", "-q", "--allow-empty", "-m", "Two"]);
    run(&work, &["tag", "-a", "v1", "-m", "First"]);
    run(&work, &["branch", "topic"]);
    run(&work, &["remote", "add", "new", new.to_str().unwrap()]);
    // The new host already has a branch of its own, which must survive.
    run(&work, &["push", "-q", "new", "HEAD~1:refs/heads/theirs"]);
    let repository = Repository::open(&git(), &work).unwrap();

    let plan = repository.copy_plan("new", Some("origin"), true).unwrap();
    assert_eq!(plan.branches, ["main", "topic"]);
    assert_eq!(plan.remote_only, ["release"]);
    assert_eq!(plan.tags, ["v1"]);
    assert_eq!(plan.behind, Vec::<String>::new());
    assert_eq!(plan.branch_count(), 3);

    repository
        .copy_to_remote("new", Some("origin"), true, None, None)
        .unwrap();
    let heads = run(&new, &["for-each-ref", "--format=%(refname)"]);
    assert_eq!(
        heads,
        "refs/heads/main\nrefs/heads/release\nrefs/heads/theirs\nrefs/heads/topic\nrefs/tags/v1"
    );
    assert_eq!(
        run(&new, &["rev-parse", "main"]),
        run(&work, &["rev-parse", "main"])
    );

    // A branch that moved on there is left alone, and the copy says so.
    run(&seed, &["commit", "-q", "--allow-empty", "-m", "Elsewhere"]);
    run(
        &seed,
        &[
            "push",
            "-q",
            "-f",
            new.to_str().unwrap(),
            "HEAD:refs/heads/topic",
        ],
    );
    assert!(
        repository
            .copy_to_remote("new", None, false, None, None)
            .is_err()
    );
    assert_eq!(
        run(&new, &["log", "-1", "--format=%s", "topic"]),
        "Elsewhere"
    );

    assert!(repository.copy_plan("nowhere", None, true).is_err());
    assert!(repository.copy_plan("new", Some("new"), true).is_err());
}

#[test]
fn copies_a_branch_the_other_remote_moved_on_as_it_is_there() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.git");
    let new = dir.path().join("new.git");
    let work = dir.path().join("work");
    let seed = dir.path().join("seed");
    run(
        dir.path(),
        &["init", "-q", "--bare", "-b", "main", old.to_str().unwrap()],
    );
    run(
        dir.path(),
        &["init", "-q", "--bare", "-b", "main", new.to_str().unwrap()],
    );
    run(
        dir.path(),
        &["clone", "-q", old.to_str().unwrap(), seed.to_str().unwrap()],
    );
    run(&seed, &["commit", "-q", "--allow-empty", "-m", "One"]);
    run(&seed, &["push", "-q", "origin", "HEAD:main"]);
    run(
        dir.path(),
        &["clone", "-q", old.to_str().unwrap(), work.to_str().unwrap()],
    );
    // The old host moves on after this clone last fetched.
    run(&seed, &["commit", "-q", "--allow-empty", "-m", "Two"]);
    run(&seed, &["push", "-q", "origin", "HEAD:main"]);
    run(&work, &["remote", "add", "new", new.to_str().unwrap()]);
    run(
        &work,
        &[
            "-c",
            "remote.new.mirror=true",
            "config",
            "remote.new.mirror",
            "true",
        ],
    );
    let repository = Repository::open(&git(), &work).unwrap();

    let plan = repository
        .copy_to_remote("new", Some("origin"), true, None, None)
        .unwrap();
    assert_eq!(plan.behind, ["main"]);
    assert_eq!(run(&new, &["log", "-1", "--format=%s", "main"]), "Two");
    // Local main is untouched.
    assert_eq!(run(&work, &["log", "-1", "--format=%s", "main"]), "One");
}

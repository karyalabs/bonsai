use std::path::Path;

use bonsai_git::{Git, ReflogAction, Repository};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str]) -> String {
    git()
        .run(&git().command(args.iter().copied()).cwd(path))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned()
}

#[test]
fn lists_where_head_has_been_and_which_commits_are_lost() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    assert!(repository.reflog(50).unwrap().is_empty(), "no commits yet");
    for args in [
        &["config", "user.name", "Ada Lovelace"][..],
        &["config", "user.email", "ada@example.com"],
        &["commit", "-q", "--allow-empty", "-m", "One"],
        &["commit", "-q", "--allow-empty", "-m", "Two"],
        &["checkout", "-q", "-b", "feature"],
        &["commit", "-q", "--allow-empty", "-m", "Three"],
        &["checkout", "-q", "main"],
        &["branch", "-q", "-D", "feature"],
        &["commit", "-q", "--allow-empty", "-m", "Four"],
        &["reset", "-q", "--hard", "HEAD~1"],
    ] {
        run(root, args);
    }
    let three = run(root, &["rev-parse", "HEAD@{3}"]);
    let four = run(root, &["rev-parse", "HEAD@{1}"]);

    let entries = repository.reflog(50).unwrap();
    assert_eq!(entries.len(), 7);
    assert_eq!(entries[0].action, ReflogAction::Reset);
    assert_eq!(entries[0].describe(), "Reset to HEAD~1");
    assert_eq!(entries[0].summary, "Two");
    assert!(!entries[0].lost);
    assert_eq!(entries[1].oid.as_str(), four);
    assert!(entries[1].lost, "Four is only in the reflog");
    assert_eq!(entries[2].describe(), "Switched from feature to main");
    assert_eq!(entries[3].oid.as_str(), three);
    assert!(entries[3].lost, "its branch was deleted");
    assert_eq!(entries[3].index, 3);
    assert!(entries.iter().all(|e| e.time > 1_600_000_000));

    assert_eq!(repository.reflog(2).unwrap().len(), 2);
}

#[test]
fn finds_what_the_last_pull_brought_in() {
    let dir = tempfile::tempdir().unwrap();
    let upstream = dir.path().join("upstream");
    let repository = Repository::init(&git(), &upstream, Some("main")).unwrap();
    drop(repository);
    for args in [
        &["config", "user.name", "Ada Lovelace"][..],
        &["config", "user.email", "ada@example.com"],
        &["commit", "-q", "--allow-empty", "-m", "One"],
    ] {
        run(&upstream, args);
    }
    let local = dir.path().join("local");
    run(
        dir.path(),
        &["clone", "-q", upstream.to_str().unwrap(), "local"],
    );
    for args in [
        &["config", "user.name", "Ada Lovelace"][..],
        &["config", "user.email", "ada@example.com"],
        &["config", "pull.rebase", "false"],
    ] {
        run(&local, args);
    }
    let repository = Repository::open(&git(), &local).unwrap();
    assert_eq!(
        repository.last_pull().unwrap(),
        None,
        "cloned, never pulled"
    );

    run(&upstream, &["commit", "-q", "--allow-empty", "-m", "Two"]);
    run(&upstream, &["commit", "-q", "--allow-empty", "-m", "Three"]);
    let before = run(&local, &["rev-parse", "HEAD"]);
    run(&local, &["pull", "-q"]);
    let pull = repository.last_pull().unwrap().unwrap();
    assert_eq!(pull.branch, "main");
    assert_eq!(pull.before.as_str(), before);
    assert_eq!(pull.after.as_str(), run(&upstream, &["rev-parse", "HEAD"]));

    // A rebasing pull: what came in is the upstream, not the rebased work.
    run(&local, &["commit", "-q", "--allow-empty", "-m", "Mine"]);
    run(&upstream, &["commit", "-q", "--allow-empty", "-m", "Four"]);
    let before = run(&local, &["rev-parse", "HEAD"]);
    run(&local, &["pull", "-q", "--rebase"]);
    let pull = repository.last_pull().unwrap().unwrap();
    assert_eq!(pull.before.as_str(), before);
    assert_eq!(pull.after.as_str(), run(&upstream, &["rev-parse", "HEAD"]));
    assert_eq!(
        pull.since.as_str(),
        run(&upstream, &["rev-parse", "HEAD~1"])
    );
    // Later commits don't hide it.
    run(&local, &["commit", "-q", "--allow-empty", "-m", "Five"]);
    assert_eq!(
        repository.last_pull().unwrap().unwrap().before.as_str(),
        before
    );
}

#[test]
fn finds_a_pull_finished_by_hand_and_a_merge_pull() {
    let dir = tempfile::tempdir().unwrap();
    let upstream = dir.path().join("upstream");
    drop(Repository::init(&git(), &upstream, Some("main")).unwrap());
    for args in [
        &["config", "user.name", "Ada Lovelace"][..],
        &["config", "user.email", "ada@example.com"],
    ] {
        run(&upstream, args);
    }
    std::fs::write(upstream.join("a.txt"), "base\n").unwrap();
    run(&upstream, &["add", "."]);
    run(&upstream, &["commit", "-qm", "One"]);
    run(
        dir.path(),
        &["clone", "-q", upstream.to_str().unwrap(), "local"],
    );
    let local = dir.path().join("local");
    for args in [
        &["config", "user.name", "Ada Lovelace"][..],
        &["config", "user.email", "ada@example.com"],
    ] {
        run(&local, args);
    }
    let repository = Repository::open(&git(), &local).unwrap();

    // A merge pull: what came in is the merged side, not the merge.
    std::fs::write(upstream.join("b.txt"), "b\n").unwrap();
    run(&upstream, &["add", "."]);
    run(&upstream, &["commit", "-qm", "Two"]);
    std::fs::write(local.join("c.txt"), "c\n").unwrap();
    run(&local, &["add", "."]);
    run(&local, &["commit", "-qm", "Mine"]);
    run(&local, &["pull", "-q", "--no-rebase", "--no-edit"]);
    let pull = repository.last_pull().unwrap().unwrap();
    assert_eq!(pull.after.as_str(), run(&upstream, &["rev-parse", "HEAD"]));
    assert_eq!(
        pull.since.as_str(),
        run(&upstream, &["rev-parse", "HEAD~1"])
    );

    // A rebasing pull that stopped on a conflict and was continued.
    std::fs::write(upstream.join("a.txt"), "upstream\n").unwrap();
    run(&upstream, &["commit", "-qam", "Three"]);
    std::fs::write(local.join("a.txt"), "local\n").unwrap();
    run(&local, &["commit", "-qam", "Clash"]);
    let _ = git().run(&git().command(["pull", "-q", "--rebase"]).cwd(&local));
    std::fs::write(local.join("a.txt"), "both\n").unwrap();
    run(&local, &["add", "a.txt"]);
    git()
        .run(
            &git()
                .command(["rebase", "--continue"])
                .cwd(&local)
                .env("GIT_EDITOR", "true"),
        )
        .unwrap();
    let pull = repository.last_pull().unwrap().unwrap();
    assert_eq!(pull.after.as_str(), run(&upstream, &["rev-parse", "HEAD"]));
}

#[test]
fn lists_recently_used_branches_newest_first() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    assert!(
        repository.recent_branches().unwrap().is_empty(),
        "no moves yet"
    );
    for args in [
        &["config", "user.name", "Ada Lovelace"][..],
        &["config", "user.email", "ada@example.com"],
        &["commit", "-q", "--allow-empty", "-m", "One"],
        &["switch", "-q", "-c", "alpha"],
        &["switch", "-q", "-c", "beta"],
        &["switch", "-q", "main"],
        &["switch", "-q", "alpha"],
    ] {
        run(root, args);
    }
    assert_eq!(
        repository.recent_branches().unwrap(),
        ["alpha", "main", "beta"]
    );
}

#[test]
fn lists_where_a_remote_branch_has_been_across_a_force_push() {
    let dir = tempfile::tempdir().unwrap();
    let upstream = dir.path().join("upstream");
    let clone = dir.path().join("clone");
    std::fs::create_dir(&upstream).unwrap();
    Repository::init(&git(), &upstream, Some("main")).unwrap();
    let identity = [
        &["config", "user.name", "Ada Lovelace"][..],
        &["config", "user.email", "ada@example.com"],
        &["config", "commit.gpgsign", "false"],
    ];
    for args in identity {
        run(&upstream, args);
    }
    run(&upstream, &["commit", "-q", "--allow-empty", "-m", "One"]);
    run(&upstream, &["commit", "-q", "--allow-empty", "-m", "Two"]);
    run(
        dir.path(),
        &[
            "clone",
            "-q",
            upstream.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    let repository = Repository::open(&git(), &clone).unwrap();
    // Someone rewrites the upstream branch, and the clone fetches it.
    run(&upstream, &["reset", "-q", "--hard", "HEAD~1"]);
    run(
        &upstream,
        &["commit", "-q", "--allow-empty", "-m", "Two again"],
    );
    run(&clone, &["fetch", "-q"]);
    run(&clone, &["reset", "-q", "--hard", "origin/main"]);

    let entries = repository
        .reflog_of("refs/remotes/origin/main", 50)
        .unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].describe(), "Fetched after a force push");
    assert_eq!(entries[0].summary, "Two again");
    // The clone recorded no move, so the old Two is the force push's old value.
    assert_eq!(entries[1].describe(), "Where it was before that");
    assert_eq!(entries[1].summary, "Two");
    assert!(entries[1].lost, "the old Two is only in the reflogs");
    let branch = repository.reflog_of("refs/heads/main", 50).unwrap();
    assert_eq!(branch[0].describe(), "Reset to origin/main");
    assert!(repository.reflog_of("main", 50).is_err());
    assert_eq!(repository.reflog_of("refs/heads/none", 50).unwrap(), []);
}

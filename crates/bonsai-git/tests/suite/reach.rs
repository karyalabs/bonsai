//! Which releases and branches contain a commit.

use std::path::Path;

use bonsai_git::{Git, Oid, Repository};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(root: &Path, args: &[&str]) -> String {
    let mut all = vec![
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "tag.gpgsign=false",
    ];
    all.extend_from_slice(args);
    git()
        .run(&git().command(all).cwd(root))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned()
}

fn commit(root: &Path, message: &str) -> Oid {
    std::fs::write(root.join("file"), message).unwrap();
    run(root, &["add", "--all"]);
    run(root, &["commit", "-q", "-m", message]);
    Oid::new(run(root, &["rev-parse", "HEAD"]))
}

#[test]
fn finds_the_first_release_and_branches_with_a_commit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    let first = commit(root, "First");

    let reach = repository.commit_reach(&first).unwrap();
    assert_eq!(reach.branches, ["main"]);
    assert_eq!(reach.first_tag, None);
    assert!(!reach.has_tags);

    run(root, &["tag", "-a", "-m", "One", "v1.0.0"]);
    let second = commit(root, "Second");
    run(root, &["tag", "v1.1.0"]);
    run(root, &["switch", "-q", "-c", "feature"]);
    let third = commit(root, "Third");
    run(root, &["update-ref", "refs/remotes/origin/main", "main"]);
    run(
        root,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );

    let reach = repository.commit_reach(&first).unwrap();
    assert_eq!(reach.first_tag.as_deref(), Some("v1.0.0"));
    assert_eq!(reach.branches, ["feature", "main"]);
    assert_eq!(reach.remote_branches, ["origin/main"]);

    let reach = repository.commit_reach(&second).unwrap();
    assert_eq!(reach.first_tag.as_deref(), Some("v1.1.0"));

    let reach = repository.commit_reach(&third).unwrap();
    assert_eq!(reach.first_tag, None);
    assert!(reach.has_tags);
    assert_eq!(reach.branches, ["feature"]);
    assert_eq!(reach.remote_branches, [] as [String; 0]);
}

#[test]
fn names_the_merge_that_brought_a_commit_into_main() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    let base = commit(root, "Base");
    run(root, &["switch", "-q", "-c", "topic"]);
    let topic_one = commit(root, "Topic one");
    commit(root, "Topic two");
    run(root, &["switch", "-q", "main"]);
    std::fs::write(root.join("other"), "x").unwrap();
    run(root, &["add", "other"]);
    run(root, &["commit", "-q", "-m", "On main"]);
    let on_main = Oid::new(run(root, &["rev-parse", "HEAD"]));
    run(
        root,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-X",
            "theirs",
            "-m",
            "Merge topic",
            "topic",
        ],
    );
    let merge = Oid::new(run(root, &["rev-parse", "HEAD"]));
    commit(root, "After");

    let merged = repository
        .commit_reach(&topic_one)
        .unwrap()
        .merged_in
        .unwrap();
    assert_eq!(merged.merge, merge);
    assert_eq!(merged.summary, "Merge topic");
    assert_eq!(merged.branch, "main");

    // Committed on main itself, before or after a merge.
    assert_eq!(repository.commit_reach(&base).unwrap().merged_in, None);
    assert_eq!(repository.commit_reach(&on_main).unwrap().merged_in, None);
    // Not on main at all yet.
    run(root, &["switch", "-q", "topic"]);
    let unmerged = commit(root, "Topic three");
    run(root, &["switch", "-q", "main"]);
    assert_eq!(repository.commit_reach(&unmerged).unwrap().merged_in, None);
}

#[test]
fn a_nested_merge_names_the_one_on_main() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    commit(root, "Base");
    run(root, &["switch", "-q", "-c", "feature"]);
    commit(root, "Feature");
    run(root, &["switch", "-q", "-c", "sub"]);
    let deep = commit(root, "Deep");
    run(root, &["switch", "-q", "feature"]);
    std::fs::write(root.join("f2"), "x").unwrap();
    run(root, &["add", "f2"]);
    run(root, &["commit", "-q", "-m", "Feature two"]);
    run(
        root,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-X",
            "theirs",
            "-m",
            "Merge sub into feature",
            "sub",
        ],
    );
    run(root, &["switch", "-q", "main"]);
    std::fs::write(root.join("m2"), "x").unwrap();
    run(root, &["add", "m2"]);
    run(root, &["commit", "-q", "-m", "Main two"]);
    run(
        root,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-X",
            "theirs",
            "-m",
            "Merge feature",
            "feature",
        ],
    );
    let outer = Oid::new(run(root, &["rev-parse", "HEAD"]));

    let merged = repository.commit_reach(&deep).unwrap().merged_in.unwrap();
    assert_eq!(merged.merge, outer);
}

fn commit_at(root: &Path, message: &str, date: &str) -> Oid {
    std::fs::write(root.join(message), message).unwrap();
    run(root, &["add", "--all"]);
    let date_arg = format!("--date={date}");
    git()
        .run(
            &git()
                .command([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.com",
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "-q",
                    date_arg.as_str(),
                    "-m",
                    message,
                ])
                .env("GIT_COMMITTER_DATE", date)
                .cwd(root),
        )
        .unwrap();
    Oid::new(run(root, &["rev-parse", "HEAD"]))
}

#[test]
fn skewed_clocks_and_a_tag_named_main_still_find_the_merge() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    commit_at(root, "base", "2020-01-01T00:00:00");
    run(root, &["switch", "-q", "-c", "topic"]);
    let topic = commit_at(root, "topic", "2020-01-02T00:00:00");
    run(root, &["switch", "-q", "main"]);
    commit_at(root, "main-one", "2020-01-03T00:00:00");
    git()
        .run(
            &git()
                .command([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.com",
                    "merge",
                    "-q",
                    "--no-ff",
                    "-m",
                    "Merge topic",
                    "topic",
                ])
                .env("GIT_COMMITTER_DATE", "2030-01-01T00:00:00")
                .cwd(root),
        )
        .unwrap();
    let merge = Oid::new(run(root, &["rev-parse", "HEAD"]));
    // Committed after the merge with an older clock.
    commit_at(root, "skewed", "2019-01-01T00:00:00");
    run(root, &["switch", "-q", "-c", "side"]);
    commit_at(root, "side", "2021-01-01T00:00:00");
    run(root, &["switch", "-q", "main"]);
    commit_at(root, "main-two", "2021-01-02T00:00:00");
    run(
        root,
        &["merge", "-q", "--no-ff", "-m", "Merge side", "side"],
    );
    // A tag named like the branch must not be walked instead.
    run(root, &["tag", "main", "topic"]);

    let merged = repository.commit_reach(&topic).unwrap().merged_in.unwrap();
    assert_eq!(merged.merge, merge);
    assert_eq!(merged.branch, "main");
}

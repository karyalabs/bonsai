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

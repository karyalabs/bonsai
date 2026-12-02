//! What merging one branch into another would meet.

use std::path::Path;

use bonsai_git::{Git, Repository};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(root: &Path, args: &[&str]) {
    let mut all = vec![
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "-c",
        "commit.gpgsign=false",
    ];
    all.extend_from_slice(args);
    git().run(&git().command(all).cwd(root)).unwrap();
}

fn commit(root: &Path, file: &str, text: &str) {
    std::fs::write(root.join(file), text).unwrap();
    run(root, &["add", "--all"]);
    run(root, &["commit", "-q", "-m", text]);
}

#[test]
fn finds_conflicts_and_how_far_behind_a_branch_is() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    commit(root, "a", "one\n");
    commit(root, "b", "one\n");
    run(root, &["branch", "feature"]);
    run(root, &["switch", "-q", "feature"]);
    commit(root, "c", "new\n");

    let clean = repository.merge_preview("main", "feature").unwrap();
    assert_eq!(clean.conflicts, Vec::<String>::new());
    assert_eq!(clean.behind, 0);

    run(root, &["switch", "-q", "main"]);
    commit(root, "a", "two\n");
    let behind = repository.merge_preview("main", "feature").unwrap();
    assert_eq!(behind.conflicts, Vec::<String>::new());
    assert_eq!(behind.behind, 1);

    run(root, &["switch", "-q", "feature"]);
    commit(root, "a", "three\n");
    let conflicted = repository.merge_preview("main", "feature").unwrap();
    assert_eq!(conflicted.conflicts, ["a"]);
    assert_eq!(conflicted.behind, 1);
    // The working tree and branches are as they were.
    assert_eq!(std::fs::read_to_string(root.join("a")).unwrap(), "three\n");

    assert!(repository.merge_preview("main", "missing").is_err());
}

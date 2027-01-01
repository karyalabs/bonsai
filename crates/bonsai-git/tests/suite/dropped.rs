use std::path::Path;

use bonsai_git::{Git, Repository};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn finds_and_restores_dropped_stashes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
    std::fs::write(root.join("a.txt"), "a").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "Start"]);

    std::fs::write(root.join("a.txt"), "first").unwrap();
    git(root, &["stash", "push", "-q", "-m", "first idea"]);
    std::fs::write(root.join("a.txt"), "second").unwrap();
    git(root, &["stash", "push", "-q", "-m", "kept"]);
    std::fs::write(root.join("b.txt"), "b").unwrap();
    git(root, &["stash", "push", "-q", "-u", "-m", "with untracked"]);
    // Drop two; "kept" stays listed. An unreachable ordinary commit is no
    // stash.
    git(root, &["stash", "drop", "-q", "stash@{0}"]);
    git(root, &["stash", "drop", "-q", "stash@{1}"]);
    git(root, &["commit", "-q", "--allow-empty", "-m", "Gone"]);
    git(root, &["reset", "-q", "--hard", "HEAD~1"]);

    let dropped = repository.dropped_stashes().unwrap();
    let messages: Vec<&str> = dropped.iter().map(|s| s.message.as_str()).collect();
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert!(messages.contains(&"On main: first idea"));
    assert!(messages.contains(&"On main: with untracked"));

    let first = dropped
        .iter()
        .find(|s| s.message.ends_with("first idea"))
        .unwrap();
    repository.restore_dropped_stash(first).unwrap();
    assert_eq!(
        git(root, &["stash", "list", "--format=%gs"]),
        "On main: first idea\nOn main: kept\n"
    );
    assert_eq!(repository.dropped_stashes().unwrap().len(), 1);
    assert!(
        repository.restore_dropped_stash(first).is_err(),
        "already listed"
    );

    // A stash an autostash made and applied again isn't offered.
    std::fs::write(root.join("a.txt"), "dirty").unwrap();
    git(root, &["stash", "push", "-q", "-m", "autostash"]);
    git(root, &["stash", "pop", "-q"]);
    assert_eq!(repository.dropped_stashes().unwrap().len(), 1);
}

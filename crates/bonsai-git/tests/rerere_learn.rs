use std::path::Path;

use bonsai_git::{CancelToken, Git, Repository};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str]) -> String {
    git()
        .run(&git().command(args.iter().copied()).cwd(path))
        .unwrap()
        .stdout_lossy()
}

fn run_unchecked(path: &Path, args: &[&str]) {
    git()
        .run_unchecked(&git().command(args.iter().copied()).cwd(path))
        .unwrap();
}

fn write(root: &Path, name: &str, text: &str) {
    std::fs::write(root.join(name), text).unwrap();
}

/// Branches off `main`, changes `file` on both sides, and merges with
/// `resolution` as the committed result.
fn conflicting_merge(root: &Path, branch: &str, file: &str, resolution: &str) {
    write(root, file, "base\n");
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", &format!("base of {file}")]);
    run(root, &["switch", "-qc", branch]);
    write(root, file, &format!("{branch}\n"));
    run(root, &["commit", "-qam", branch]);
    run(root, &["switch", "-q", "main"]);
    write(root, file, &format!("main for {branch}\n"));
    run(root, &["commit", "-qam", &format!("main for {branch}")]);
    run_unchecked(root, &["merge", "-q", branch]);
    write(root, file, resolution);
    run(root, &["add", file]);
    run(root, &["commit", "-qm", &format!("merge {branch}")]);
}

#[test]
fn learns_resolutions_from_past_merges_without_touching_the_work_tree() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    for (key, value) in [
        ("user.name", "Ada"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(root, &["config", key, value]);
    }
    write(root, "readme", "hello\n");
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "start"]);
    // Rerere was off for all of these, so Git remembers nothing.
    conflicting_merge(root, "topic", "f.txt", "resolved by hand\n");
    conflicting_merge(
        root,
        "markers",
        "g.txt",
        "<<<<<<< HEAD\nx\n=======\ny\n>>>>>>> markers\n",
    );
    // A clean merge.
    run(root, &["switch", "-qc", "clean"]);
    write(root, "c.txt", "clean\n");
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "clean"]);
    run(root, &["switch", "-q", "main"]);
    run(
        root,
        &["merge", "-q", "--no-ff", "-m", "merge clean", "clean"],
    );
    assert_eq!(repository.remembered_resolution_count().unwrap(), 0);

    // Work in progress stays as it is.
    write(root, "readme", "unsaved\n");
    let head = run(root, &["rev-parse", "HEAD"]);
    let reported = std::cell::Cell::new(0);
    let learned = repository
        .learn_resolutions(
            100,
            &|progress| {
                assert_eq!(progress.total, 3);
                reported.set(progress.done);
            },
            &CancelToken::new(),
        )
        .unwrap();
    assert_eq!(reported.get(), 3);
    assert_eq!(learned.merges, 3);
    assert_eq!(learned.conflicted, 2);
    assert_eq!(learned.learned, 1, "{learned:?}");
    assert_eq!(learned.taught_by, 1);
    assert_eq!(learned.left_out, 1);
    assert_eq!(learned.failed, 0);
    assert!(!learned.cancelled);
    assert_eq!(repository.remembered_resolution_count().unwrap(), 1);
    assert_eq!(
        std::fs::read_to_string(root.join("readme")).unwrap(),
        "unsaved\n"
    );
    assert_eq!(run(root, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        run(root, &["worktree", "list", "--porcelain"])
            .matches("worktree ")
            .count(),
        1
    );
    assert_eq!(run(root, &["status", "--porcelain"]).trim(), "M readme");

    // Learning again finds nothing new.
    let again = repository
        .learn_resolutions(100, &|_| {}, &CancelToken::new())
        .unwrap();
    assert_eq!(again.learned, 0);
    assert_eq!(again.conflicted, 2);

    // The same conflict now resolves itself.
    run(root, &["checkout", "-q", "--", "readme"]);
    run(root, &["config", "rerere.enabled", "true"]);
    run(root, &["switch", "-q", "--detach", ":/main for topic"]);
    run_unchecked(root, &["merge", "-q", "topic"]);
    assert_ne!(run(root, &["ls-files", "--unmerged"]), "");
    assert_eq!(
        std::fs::read_to_string(root.join("f.txt")).unwrap(),
        "resolved by hand\n"
    );
}

#[test]
fn stops_when_cancelled_and_refuses_an_empty_branch() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    assert!(
        repository
            .learn_resolutions(100, &|_| {}, &CancelToken::new())
            .is_err()
    );
    for (key, value) in [
        ("user.name", "Ada"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(root, &["config", key, value]);
    }
    write(root, "readme", "hello\n");
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "start"]);
    conflicting_merge(root, "topic", "f.txt", "resolved\n");
    let cancel = CancelToken::new();
    cancel.cancel();
    let learned = repository.learn_resolutions(100, &|_| {}, &cancel).unwrap();
    assert!(learned.cancelled);
    assert_eq!(learned.learned, 0);
    let nothing = repository
        .learn_resolutions(0, &|_| {}, &CancelToken::new())
        .unwrap();
    assert_eq!(nothing.merges, 0);
}

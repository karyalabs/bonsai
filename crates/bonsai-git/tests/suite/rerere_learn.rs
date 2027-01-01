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

fn fresh() -> (tempfile::TempDir, Repository) {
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
    (dir, repository)
}

fn dangling(root: &Path) -> String {
    run(
        root,
        &["fsck", "--dangling", "--no-reflogs", "--no-progress"],
    )
}

#[test]
fn learns_crlf_files_and_headings_and_leaves_no_objects_behind() {
    let (dir, repository) = fresh();
    let root = dir.path();
    write(root, ".gitattributes", "*.txt text eol=crlf\n");
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "attributes"]);
    // Three lines, the middle one changed on both sides.
    write(root, "f.txt", "one\nbase\nthree\nfour\nfive\nsix\n");
    write(root, "notes.md", "Title\n=======\n\nbase\n");
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "base"]);
    run(root, &["switch", "-qc", "topic"]);
    write(root, "f.txt", "one\ntopic\nthree\nfour\nfive\nsix\n");
    write(root, "notes.md", "Title\n=======\n\ntopic\n");
    run(root, &["commit", "-qam", "topic"]);
    run(root, &["switch", "-q", "main"]);
    write(root, "f.txt", "one\nmain\nthree\nfour\nfive\nsix\n");
    write(root, "notes.md", "Title\n=======\n\nmain\n");
    run(root, &["commit", "-qam", "main"]);
    run_unchecked(root, &["merge", "-q", "topic"]);
    write(root, "f.txt", "one\nboth\nthree\nfour\nfive\nsix\n");
    write(root, "notes.md", "Title\n=======\n\nboth\n");
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "merge"]);
    run(root, &["gc", "-q", "--prune=now"]);
    let before = dangling(root);

    let learned = repository
        .learn_resolutions(100, &|_| {}, &CancelToken::new())
        .unwrap();
    assert_eq!(learned.learned, 2, "{learned:?}");
    assert_eq!(learned.left_out, 0);
    assert_eq!(dangling(root), before);

    // A later conflict in the same place, with an unrelated change
    // elsewhere in the file, resolves from memory, line endings and all.
    run(root, &["config", "rerere.enabled", "true"]);
    run(root, &["switch", "-qc", "again", "main^1"]);
    write(root, "f.txt", "one\nmain\nthree\nfour\nfive\nsix changed\n");
    run(root, &["commit", "-qam", "unrelated"]);
    run_unchecked(root, &["merge", "-q", "topic"]);
    assert_eq!(
        std::fs::read(root.join("f.txt")).unwrap(),
        b"one\r\nboth\r\nthree\r\nfour\r\nfive\r\nsix changed\r\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("notes.md")).unwrap(),
        "Title\n=======\n\nboth\n"
    );
}

#[test]
fn leaves_out_what_rerere_cant_learn_and_keeps_a_merge_in_progress() {
    let (dir, repository) = fresh();
    let root = dir.path();
    // The same file conflicts in two merges in a row.
    conflicting_merge(root, "one", "f.txt", "first\n");
    conflicting_merge(root, "two", "f.txt", "second\n");
    // Deleted on one side, changed on the other.
    write(root, "gone.txt", "base\n");
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "gone base"]);
    run(root, &["switch", "-qc", "delete"]);
    run(root, &["rm", "-q", "gone.txt"]);
    run(root, &["commit", "-qm", "delete"]);
    run(root, &["switch", "-q", "main"]);
    write(root, "gone.txt", "changed\n");
    run(root, &["commit", "-qam", "change"]);
    run_unchecked(root, &["merge", "-q", "delete"]);
    run(root, &["rm", "-q", "gone.txt"]);
    run(root, &["commit", "-qm", "merge delete"]);
    // Made with `-s ours`: learned from nothing.
    run(root, &["switch", "-qc", "ignored", "HEAD~1"]);
    write(root, "f.txt", "ignored\n");
    run(root, &["commit", "-qam", "ignored"]);
    run(root, &["switch", "-q", "main"]);
    run(
        root,
        &["merge", "-q", "-s", "ours", "-m", "ours", "ignored"],
    );

    // A merge of the user's own, in progress.
    run(root, &["switch", "-qc", "side"]);
    write(root, "f.txt", "side\n");
    run(root, &["commit", "-qam", "side"]);
    run(root, &["switch", "-q", "main"]);
    write(root, "f.txt", "mainline\n");
    run(root, &["commit", "-qam", "mainline"]);
    run_unchecked(root, &["merge", "-q", "side"]);
    let merge_head = run(root, &["rev-parse", "MERGE_HEAD"]);
    let unmerged = run(root, &["ls-files", "--unmerged"]);
    let in_file = std::fs::read_to_string(root.join("f.txt")).unwrap();

    let learned = repository
        .learn_resolutions(100, &|_| {}, &CancelToken::new())
        .unwrap();
    assert_eq!(learned.merges, 4);
    assert_eq!(learned.conflicted, 3, "{learned:?}");
    assert_eq!(learned.learned, 2);
    assert_eq!(learned.taught_by, 2);
    assert_eq!(learned.left_out, 1);
    assert_eq!(learned.failed, 0);
    assert_eq!(run(root, &["rev-parse", "MERGE_HEAD"]), merge_head);
    assert_eq!(run(root, &["ls-files", "--unmerged"]), unmerged);
    assert_eq!(
        std::fs::read_to_string(root.join("f.txt")).unwrap(),
        in_file
    );
    assert_eq!(
        run(root, &["worktree", "list", "--porcelain"])
            .matches("worktree ")
            .count(),
        1
    );

    // Learning again keeps what it learned and adds nothing.
    let again = repository
        .learn_resolutions(100, &|_| {}, &CancelToken::new())
        .unwrap();
    assert_eq!(again.learned, 0, "{again:?}");
    assert_eq!(again.already_known, 2);
    assert_eq!(repository.remembered_resolution_count().unwrap(), 2);
}

#[test]
fn sweeps_a_scratch_worktree_a_crashed_run_left() {
    let (dir, repository) = fresh();
    let root = dir.path();
    conflicting_merge(root, "topic", "f.txt", "resolved\n");
    // As if a run in a process long gone was killed midway.
    let place = std::env::temp_dir().join(format!(
        "bonsai-rerere-learn-999999999-0-{}",
        std::process::id()
    ));
    run(
        root,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            place.to_str().unwrap(),
            "HEAD",
        ],
    );
    assert_eq!(
        run(root, &["worktree", "list", "--porcelain"])
            .matches("worktree ")
            .count(),
        2
    );
    // Without Bonsai's mark, it isn't touched.
    let admin = root.join(".git/worktrees").join(place.file_name().unwrap());
    repository
        .learn_resolutions(100, &|_| {}, &CancelToken::new())
        .unwrap();
    assert!(place.exists());
    std::fs::write(admin.join("bonsai-rerere-learn"), "").unwrap();
    repository
        .learn_resolutions(100, &|_| {}, &CancelToken::new())
        .unwrap();
    assert!(!place.exists());
    assert_eq!(
        run(root, &["worktree", "list", "--porcelain"])
            .matches("worktree ")
            .count(),
        1
    );
}

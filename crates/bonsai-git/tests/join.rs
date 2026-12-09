//! Joining a first commit to an earlier history.

use std::path::Path;

use bonsai_git::{Git, Repository};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(root: &Path, args: &[&str]) -> String {
    git()
        .run(&git().command(args).cwd(root))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned()
}

fn commit(root: &Path, file: &str, text: &str, message: &str) -> String {
    std::fs::write(root.join(file), text).unwrap();
    run(root, &["add", "--all"]);
    run(root, &["commit", "-q", "-m", message]);
    run(root, &["rev-parse", "HEAD"])
}

fn setup(root: &Path) -> Repository {
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    for (key, value) in [
        ("user.name", "Test"),
        ("user.email", "test@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(root, &["config", key, value]);
    }
    repository
}

#[test]
fn joins_a_fresh_start_to_its_old_history() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = setup(root);
    // The old history, as an imported branch.
    run(root, &["switch", "-q", "--orphan", "old"]);
    commit(root, "a", "one\n", "Old start");
    let old_tip = commit(root, "a", "two\n", "Old end");
    // The fresh start on main, with a feature branch and a tag on it.
    run(root, &["switch", "-q", "--orphan", "main"]);
    let first = commit(root, "a", "two\n", "Initial commit");
    commit(root, "b", "x\n", "Add b");
    run(root, &["tag", "v1"]);
    run(root, &["branch", "topic"]);
    commit(root, "c", "y\n", "Add c");
    std::fs::write(root.join("a"), "edited\n").unwrap();
    let tree = run(root, &["rev-parse", "HEAD^{tree}"]);

    let plan = repository.join_plan(&first, "old").unwrap();
    assert_eq!(plan.commits, 3);
    assert_eq!(plan.branches, ["main", "topic"]);
    assert_eq!(plan.left_behind, ["v1"]);
    assert_eq!(plan.files_differ, 0);
    assert!(!plan.detached_head);

    let joined = repository.join_histories(&first, "old").unwrap();
    assert_eq!(joined.commits, 3);
    assert_eq!(
        run(root, &["log", "--format=%s", "main"]),
        "Add c\nAdd b\nInitial commit\nOld end\nOld start"
    );
    assert_eq!(run(root, &["rev-parse", "topic^^"]), old_tip);
    assert_eq!(run(root, &["rev-parse", "HEAD^{tree}"]), tree);
    // Files on disk and the tag are untouched.
    assert_eq!(std::fs::read_to_string(root.join("a")).unwrap(), "edited\n");
    assert_eq!(run(root, &["rev-list", "--count", "v1"]), "2");
    assert!(run(root, &["reflog", "-1", "main"]).contains("join histories"));
    run(root, &["fsck", "--strict", "--no-dangling"]);
}

#[test]
fn refuses_what_cant_be_joined() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = setup(root);
    let first = commit(root, "a", "one\n", "start");
    let second = commit(root, "a", "two\n", "next");
    // Not a first commit.
    assert!(repository.join_plan(&second, &first).is_err());
    // An earlier history that comes after it.
    assert!(repository.join_plan(&first, &second).is_err());
    assert!(repository.join_plan(&first, &first).is_err());
    assert!(repository.join_plan(&first, "--all").is_err());
}

#[test]
fn moves_a_detached_head_and_counts_signatures() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = setup(root);
    run(root, &["switch", "-q", "--orphan", "old"]);
    let old = commit(root, "a", "one\n", "Old");
    run(root, &["switch", "-q", "--orphan", "main"]);
    let first = commit(root, "b", "x\n", "First");
    run(root, &["switch", "-q", "--detach"]);
    commit(root, "c", "y\n", "Loose");

    let plan = repository.join_plan(&first, &old).unwrap();
    assert!(plan.detached_head);
    assert_eq!(plan.commits, 2);
    assert_eq!(plan.files_differ, 2);
    repository.join_histories(&first, &old).unwrap();
    assert_eq!(run(root, &["rev-list", "--count", "HEAD"]), "3");
    assert_eq!(run(root, &["rev-list", "--count", "main"]), "2");
}

#[test]
fn refuses_a_commit_no_branch_has() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = setup(root);
    run(root, &["switch", "-q", "--orphan", "old"]);
    let old = commit(root, "a", "one\n", "Old");
    run(root, &["switch", "-q", "--orphan", "loose"]);
    let first = commit(root, "b", "x\n", "First");
    run(root, &["tag", "kept"]);
    run(root, &["switch", "-q", "old"]);
    run(root, &["branch", "-D", "loose"]);
    assert!(repository.join_plan(&first, &old).is_err());
}

#[test]
fn joins_commits_git_would_call_malformed_today() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = setup(root);
    run(root, &["switch", "-q", "--orphan", "old"]);
    let old = commit(root, "a", "one\n", "Old");
    run(root, &["switch", "-q", "--orphan", "main"]);
    commit(root, "a", "one\n", "placeholder");
    // A first commit with a zero-padded date, as old importers wrote.
    let tree = run(root, &["rev-parse", "HEAD^{tree}"]);
    let raw = format!(
        "tree {tree}\nauthor A <a@x> 01234567890 +0000\ncommitter A <a@x> 01234567890 +0000\n\nImported\n"
    );
    let odd = git()
        .run(
            &git()
                .command([
                    "hash-object",
                    "-w",
                    "-t",
                    "commit",
                    "--literally",
                    "--stdin",
                ])
                .cwd(root)
                .stdin(raw),
        )
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned();
    run(root, &["update-ref", "refs/heads/main", &odd]);

    repository.join_histories(&odd, &old).unwrap();
    assert_eq!(run(root, &["rev-parse", "main^"]), old);
    assert_eq!(run(root, &["log", "-1", "--format=%s", "main"]), "Imported");
}

//! Finding files deleted in history and bringing them back.

use std::path::Path;

use bonsai_git::{Git, Repository, parse_deleted};

fn run(root: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(root)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

#[test]
fn reads_log_output() {
    let files = parse_deleted(
        "\u{1e}abc\u{1f}Ada\u{1f}1700000000\u{1f}Drop old files\0\nold.txt\0docs/a b.md\0\u{1e}def\u{1f}Bo\u{1f}1600000000\u{1f}Tidy\0\nx\0",
    );
    let paths: Vec<(&str, &str)> = files
        .iter()
        .map(|f| (f.path.as_str(), f.oid.as_str()))
        .collect();
    assert_eq!(
        paths,
        [("old.txt", "abc"), ("docs/a b.md", "abc"), ("x", "def")]
    );
    assert_eq!(files[0].summary, "Drop old files");
    assert_eq!(files[0].time, 1_700_000_000);
}

#[test]
fn finds_deleted_files_and_restores_one() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("mill");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    std::fs::write(root.join("keep.txt"), "keep\n").unwrap();
    std::fs::write(root.join("notes.md"), "first notes\n").unwrap();
    std::fs::write(root.join("back.txt"), "back\n").unwrap();
    run(&root, &["add", "."]);
    run(&root, &["commit", "-qm", "Start"]);
    run(&root, &["rm", "-q", "notes.md", "back.txt"]);
    run(&root, &["commit", "-qm", "Remove notes"]);
    // Added again later, so it isn't missing any more.
    std::fs::write(root.join("back.txt"), "back again\n").unwrap();
    run(&root, &["add", "."]);
    run(&root, &["commit", "-qm", "Bring back"]);

    let files = repository.deleted_files().unwrap();
    let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["notes.md"]);
    assert_eq!(files[0].summary, "Remove notes");
    assert_eq!(files[0].author, "Ada");

    repository.restore_deleted(&files[0]).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("notes.md")).unwrap(),
        "first notes\n"
    );
    assert_eq!(repository.deleted_files().unwrap(), Vec::new());
}

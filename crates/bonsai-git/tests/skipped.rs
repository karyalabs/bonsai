//! Skipping the local changes to tracked files.

use std::path::PathBuf;

use bonsai_git::{Git, Repository};

fn git(root: &std::path::Path, args: &[&str]) {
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
fn skipped_files_leave_changes_until_tracked_again() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("app");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    for path in ["config/local.toml", "src/main.rs", "docs/guide.md"] {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, format!("{path}\n")).unwrap();
    }
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "Start"]);
    assert_eq!(repository.snapshot().unwrap().skipped, [] as [PathBuf; 0]);

    // Files a sparse checkout leaves out carry the same flag, but aren't
    // the person's skipped files, and Git won't skip others there.
    git(
        &root,
        &["sparse-checkout", "set", "--no-cone", "/*", "!/docs/"],
    );
    assert!(!root.join("docs/guide.md").exists());
    assert_eq!(repository.snapshot().unwrap().skipped, [] as [PathBuf; 0]);
    assert!(
        repository
            .set_skipped(&[PathBuf::from("src/main.rs")], true)
            .is_err()
    );
    git(&root, &["sparse-checkout", "disable"]);

    std::fs::write(root.join("config/local.toml"), "port = 8080\n").unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let local = PathBuf::from("config/local.toml");
    repository
        .set_skipped(std::slice::from_ref(&local), true)
        .unwrap();
    let snapshot = repository.snapshot().unwrap();
    assert_eq!(snapshot.skipped, std::slice::from_ref(&local));
    let changed: Vec<_> = snapshot.changes.iter().map(|c| c.path.clone()).collect();
    assert_eq!(changed, [PathBuf::from("src/main.rs")]);
    assert_eq!(
        std::fs::read_to_string(root.join("config/local.toml")).unwrap(),
        "port = 8080\n",
        "the edit stays on disk"
    );

    repository
        .set_skipped(std::slice::from_ref(&local), false)
        .unwrap();
    let snapshot = repository.snapshot().unwrap();
    assert_eq!(snapshot.skipped, [] as [PathBuf; 0]);
    assert!(snapshot.changes.iter().any(|c| c.path == local));
}

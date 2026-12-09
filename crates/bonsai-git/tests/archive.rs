use std::path::Path;

use bonsai_git::{Git, Repository, archive_format, archive_name};

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

#[test]
fn names_and_formats() {
    assert_eq!(archive_name("orchard", "v0.3.0"), "orchard-v0.3.0");
    assert_eq!(
        archive_name("orchard", "feature/sync"),
        "orchard-feature-sync"
    );
    assert_eq!(archive_format(Path::new("a.ZIP")), "zip");
    assert_eq!(archive_format(Path::new("a.tar.gz")), "tar.gz");
    assert_eq!(archive_format(Path::new("a.tgz")), "tar.gz");
    assert_eq!(archive_format(Path::new("a.tar")), "tar");
    assert_eq!(archive_format(Path::new("a")), "zip");
}

#[test]
fn exports_a_commits_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    std::fs::write(root.join("a.txt"), "first").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "One"]);
    git(&root, &["tag", "v1"]);
    std::fs::write(root.join("a.txt"), "second").unwrap();
    git(&root, &["commit", "-qam", "Two"]);

    let tar = dir.path().join("out.tar");
    repository.archive("v1", &tar, "repo-v1").unwrap();
    let listing = std::process::Command::new("tar")
        .args(["-xOf"])
        .arg(&tar)
        .arg("repo-v1/a.txt")
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&listing.stdout), "first");

    let zip = dir.path().join("out.zip");
    repository.archive("main", &zip, "repo-main").unwrap();
    let bytes = std::fs::read(&zip).unwrap();
    assert!(bytes.starts_with(b"PK"), "a ZIP file");
}

#[test]
fn a_bundle_keeps_notes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    std::fs::write(root.join("a.txt"), "first").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "One"]);
    git(&root, &["notes", "add", "-m", "Reviewed", "HEAD"]);

    let bundle = dir.path().join("backup.bundle");
    repository.save_bundle(&bundle).unwrap();
    let heads = std::process::Command::new("git")
        .args(["bundle", "list-heads"])
        .arg(&bundle)
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&heads.stdout).contains("refs/notes/commits"));

    // Cloning from the bundle brings the notes back too.
    let copy = dir.path().join("copy");
    Repository::clone_from(
        &Git::locate(None).unwrap(),
        bundle.to_str().unwrap(),
        &copy,
        |_| {},
        None,
    )
    .unwrap();
    let note = std::process::Command::new("git")
        .args(["notes", "show", "HEAD"])
        .current_dir(&copy)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&note.stdout).trim(), "Reviewed");
}

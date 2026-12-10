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

#[test]
fn bundles_only_what_is_new_and_fetches_them_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let g = Git::locate(None).unwrap();
    let repository = Repository::init(&g, &root, Some("main")).unwrap();
    std::fs::write(root.join("a.txt"), "first").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "One"]);
    let first = dir.path().join("first.bundle");
    assert!(!repository.has_saved_bundle().unwrap());
    assert!(repository.save_bundle_since_last(&first).is_err());
    repository.save_bundle(&first).unwrap();
    assert!(repository.has_saved_bundle().unwrap());
    // Nothing new yet.
    let empty = dir.path().join("empty.bundle");
    let error = repository.save_bundle_since_last(&empty).unwrap_err();
    assert!(error.to_string().contains("Nothing is new"), "{error}");
    assert!(!empty.exists());

    std::fs::write(root.join("b.txt"), "second").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Two"]);
    git(&root, &["branch", "topic"]);
    let second = dir.path().join("second.bundle");
    repository.save_bundle_since_last(&second).unwrap();

    // Another repository with nothing yet can't start from the second.
    let other_root = dir.path().join("other");
    let other = Repository::init(&g, &other_root, Some("main")).unwrap();
    let error = other.fetch_bundle(&second, None, None).unwrap_err();
    assert!(
        error.to_string().contains("earlier bundles first"),
        "{error}"
    );
    // In order, both arrive under one bundle remote.
    let fetched = other.fetch_bundle(&first, None, None).unwrap();
    assert_eq!(fetched.remote, "bundle");
    assert_eq!(fetched.branches, ["main"]);
    let fetched = other.fetch_bundle(&second, None, None).unwrap();
    assert_eq!(fetched.remote, "bundle");
    assert_eq!(fetched.branches, ["main", "topic"]);
    let log = std::process::Command::new("git")
        .args(["log", "--format=%s", "bundle/topic"])
        .current_dir(&other_root)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&log.stdout), "Two\nOne\n");
    assert!(other.fetch_bundle(&root.join("a.txt"), None, None).is_err());

    // A branch at a commit already sent can't ride along; Bonsai says so.
    git(&root, &["branch", "old", "main~1"]);
    let error = repository
        .save_bundle_since_last(&dir.path().join("none.bundle"))
        .unwrap_err();
    assert!(error.to_string().contains("save a full bundle"), "{error}");

    // Notes, a branch giving way to a/b and back, a full backup in
    // between, and `main` rewound: the chain still fetches, and prune
    // settings don't drop what earlier bundles brought.
    git(&root, &["notes", "add", "-m", "note one", "HEAD"]);
    git(&root, &["branch", "-D", "topic"]);
    git(&root, &["switch", "-qc", "topic/next"]);
    std::fs::write(root.join("n.txt"), "next").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Next"]);
    git(&root, &["switch", "-q", "main"]);
    std::fs::write(root.join("c.txt"), "third").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Three"]);
    git(&root, &["branch", "new-at-old", "main~1"]);
    let third = dir.path().join("third.bundle");
    // `old` was named once already; `new-at-old` couldn't ride along.
    let saved = repository.save_bundle_since_last(&third).unwrap();
    assert_eq!(saved.left_out, ["new-at-old"]);
    repository
        .save_bundle(&dir.path().join("backup.bundle"))
        .unwrap();

    git(&root, &["notes", "add", "-f", "-m", "note two", "HEAD"]);
    git(&root, &["branch", "-D", "topic/next"]);
    git(&root, &["switch", "-qc", "topic"]);
    std::fs::write(root.join("t.txt"), "topic").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Topic"]);
    git(&root, &["switch", "-q", "main"]);
    git(&root, &["branch", "-f", "kept", "main"]);
    git(&root, &["reset", "-q", "--hard", "main~1"]);
    std::fs::write(root.join("d.txt"), "fourth").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Four"]);
    git(&root, &["branch", "-D", "kept"]);
    let fourth = dir.path().join("fourth.bundle");
    let saved = repository.save_bundle_since_last(&fourth).unwrap();
    assert!(saved.left_out.is_empty(), "{saved:?}");

    // A branch built on `Three`, which only the old `main` had.
    git(&root, &["switch", "-qc", "side", "HEAD@{2}"]);
    std::fs::write(root.join("s.txt"), "side").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Side"]);
    git(&root, &["switch", "-q", "main"]);
    let fifth = dir.path().join("fifth.bundle");
    repository.save_bundle_since_last(&fifth).unwrap();

    git(&other_root, &["config", "fetch.prune", "true"]);
    other.fetch_bundle(&third, None, None).unwrap();
    other.fetch_bundle(&fourth, None, None).unwrap();
    other.fetch_bundle(&fifth, None, None).unwrap();
    let log = |name: &str| {
        let out = std::process::Command::new("git")
            .args(["log", "--format=%s", name])
            .current_dir(&other_root)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    assert_eq!(log("bundle/main"), "Four\nTwo\nOne\n");
    assert_eq!(log("bundle/topic"), "Topic\nThree\nTwo\nOne\n");
    assert_eq!(log("bundle/side"), "Side\nThree\nTwo\nOne\n");
    // Fetch All passes the bundle remote by, and it never prunes.
    let skipped = std::process::Command::new("git")
        .args(["config", "remote.bundle.skipFetchAll"])
        .current_dir(&other_root)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&skipped.stdout).trim(), "true");
    other.fetch(Some("bundle"), true, None, None).unwrap();
    assert_eq!(log("bundle/main"), "Four\nTwo\nOne\n");
}

#[test]
fn fetching_a_bundle_keeps_tags_that_differ_here() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let g = Git::locate(None).unwrap();
    let repository = Repository::init(&g, &root, Some("main")).unwrap();
    std::fs::write(root.join("a.txt"), "first").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "One"]);
    git(&root, &["tag", "v1"]);
    git(&root, &["tag", "v2"]);
    let path = dir.path().join("all.bundle");
    repository.save_bundle(&path).unwrap();

    let other_root = dir.path().join("other");
    let other = Repository::init(&g, &other_root, Some("main")).unwrap();
    std::fs::write(other_root.join("x.txt"), "x").unwrap();
    git(&other_root, &["add", "."]);
    git(&other_root, &["commit", "-qm", "Mine"]);
    git(&other_root, &["tag", "v1"]);
    let fetched = other.fetch_bundle(&path, None, None).unwrap();
    assert_eq!(fetched.kept_tags, ["v1"]);
    let tag = |name: &str| {
        let out = std::process::Command::new("git")
            .args(["log", "-1", "--format=%s", name])
            .current_dir(&other_root)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    assert_eq!(tag("v1"), "Mine");
    assert_eq!(tag("v2"), "One");
    assert_eq!(tag("bundle/main"), "One");
}

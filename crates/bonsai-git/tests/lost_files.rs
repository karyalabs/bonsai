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
fn finds_staged_contents_a_reset_lost() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "Start"]);
    assert_eq!(repository.lost_files(None).unwrap(), []);

    // Staged twice, then thrown away: both versions are lost.
    std::fs::write(root.join("notes.md"), "first draft\nline two\n").unwrap();
    git(root, &["add", "notes.md"]);
    std::fs::write(root.join("notes.md"), "second draft\n").unwrap();
    git(root, &["add", "notes.md"]);
    // A tree written from the index names what's in it.
    git(root, &["write-tree"]);
    std::fs::write(root.join("blob.bin"), b"\x00\x01binary").unwrap();
    git(root, &["add", "blob.bin"]);
    git(root, &["reset", "-q", "--hard"]);
    // A dropped stash's contents belong to its commit, which Recover Lost
    // Commits offers.
    std::fs::write(root.join("a.txt"), "stashed\n").unwrap();
    git(root, &["stash", "-q"]);
    git(root, &["stash", "drop", "-q"]);

    let lost = repository.lost_files(None).unwrap();
    let previews: Vec<Option<&str>> = lost.iter().map(|f| f.preview.as_deref()).collect();
    assert_eq!(lost.len(), 3, "{previews:?}");
    assert!(lost.iter().all(|f| f.time.is_some()));
    let first = lost
        .iter()
        .find(|f| f.preview.as_deref() == Some("first draft\nline two"))
        .unwrap();
    assert_eq!(first.size, 21);
    assert_eq!(first.name, None, "the tree had the second draft");
    let second = lost
        .iter()
        .find(|f| f.preview.as_deref() == Some("second draft"))
        .unwrap();
    assert_eq!(second.name.as_deref(), Some("notes.md"));
    let binary = lost.iter().find(|f| f.binary).unwrap();
    assert_eq!(binary.preview, None);

    let saved = root.join("recovered.md");
    repository.save_lost_file(&first.oid, &saved).unwrap();
    assert_eq!(
        std::fs::read_to_string(&saved).unwrap(),
        "first draft\nline two\n"
    );
    assert!(
        repository.save_lost_file(&first.oid, &saved).is_err(),
        "never overwrites"
    );
}

#[test]
fn finds_lost_files_before_the_first_commit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
    std::fs::write(root.join("draft.md"), "never committed\n").unwrap();
    std::fs::write(root.join("kept.md"), "still staged\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["write-tree"]);
    git(root, &["rm", "-q", "--cached", "draft.md"]);

    let lost = repository.lost_files(None).unwrap();
    let names: Vec<Option<&str>> = lost.iter().map(|f| f.name.as_deref()).collect();
    assert_eq!(names, [Some("draft.md")], "kept.md is still in the index");
}

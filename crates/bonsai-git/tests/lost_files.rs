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
    assert_eq!(repository.lost_files(None).unwrap().files, []);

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
    // A dropped stash's files come from a lost commit, named by it.
    std::fs::write(root.join("a.txt"), "stashed\n").unwrap();
    git(root, &["stash", "-q"]);
    git(root, &["stash", "drop", "-q"]);
    // A file in a folder is named by its whole path.
    std::fs::create_dir_all(root.join("src/deep")).unwrap();
    std::fs::write(root.join("src/deep/x.rs"), "fn x() {}\n").unwrap();
    git(root, &["add", "src"]);
    git(root, &["write-tree"]);
    git(root, &["reset", "-q", "--hard"]);

    let found = repository.lost_files(None).unwrap();
    assert_eq!(found.total, found.files.len());
    let lost: Vec<_> = found.files.iter().filter(|f| !f.from_commit).collect();
    let previews: Vec<Option<&str>> = lost.iter().map(|f| f.preview.as_deref()).collect();
    assert_eq!(lost.len(), 4, "{previews:?}");
    let stashed = found.files.iter().find(|f| f.from_commit).unwrap();
    assert_eq!(stashed.name.as_deref(), Some("a.txt"));
    assert_eq!(stashed.preview.as_deref(), Some("stashed"));
    let nested = lost
        .iter()
        .find(|f| f.preview.as_deref() == Some("fn x() {}"))
        .unwrap();
    assert_eq!(nested.name.as_deref(), Some("src/deep/x.rs"));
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
    std::fs::write(&saved, "old").unwrap();
    repository.save_lost_file(&first.oid, None, &saved).unwrap();
    assert_eq!(
        std::fs::read_to_string(&saved).unwrap(),
        "first draft\nline two\n",
        "replaces what Save As agreed to"
    );
    let short = bonsai_git::Oid::new(&first.oid.as_str()[..12]);
    assert!(repository.save_lost_file(&short, None, &saved).is_err());
    assert_eq!(
        std::fs::read_dir(root).unwrap().count(),
        3,
        "no temporary left"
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

    let lost = repository.lost_files(None).unwrap().files;
    let names: Vec<Option<&str>> = lost.iter().map(|f| f.name.as_deref()).collect();
    assert_eq!(names, [Some("draft.md")], "kept.md is still in the index");
}

#[test]
fn leaves_out_a_conflicted_merges_own_result() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "Start"]);
    git(root, &["checkout", "-qb", "other"]);
    std::fs::write(root.join("a.txt"), "theirs\n").unwrap();
    git(root, &["commit", "-qam", "Theirs"]);
    git(root, &["checkout", "-q", "main"]);
    std::fs::write(root.join("a.txt"), "ours\n").unwrap();
    git(root, &["commit", "-qam", "Ours"]);
    let _ = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
        .args(["merge", "-q", "other"])
        .current_dir(root)
        .output();
    assert!(root.join(".git/AUTO_MERGE").exists());
    assert_eq!(repository.lost_files(None).unwrap().files, []);
    // Once it's gone, its conflict markers still give it away.
    git(root, &["merge", "--abort"]);
    assert!(!root.join(".git/AUTO_MERGE").exists());
    let found = repository.lost_files(None).unwrap();
    assert_eq!((found.files, found.total), (vec![], 0));
    // Nor does a merge preview leave its trial merge behind.
    git(root, &["checkout", "-q", "other"]);
    std::fs::write(root.join("a.txt"), "theirs again\n").unwrap();
    git(root, &["commit", "-qam", "Again"]);
    git(root, &["checkout", "-q", "main"]);
    if repository.merge_preview("main", "other").is_ok() {
        assert_eq!(repository.lost_files(None).unwrap().files, []);
    }
}

#[test]
fn names_files_a_discard_backed_up() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "Start"]);
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::write(root.join("docs/idea.md"), "unsaved idea\n").unwrap();
    repository
        .back_up_files(&[std::path::PathBuf::from("docs/idea.md")])
        .unwrap();
    let lost = repository.lost_files(None).unwrap().files;
    assert_eq!(lost.len(), 1);
    assert_eq!(lost[0].name.as_deref(), Some("docs/idea.md"));
    assert!(!root.join(".git").read_dir().unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("bonsai-backup-index")
    }));
}

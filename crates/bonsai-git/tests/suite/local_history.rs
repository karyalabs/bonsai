use std::path::{Path, PathBuf};

use bonsai_git::{Git, PurgeTarget, Repository, SnapshotChange};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn paths(list: &[&str]) -> Vec<PathBuf> {
    list.iter().map(PathBuf::from).collect()
}

#[test]
fn snapshots_uncommitted_work_and_brings_it_back() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("app");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    std::fs::write(root.join("b.txt"), "two\n").unwrap();
    std::fs::write(root.join(".gitattributes"), "*.psd filter=lfs\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Start"]);
    assert!(repository.local_history_enabled());

    // Nothing changed: nothing to keep.
    assert_eq!(repository.take_local_snapshot(&[], 1_000).unwrap(), None);

    std::fs::write(root.join("a.txt"), "one, edited\n").unwrap();
    std::fs::remove_file(root.join("b.txt")).unwrap();
    std::fs::create_dir(root.join("notes")).unwrap();
    std::fs::write(root.join("notes/idea.md"), "an idea\n").unwrap();
    std::fs::write(root.join("big.bin"), vec![7u8; 2 * 1024 * 1024]).unwrap();
    std::fs::write(root.join("art.psd"), "layers").unwrap();
    std::fs::write(root.join("staged.txt"), "staged\n").unwrap();
    git(&root, &["add", "staged.txt"]);
    let status_before = git(&root, &["status", "--porcelain"]);
    let changed = paths(&[
        "a.txt",
        "b.txt",
        "notes/",
        "big.bin",
        "art.psd",
        "staged.txt",
    ]);

    let snapshot = repository
        .take_local_snapshot(&changed, 1_000)
        .unwrap()
        .expect("a snapshot");
    assert_eq!(snapshot.branch.as_deref(), Some("main"));
    assert_eq!(snapshot.skipped, ["art.psd", "big.bin"]);
    // The real index and work tree are untouched.
    assert_eq!(git(&root, &["status", "--porcelain"]), status_before);
    assert_eq!(
        git(&root, &["diff", "--cached", "--name-only"]),
        "staged.txt\n"
    );
    // The same work again isn't kept twice.
    assert_eq!(
        repository.take_local_snapshot(&changed, 1_005).unwrap(),
        None
    );

    let listed = repository.local_snapshots().unwrap();
    assert_eq!(listed, std::slice::from_ref(&snapshot));
    let files = repository.local_snapshot_files(&snapshot).unwrap();
    let files: Vec<(&str, SnapshotChange)> =
        files.iter().map(|f| (f.path.as_str(), f.change)).collect();
    assert_eq!(
        files,
        [
            ("a.txt", SnapshotChange::Modified),
            ("b.txt", SnapshotChange::Deleted),
            ("notes/idea.md", SnapshotChange::Added),
            ("staged.txt", SnapshotChange::Added),
        ]
    );
    // Snapshots stay out of logs and branch lists.
    assert!(!git(&root, &["log", "--branches", "--oneline"]).contains("Local history"));

    // Lost in Terminal…
    git(&root, &["reset", "-q", "--hard"]);
    std::fs::remove_dir_all(root.join("notes")).unwrap();
    // …and back.
    repository
        .restore_from_snapshot(
            &snapshot,
            &["a.txt".into(), "b.txt".into(), "notes/idea.md".into()],
        )
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "one, edited\n"
    );
    assert!(!root.join("b.txt").exists());
    assert_eq!(
        std::fs::read_to_string(root.join("notes/idea.md")).unwrap(),
        "an idea\n"
    );

    // Old ones go.
    let later = repository
        .take_local_snapshot(&paths(&["a.txt", "notes/"]), 1_000 + 8 * 24 * 60 * 60)
        .unwrap()
        .expect("a later snapshot");
    assert_eq!(repository.local_snapshots().unwrap(), [later]);

    // After a purge, nothing is left and the purged path is never kept.
    repository
        .forget_local_history(&[
            PurgeTarget::Path("notes".into()),
            PurgeTarget::Glob("*.key".into()),
        ])
        .unwrap();
    assert_eq!(repository.local_snapshots().unwrap(), []);
    std::fs::write(root.join("notes/new.md"), "later\n").unwrap();
    std::fs::write(root.join("deploy.key"), "secret\n").unwrap();
    assert_eq!(
        repository
            .take_local_snapshot(&paths(&["notes/", "deploy.key"]), 2_000_000)
            .unwrap(),
        None
    );
    // Even staged again, and after a crash sweep of old scratch files.
    let purged = root.join(".git/bonsai-purged-paths");
    assert!(purged.exists());
    std::process::Command::new("touch")
        .args(["-d", "20 minutes ago"])
        .arg(&purged)
        .status()
        .unwrap();
    git(&root, &["add", "deploy.key"]);
    std::fs::write(root.join("a.txt"), "edited again\n").unwrap();
    let later = repository
        .take_local_snapshot(&paths(&["a.txt", "deploy.key"]), 2_000_100)
        .unwrap()
        .expect("a snapshot");
    assert!(purged.exists());
    let tree = git(&root, &["ls-tree", "-r", "--name-only", later.oid.as_str()]);
    assert!(!tree.contains("deploy.key"), "{tree}");
    assert!(tree.contains("a.txt"));

    git(&root, &["config", "bonsai.localHistory", "false"]);
    assert!(!repository.local_history_enabled());
}

#[test]
fn works_before_the_first_commit_and_in_a_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("app");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    std::fs::write(root.join("draft.md"), "draft\n").unwrap();
    let snapshot = repository
        .take_local_snapshot(&paths(&["draft.md"]), 10)
        .unwrap()
        .expect("a snapshot");
    assert_eq!(snapshot.head, None);
    let files = repository.local_snapshot_files(&snapshot).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].change, SnapshotChange::Added);

    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Start"]);
    git(&root, &["checkout", "-qb", "other"]);
    std::fs::write(root.join("draft.md"), "theirs\n").unwrap();
    git(&root, &["commit", "-qam", "Theirs"]);
    git(&root, &["checkout", "-q", "main"]);
    std::fs::write(root.join("draft.md"), "ours\n").unwrap();
    git(&root, &["commit", "-qam", "Ours"]);
    let merge = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Ada",
            "-c",
            "user.email=ada@example.com",
            "merge",
            "other",
        ])
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(!merge.status.success());
    let conflicted = repository
        .take_local_snapshot(&paths(&["draft.md"]), 20)
        .unwrap()
        .expect("a snapshot mid-conflict");
    let text = git(&root, &["show", &format!("{}:draft.md", conflicted.oid)]);
    assert!(text.contains("<<<<<<<"), "{text}");
    // The merge is still in progress, untouched.
    assert!(git(&root, &["status", "--porcelain"]).starts_with("UU"));
}

#[test]
fn copes_with_folders_swapped_for_files_and_big_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("app");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    std::fs::write(root.join("a"), "file\n").unwrap();
    std::fs::create_dir(root.join("d")).unwrap();
    std::fs::write(root.join("d/x"), "in a folder\n").unwrap();
    std::fs::write(root.join("big"), "base\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Start"]);

    // A file becomes a folder, a folder a file.
    std::fs::remove_file(root.join("a")).unwrap();
    std::fs::create_dir(root.join("a")).unwrap();
    std::fs::write(root.join("a/b"), "now a folder\n").unwrap();
    std::fs::remove_dir_all(root.join("d")).unwrap();
    std::fs::write(root.join("d"), "now a file\n").unwrap();
    let snapshot = repository
        .take_local_snapshot(&paths(&["a", "d", "d/x"]), 100)
        .unwrap()
        .expect("a snapshot");
    let files: Vec<String> = repository
        .local_snapshot_files(&snapshot)
        .unwrap()
        .into_iter()
        .map(|f| f.path)
        .collect();
    assert_eq!(files, ["a", "a/b", "d", "d/x"]);
    std::fs::remove_dir_all(root.join("a")).unwrap();
    std::fs::remove_file(root.join("d")).unwrap();
    git(&root, &["checkout", "--", "."]);

    // A conflict in a file too big to keep.
    git(&root, &["checkout", "-qb", "other"]);
    std::fs::write(root.join("big"), "theirs\n").unwrap();
    git(&root, &["commit", "-qam", "Theirs"]);
    git(&root, &["checkout", "-q", "main"]);
    std::fs::write(root.join("big"), "ours\n").unwrap();
    git(&root, &["commit", "-qam", "Ours"]);
    let merge = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Ada",
            "-c",
            "user.email=ada@example.com",
            "merge",
            "other",
        ])
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(!merge.status.success());
    std::fs::write(root.join("big"), vec![b'x'; 2 * 1024 * 1024]).unwrap();
    std::fs::write(root.join("note.md"), "resolving\n").unwrap();
    let snapshot = repository
        .take_local_snapshot(&paths(&["big", "note.md"]), 200)
        .unwrap()
        .expect("a snapshot mid-conflict");
    assert_eq!(snapshot.skipped, ["big"]);
    assert_eq!(
        git(&root, &["show", &format!("{}:big", snapshot.oid)]),
        "ours\n"
    );
}

#[test]
fn keeps_worktrees_apart_and_thins_old_snapshots() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("app");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Start"]);
    // A linked worktree named like the main one.
    git(&root, &["worktree", "add", "-q", "-b", "side", "../main"]);
    let linked = Repository::open(&Git::locate(None).unwrap(), &dir.path().join("main")).unwrap();
    std::fs::write(dir.path().join("main/a.txt"), "linked\n").unwrap();
    linked
        .take_local_snapshot(&paths(&["a.txt"]), 10)
        .unwrap()
        .expect("the linked worktree's snapshot");
    assert_eq!(repository.local_snapshots().unwrap(), []);
    assert_eq!(linked.local_snapshots().unwrap().len(), 1);

    // Every edit within two hours stays; older ones thin to one an hour.
    let hour = 60 * 60;
    let start = 1000 * hour;
    for (i, at) in [0, 600, 1200, hour + 60, 3 * hour, 3 * hour + 30]
        .into_iter()
        .enumerate()
    {
        std::fs::write(root.join("a.txt"), format!("edit {i}\n")).unwrap();
        repository
            .take_local_snapshot(&paths(&["a.txt"]), start + at)
            .unwrap();
    }
    let times: Vec<i64> = repository
        .local_snapshots()
        .unwrap()
        .iter()
        .map(|s| s.time - start)
        .collect();
    assert_eq!(times, [3 * hour + 30, 3 * hour, hour + 60, 1200]);
    // The linked worktree's snapshot is long expired by now.
    assert_eq!(linked.local_snapshots().unwrap(), []);
}

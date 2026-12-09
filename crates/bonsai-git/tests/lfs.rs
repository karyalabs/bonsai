use std::path::Path;

use bonsai_git::{DiffOptions, DiffOutput, DiffTarget, Git, Repository, parse_lfs_patch};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str]) -> String {
    git()
        .run(&git().command(args.iter().copied()).cwd(path))
        .unwrap()
        .stdout_lossy()
}

#[test]
fn tracks_files_with_lfs_and_reads_their_pointers() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    if repository.lfs_version().is_none() {
        eprintln!("Git LFS isn't installed; skipping");
        return;
    }
    for (key, value) in [
        ("user.name", "Ada Lovelace"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(root, &["config", key, value]);
    }
    repository.lfs_track("*.psd").unwrap();
    assert_eq!(repository.lfs_tracked().unwrap(), ["*.psd"]);

    std::fs::write(root.join("cover.psd"), "abc").unwrap();
    run(root, &["add", "cover.psd"]);
    run(root, &["commit", "-qm", "Add the cover"]);
    assert!(run(root, &["show", "HEAD:cover.psd"]).contains("oid sha256:"));

    std::fs::write(root.join("cover.psd"), "abcdef").unwrap();
    let DiffOutput::Patch(patch) = repository
        .diff(&DiffTarget::Unstaged(Vec::new()), DiffOptions::default())
        .unwrap()
    else {
        panic!("a small patch");
    };
    let (before, after) = parse_lfs_patch(&patch).expect("an LFS pointer patch");
    assert_eq!(before.unwrap().size, 3);
    assert_eq!(after.unwrap().size, 6);

    repository.lfs_untrack("*.psd").unwrap();
    assert_eq!(repository.lfs_tracked().unwrap(), [] as [String; 0]);
}

#[test]
fn stores_files_committed_before_their_pattern() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    if repository.lfs_version().is_none() {
        eprintln!("Git LFS isn't installed; skipping");
        return;
    }
    for (key, value) in [
        ("user.name", "Ada Lovelace"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(root, &["config", key, value]);
    }
    std::fs::create_dir(root.join("art")).unwrap();
    std::fs::write(root.join("art/cover.psd"), "cover").unwrap();
    std::fs::write(root.join("big.bin"), vec![7_u8; 4000]).unwrap();
    std::fs::write(root.join("notes.txt"), "notes").unwrap();
    std::fs::write(root.join("empty.psd"), "").unwrap();
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "Start"]);
    assert_eq!(
        repository.lfs_not_stored().unwrap(),
        Vec::<std::path::PathBuf>::new()
    );

    repository.lfs_track("*.psd").unwrap();
    repository.lfs_track("*.bin").unwrap();
    // An edit made before converting stays unstaged.
    std::fs::write(root.join("art/cover.psd"), "cover, edited").unwrap();
    let not_stored = repository.lfs_not_stored().unwrap();
    // Empty files stay empty in Git LFS.
    assert_eq!(
        not_stored,
        [std::path::PathBuf::from("art/cover.psd"), "big.bin".into()]
    );

    // As in a clone that never ran `git lfs install`.
    run(
        root,
        &["config", "--local", "--remove-section", "filter.lfs"],
    );
    repository.lfs_store_committed(&not_stored).unwrap();

    assert_eq!(
        repository.lfs_not_stored().unwrap(),
        Vec::<std::path::PathBuf>::new()
    );
    let staged = run(root, &["show", ":art/cover.psd"]);
    assert!(staged.contains("size 5"), "{staged}");
    assert!(run(root, &["show", ":big.bin"]).contains("size 4000"));
    assert_eq!(
        run(root, &["status", "--porcelain"]),
        "A  .gitattributes\nMM art/cover.psd\nM  big.bin\n"
    );
}

#[test]
fn leaves_files_outside_the_sparse_checkout_alone() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    if repository.lfs_version().is_none() {
        eprintln!("Git LFS isn't installed; skipping");
        return;
    }
    for (key, value) in [
        ("user.name", "Ada Lovelace"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(root, &["config", key, value]);
    }
    std::fs::write(root.join("a.psd"), "a").unwrap();
    std::fs::write(root.join("b.psd"), "b").unwrap();
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "Start"]);
    repository.lfs_track("*.psd").unwrap();
    run(root, &["update-index", "--skip-worktree", "b.psd"]);
    assert_eq!(
        repository.lfs_not_stored().unwrap(),
        [std::path::PathBuf::from("a.psd")]
    );
}

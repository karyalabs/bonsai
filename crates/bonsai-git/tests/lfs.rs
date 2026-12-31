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

#[test]
fn reads_blobs_and_work_tree_files_as_pointers() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    if repository.lfs_version().is_none() {
        eprintln!("Git LFS isn't installed; skipping");
        return;
    }
    std::fs::write(root.join("a.psd"), "abc").unwrap();
    std::fs::write(root.join("notes.txt"), "notes").unwrap();
    run(root, &["add", "."]);
    let plain = run(root, &["rev-parse", ":a.psd"]).trim().to_owned();
    repository.lfs_track("*.psd").unwrap();
    repository.lfs_store_committed(&["a.psd".into()]).unwrap();
    let pointer = run(root, &["rev-parse", ":a.psd"]).trim().to_owned();

    let sides =
        repository.blobs_lfs_pointers(&[&plain, &pointer, "0000000", "not-hex", "deadbeef"]);
    assert_eq!(sides[0], Some((3, None)));
    assert_eq!(sides[1].as_ref().unwrap().1.as_ref().unwrap().size, 3);
    assert_eq!(sides[2], None);
    assert_eq!(sides[3], None);
    assert_eq!(sides[4], None);

    assert_eq!(
        repository
            .lfs_pointer_for_file(Path::new("a.psd"))
            .unwrap()
            .size,
        3
    );
    assert_eq!(
        repository.lfs_pointer_for_file(Path::new("notes.txt")),
        None
    );
}

#[test]
fn frees_room_taken_by_old_pushed_lfs_files() {
    let dir = tempfile::tempdir().unwrap();
    let server = dir.path().join("server.git");
    run(dir.path(), &["init", "-q", "--bare", "server.git"]);
    let root = dir.path().join("work");
    std::fs::create_dir_all(&root).unwrap();
    let repository = Repository::init(&git(), &root, Some("main")).unwrap();
    if repository.lfs_version().is_none() {
        eprintln!("Git LFS isn't installed; skipping");
        return;
    }
    for (key, value) in [
        ("user.name", "Ada Lovelace"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(&root, &["config", key, value]);
    }
    // Nothing kept with LFS yet.
    assert_eq!(repository.lfs_storage(None).unwrap(), None);
    repository.lfs_track("*.bin").unwrap();
    run(&root, &["commit", "-qm", "Store binaries with LFS"]);
    for version in 1..=3 {
        std::fs::write(
            root.join("model.bin"),
            format!("weights {version}\n").repeat(1000),
        )
        .unwrap();
        run(&root, &["add", "model.bin"]);
        run(&root, &["commit", "-qm", &format!("Model {version}")]);
    }
    let url = format!("file://{}", server.display());
    run(&root, &["remote", "add", "origin", &url]);
    run(&root, &["push", "-q", "origin", "main"]);
    // Not pushed yet: stays. Nor does a version only an amended commit
    // (and so only the reflog, and undo) still has.
    std::fs::write(root.join("model.bin"), "weights 4\n".repeat(1000)).unwrap();
    run(&root, &["commit", "-qam", "Model 4"]);
    std::fs::write(root.join("model.bin"), "weights 5\n".repeat(1000)).unwrap();
    run(&root, &["commit", "-q", "--amend", "-am", "Model 5"]);
    // And two old commits a reset dropped: only the reflog has them.
    for version in 6..=7 {
        std::fs::write(
            root.join("model.bin"),
            format!("weights {version}\n").repeat(1000),
        )
        .unwrap();
        git()
            .run(
                &git()
                    .command(["commit", "-qam", &format!("Model {version}")])
                    .env("GIT_COMMITTER_DATE", "2020-01-01T00:00:00Z")
                    .env("GIT_AUTHOR_DATE", "2020-01-01T00:00:00Z")
                    .cwd(&root),
            )
            .unwrap();
    }
    run(&root, &["reset", "-q", "--hard", "HEAD~2"]);

    let storage = repository.lfs_storage(None).unwrap().unwrap();
    assert_eq!(storage.files, 7);
    assert_eq!(storage.blocker, None);
    assert_eq!(storage.prunable, 2, "{storage:?}");
    assert_eq!(storage.prunable_bytes, 20_000, "{storage:?}");
    repository.lfs_prune(None).unwrap();
    let storage = repository.lfs_storage(None).unwrap().unwrap();
    assert_eq!((storage.files, storage.prunable), (5, 0));
    assert!(!root.join(".git/lfs/bonsai-kept").exists());
    // A file a run that stopped half way left aside goes back.
    let listed = run(&root, &["lfs", "ls-files", "--long"]);
    let oid = listed.split_whitespace().next().unwrap().to_owned();
    let object = root
        .join(".git/lfs/objects")
        .join(&oid[..2])
        .join(&oid[2..4])
        .join(&oid);
    std::fs::create_dir_all(root.join(".git/lfs/bonsai-kept")).unwrap();
    std::fs::rename(&object, root.join(".git/lfs/bonsai-kept").join(&oid)).unwrap();
    let storage = repository.lfs_storage(None).unwrap().unwrap();
    assert_eq!(storage.files, 5);
    assert!(object.is_file());
    // The pushed versions can still be had again.
    run(&root, &["lfs", "fetch", "origin", "HEAD~3"]);

    // Storage other repositories may share is never pruned.
    run(&root, &["config", "lfs.pruneremotetocheck", "upstream"]);
    let storage = repository.lfs_storage(None).unwrap().unwrap();
    assert_eq!(
        storage.blocker,
        Some(bonsai_git::LfsPruneBlocker::NoRemote("upstream".to_owned()))
    );
    run(&root, &["config", "--unset", "lfs.pruneremotetocheck"]);
    let shared = dir.path().join("shared-lfs");
    run(&root, &["config", "lfs.storage", shared.to_str().unwrap()]);
    std::fs::create_dir_all(shared.join("objects/aa/bb")).unwrap();
    std::fs::write(shared.join("objects/aa/bb/aabb"), "x").unwrap();
    let storage = repository.lfs_storage(None).unwrap().unwrap();
    assert!(
        matches!(
            storage.blocker,
            Some(bonsai_git::LfsPruneBlocker::SharedStorage(_))
        ),
        "{storage:?}"
    );
    assert!(repository.lfs_prune(None).is_err());
}

#[test]
fn reads_a_prune_dry_run() {
    assert_eq!(
        bonsai_git::parse_prune_dry_run(
            "prune: 4 local objects, 2 retained, done.\nprune: 1 file would be pruned (1.5 MB), done.\n"
        ),
        (1, 1_500_000)
    );
    assert_eq!(
        bonsai_git::parse_prune_dry_run("prune: 2 local objects, 2 retained, done.\n"),
        (0, 0)
    );
    // Git LFS 3.8.1, word for word.
    assert_eq!(
        bonsai_git::parse_prune_dry_run(
            "3 local objects, 1 retained, done.\n2 files would be pruned (20 KB), done.\n"
        ),
        (2, 20_000)
    );
    assert_eq!(
        bonsai_git::parse_prune_dry_run("2 local objects, 2 retained, done.\n"),
        (0, 0)
    );
}

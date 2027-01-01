//! Measuring and packing a repository's objects.

use bonsai_git::{Git, PathIndex, Repository, parse_count_objects, parse_fsck};

#[test]
fn reads_count_objects() {
    let stats = parse_count_objects(
        "count: 12\nsize: 48\nin-pack: 3021\npacks: 3\nsize-pack: 2048\nprune-packable: 2\ngarbage: 0\nsize-garbage: 0\n",
    );
    assert_eq!(stats.loose_objects, 12);
    assert_eq!(stats.loose_bytes, 48 * 1024);
    assert_eq!(stats.packs, 3);
    assert_eq!(stats.total_bytes(), (48 + 2048) * 1024);
    assert!(stats.worth_optimizing());
    // One pack with the file history index: nothing to do.
    let mut packed = parse_count_objects("count: 0\nin-pack: 10\npacks: 1\n");
    packed.path_index = PathIndex::Built;
    assert!(!packed.worth_optimizing());
    packed.path_index = PathIndex::Unavailable;
    assert!(!packed.worth_optimizing());
    packed.path_index = PathIndex::Missing;
    assert!(packed.worth_optimizing());
}

#[test]
fn packs_loose_objects() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("engine");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    for i in 0..3 {
        std::fs::write(root.join(format!("f{i}.txt")), format!("file {i}\n")).unwrap();
        let status = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=Ada",
                "-c",
                "user.email=ada@example.com",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "Add",
            ])
            .current_dir(&root)
            .status()
            .unwrap();
        assert!(status.success());
        let status = std::process::Command::new("git")
            .args(["add", "."])
            .current_dir(&root)
            .status()
            .unwrap();
        assert!(status.success());
    }
    let before = repository.storage_stats().unwrap();
    assert!(before.loose_objects > 0);
    assert_eq!(before.path_index, PathIndex::Missing);
    repository.optimize(false).unwrap();
    let after = repository.storage_stats().unwrap();
    assert_eq!(after.loose_objects, 0);
    assert_eq!(after.packs, 1);
    // gc's commit-graph lacks the changed paths; Optimize adds them, and
    // then has nothing left to do.
    assert_eq!(after.path_index, PathIndex::Built);
    assert!(!after.worth_optimizing());
    // And a reachability bitmap, for exact, quick sizes.
    let bitmaps = || {
        std::fs::read_dir(root.join(".git/objects/pack"))
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|e| e == "bitmap"))
            .count()
    };
    assert_eq!(bitmaps(), 1);

    // A split commit-graph chain counts once every layer has them.
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
            .args(args)
            .current_dir(&root)
            .status()
            .unwrap();
        assert!(status.success());
    };
    std::fs::remove_file(root.join(".git/objects/info/commit-graph")).unwrap();
    git(&[
        "commit-graph",
        "write",
        "--reachable",
        "--split",
        "--no-changed-paths",
    ]);
    assert_eq!(
        repository.storage_stats().unwrap().path_index,
        PathIndex::Missing
    );
    git(&["commit", "-q", "--allow-empty", "-m", "More"]);
    git(&[
        "commit-graph",
        "write",
        "--reachable",
        "--split=replace",
        "--changed-paths",
    ]);
    assert_eq!(
        repository.storage_stats().unwrap().path_index,
        PathIndex::Built
    );

    // Turned off, Git writes none: nothing left to do, and Optimize
    // still works.
    for layer in std::fs::read_dir(root.join(".git/objects/info/commit-graphs")).unwrap() {
        std::fs::remove_file(layer.unwrap().path()).unwrap();
    }
    git(&["config", "core.commitGraph", "false"]);
    repository.optimize(false).unwrap();
    let stats = repository.storage_stats().unwrap();
    assert_eq!(stats.path_index, PathIndex::Unavailable);
    assert!(!stats.worth_optimizing());

    // A choice in the config stands, under either name.
    for key in ["repack.writeBitmaps", "pack.writeBitmaps"] {
        git(&["config", key, "false"]);
        git(&["commit", "-q", "--allow-empty", "-m", "Again"]);
        repository.optimize(false).unwrap();
        assert_eq!(bitmaps(), 0, "{key}");
        git(&["config", "--unset", key]);
        repository.optimize(false).unwrap();
        assert_eq!(bitmaps(), 1, "{key}");
    }
    // A kept pack: Git would copy it into the new one.
    let pack = std::fs::read_dir(root.join(".git/objects/pack"))
        .unwrap()
        .flatten()
        .find(|entry| entry.path().extension().is_some_and(|e| e == "pack"))
        .unwrap()
        .path();
    std::fs::write(pack.with_extension("keep"), "").unwrap();
    git(&["commit", "-q", "--allow-empty", "-m", "Kept"]);
    repository.optimize(false).unwrap();
    // Only the kept pack's own bitmap, none for the new one.
    assert_eq!(bitmaps(), 1);
    assert!(pack.with_extension("bitmap").exists());
    std::fs::remove_file(pack.with_extension("keep")).unwrap();

    // A locked graph doesn't undo the packing.
    git(&["config", "--unset", "core.commitGraph"]);
    std::fs::write(root.join(".git/objects/info/commit-graph.lock"), "").unwrap();
    git(&["commit", "-q", "--allow-empty", "-m", "Loose"]);
    repository.optimize(false).unwrap();
    let stats = repository.storage_stats().unwrap();
    assert_eq!(stats.loose_objects, 0);
    assert_eq!(stats.path_index, PathIndex::Missing);
}

#[test]
fn a_shallow_clone_keeps_no_history_index() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let git = |cwd: &std::path::Path, args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
            .args(args)
            .current_dir(cwd)
            .status()
            .unwrap();
        assert!(status.success());
    };
    std::fs::create_dir(&source).unwrap();
    git(&source, &["init", "-q"]);
    git(&source, &["commit", "-q", "--allow-empty", "-m", "One"]);
    git(&source, &["commit", "-q", "--allow-empty", "-m", "Two"]);
    let url = format!("file://{}", source.display());
    git(
        dir.path(),
        &["clone", "-q", "--depth", "1", &url, "shallow"],
    );
    let repository =
        Repository::open(&Git::locate(None).unwrap(), &dir.path().join("shallow")).unwrap();
    repository.optimize(false).unwrap();
    assert_eq!(
        repository.storage_stats().unwrap().path_index,
        PathIndex::Unavailable
    );
}

#[test]
fn finds_a_missing_object_and_nothing_in_a_healthy_repository() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("quarry");
    let git = Git::locate(None).unwrap();
    let repository = Repository::init(&git, &root, Some("main")).unwrap();
    std::fs::write(root.join("a.txt"), "stone\n").unwrap();
    let run = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    run(&["add", "a.txt"]);
    run(&["commit", "-q", "-m", "Add"]);
    let healthy = repository.check_objects(None).unwrap();
    assert_eq!(healthy.problems, Vec::<String>::new());

    // Lose the file's contents, as a bad disk might.
    let blob = run(&["rev-parse", "HEAD:a.txt"]);
    let path = root.join(".git/objects").join(&blob[..2]).join(&blob[2..]);
    std::fs::remove_file(path).unwrap();
    let damaged = repository.check_objects(None).unwrap();
    assert!(
        damaged
            .problems
            .iter()
            .any(|p| p.contains("missing blob") && p.contains(&blob)),
        "{damaged:?}"
    );
}

#[test]
fn sorts_fsck_output() {
    let check = parse_fsck(
        "Checking object directories\nnotice: HEAD points to an unborn branch (main)\ndangling blob 1234\nwarning in commit abcd: badDate: invalid author/committer line - bad date\nmissing tree 5678\nbroken link from  commit abcd\n              to    tree 5678\n",
        true,
    );
    assert_eq!(check.warnings.len(), 1);
    assert_eq!(
        check.problems,
        [
            "missing tree 5678",
            "broken link from commit abcd to tree 5678"
        ]
    );
    let malformed = parse_fsck(
        "error in commit 0123abcd: missingAuthor: invalid format - expected 'author' line\nmissing blob 99\nmissing blob 99\n",
        true,
    );
    assert_eq!(malformed.malformed.len(), 1);
    assert_eq!(malformed.problems, ["missing blob 99"]);
    assert_eq!(parse_fsck("", false), bonsai_git::ObjectCheck::default());
    assert_eq!(parse_fsck("", true).problems.len(), 1);
}

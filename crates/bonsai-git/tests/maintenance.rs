//! Measuring and packing a repository's objects.

use bonsai_git::{Git, Repository, parse_count_objects, parse_fsck};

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
    assert!(!parse_count_objects("count: 0\npacks: 1\n").worth_optimizing());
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
    repository.optimize(false).unwrap();
    let after = repository.storage_stats().unwrap();
    assert_eq!(after.loose_objects, 0);
    assert_eq!(after.packs, 1);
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

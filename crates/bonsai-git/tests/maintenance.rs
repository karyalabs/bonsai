//! Measuring and packing a repository's objects.

use bonsai_git::{Git, Repository, parse_count_objects};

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

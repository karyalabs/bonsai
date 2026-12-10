use std::path::Path;

use bonsai_git::{DiskUsage, Git, Repository};

fn git(root: &Path, args: &[&str]) -> String {
    let mut full = vec![
        "-c",
        "user.name=Ada",
        "-c",
        "user.email=ada@example.com",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "init.defaultBranch=main",
    ];
    full.extend_from_slice(args);
    let git = Git::locate(None).unwrap();
    git.run(&git.command(full).cwd(root))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned()
}

/// Bytes that don't compress, so their room on disk is about their size.
#[allow(clippy::cast_possible_truncation)]
fn noise(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 56) as u8
        })
        .collect()
}

#[test]
fn says_where_the_room_goes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "Start"]);

    // A branch with a big file of its own.
    git(root, &["switch", "-qc", "assets"]);
    std::fs::write(root.join("big.bin"), noise(1, 200_000)).unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "Add assets"]);
    // A branch whose big file main also has, by a cherry-pick.
    git(root, &["switch", "-q", "main"]);
    git(root, &["switch", "-qc", "picked"]);
    std::fs::write(root.join("shared.bin"), noise(4, 150_000)).unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "Add shared"]);
    git(root, &["switch", "-q", "main"]);
    std::fs::write(root.join("main.txt"), "main\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "Main moves on"]);
    git(root, &["cherry-pick", "picked"]);
    // Two stacked branches sharing a big file: neither holds it alone.
    git(root, &["switch", "-qc", "stack-1"]);
    std::fs::write(root.join("stacked.bin"), noise(5, 120_000)).unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "Stack 1"]);
    git(root, &["switch", "-qc", "stack-2"]);
    std::fs::write(root.join("stack.txt"), "2\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "Stack 2"]);
    git(root, &["switch", "-q", "main"]);
    // A branch with nothing of its own.
    git(root, &["switch", "-q", "main"]);
    git(root, &["branch", "merged"]);
    // A stash.
    std::fs::write(root.join("a.txt"), noise(2, 50_000)).unwrap();
    git(root, &["stash", "-q"]);
    // A commit only the reflog (and so undo) still reaches.
    std::fs::write(root.join("drop.bin"), noise(3, 80_000)).unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "Oops"]);
    git(root, &["reset", "-q", "--hard", "HEAD~1"]);

    let repository = Repository::open(&Git::locate(None).unwrap(), root).unwrap();
    let usage = repository.disk_usage(None, None).unwrap();
    assert!(
        usage
            .branches
            .iter()
            .all(|b| b.bytes < 1_000 || b.name == "assets"),
        "{usage:?}"
    );
    let usage = DiskUsage {
        branches: usage
            .branches
            .into_iter()
            .filter(|b| !b.name.starts_with("stack"))
            .collect(),
        ..usage
    };
    assert_eq!(usage.branches.len(), 2, "{usage:?}");
    assert_eq!(usage.branches[0].name, "assets");
    assert!(usage.branches[0].bytes > 190_000, "{usage:?}");
    // Its file is on main too: only its own commit and tree count.
    assert_eq!(usage.branches[1].name, "picked");
    assert!(usage.branches[1].bytes < 1_000, "{usage:?}");
    assert!((45_000..120_000).contains(&usage.stashes), "{usage:?}");
    assert!((75_000..150_000).contains(&usage.reflog_only), "{usage:?}");
    assert_eq!(usage.unmeasured, 0);
    // Only some branches, as Clean Up asks.
    let usage = repository
        .disk_usage(Some(&["picked".to_owned()]), None)
        .unwrap();
    assert_eq!(usage.branches.len(), 1);
    assert!(usage.branches[0].bytes < 1_000, "{usage:?}");
    assert_eq!((usage.stashes, usage.reflog_only), (0, 0));
}

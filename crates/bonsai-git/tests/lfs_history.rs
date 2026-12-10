use std::path::Path;

use bonsai_git::{Error, Git, LfsMigrateStep, PurgeBlocker, Repository};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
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

/// Bytes that don't compress, so sizes are what they say.
fn noise(len: usize, seed: u8) -> Vec<u8> {
    let mut state = u32::from(seed).wrapping_mul(2_654_435_761) | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state.to_le_bytes()[0]
        })
        .collect()
}

#[test]
fn moves_big_files_in_history_into_lfs() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let root = base.join("app");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    if repository.lfs_version().is_none() {
        eprintln!("Git LFS isn't installed; skipping");
        return;
    }
    git(&root, &["config", "user.name", "Ada"]);
    git(&root, &["config", "user.email", "ada@example.com"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    std::fs::create_dir_all(root.join("art")).unwrap();
    std::fs::write(root.join("art/cover.psd"), noise(700_000, 1)).unwrap();
    std::fs::write(root.join("notes.md"), "notes\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Start"]);
    std::fs::write(root.join("art/cover.psd"), noise(600_000, 2)).unwrap();
    std::fs::write(root.join("song.wav"), noise(200_000, 3)).unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Cover, take two"]);
    git(&root, &["tag", "v1"]);

    let scan = repository.lfs_history_scan(None).unwrap();
    assert!(scan.lfs_installed);
    assert_eq!(scan.blockers, []);
    let patterns: Vec<&str> = scan.candidates.iter().map(|c| c.pattern.as_str()).collect();
    assert_eq!(patterns, ["*.psd"], "*.wav is under a megabyte in all");
    assert_eq!(scan.candidates[0].versions, 2);
    assert_eq!(scan.candidates[0].bytes, 1_300_000);
    assert!(!scan.candidates[0].tracked);

    // A change in progress stops it.
    std::fs::write(root.join("notes.md"), "edited\n").unwrap();
    let error = repository
        .lfs_migrate_history(&["*.psd".into()], &base.join("backups"), &|_| {})
        .unwrap_err();
    assert!(
        matches!(&error, Error::Purge { backup: None, message } if message.contains("Moving files into Git LFS")),
        "{error}"
    );
    assert_eq!(
        repository.lfs_history_scan(None).unwrap().blockers,
        [PurgeBlocker::UncommittedChanges]
    );
    git(&root, &["checkout", "--", "notes.md"]);

    let steps = std::cell::RefCell::new(Vec::new());
    let report = repository
        .lfs_migrate_history(&["*.psd".into()], &base.join("backups"), &|step| {
            steps.borrow_mut().push(step);
        })
        .unwrap();
    assert_eq!(
        *steps.borrow(),
        [
            LfsMigrateStep::Backup,
            LfsMigrateStep::Rewrite,
            LfsMigrateStep::Verify
        ]
    );
    assert_eq!((report.versions, report.bytes), (2, 1_300_000));
    assert!(report.backup.exists());
    let moved: Vec<&str> = report.refs.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(moved, ["refs/heads/main", "refs/tags/v1"]);
    for rev in ["HEAD:art/cover.psd", "HEAD~1:art/cover.psd"] {
        assert!(
            git(&root, &["show", rev]).starts_with("version https://git-lfs"),
            "{rev}"
        );
    }
    assert!(git(&root, &["show", "HEAD:.gitattributes"]).contains("*.psd filter=lfs"));
    assert_eq!(
        std::fs::read(root.join("art/cover.psd")).unwrap(),
        noise(600_000, 2)
    );
    assert_eq!(git(&root, &["status", "--porcelain"]), "");
    assert!(
        repository
            .lfs_history_scan(None)
            .unwrap()
            .candidates
            .iter()
            .all(|c| c.pattern != "*.psd")
    );

    let error = repository
        .lfs_migrate_history(&["*.p,sd".into()], &base.join("backups"), &|_| {})
        .unwrap_err();
    assert!(error.to_string().contains("isn't a pattern"), "{error}");
}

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
    // A remote with the first commit.
    git(base, &["init", "-q", "--bare", "origin.git"]);
    git(&root, &["remote", "add", "origin", "../origin.git"]);
    git(&root, &["push", "-q", "origin", "main"]);
    git(&root, &["fetch", "-q", "origin"]);
    let pushed = git(&root, &["rev-parse", "origin/main"]);
    std::fs::write(root.join("art/cover.psd"), noise(600_000, 2)).unwrap();
    std::fs::write(root.join("song.wav"), noise(200_000, 3)).unwrap();
    std::fs::write(root.join("art/BACK.PSD"), noise(300_000, 4)).unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Cover, take two"]);
    git(&root, &["tag", "v1"]);

    let scan = repository.lfs_history_scan(None).unwrap();
    assert!(scan.lfs_installed);
    assert_eq!(scan.blockers, []);
    let patterns: Vec<&str> = scan.candidates.iter().map(|c| c.pattern.as_str()).collect();
    assert_eq!(patterns, ["*.psd"], "*.wav is under a megabyte in all");
    assert_eq!(scan.candidates[0].versions, 3, "*.PSD counts as *.psd");
    assert_eq!(scan.candidates[0].bytes, 1_600_000);
    assert!(!scan.detached);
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
    // Untracked files don't stop it, and stay.
    std::fs::write(root.join("scratch.txt"), "mine\n").unwrap();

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
    assert_eq!((report.versions, report.bytes), (3, 1_600_000));
    assert!(report.backup.exists());
    let moved: Vec<&str> = report.refs.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(moved, ["refs/heads/main", "refs/tags/v1"]);
    // The remote branch is left for a force push, from its old commit.
    assert_eq!(report.remote_updates.len(), 1);
    let update = &report.remote_updates[0];
    assert_eq!(update.name, "refs/remotes/origin/main");
    assert_eq!(update.old.as_ref().unwrap().as_str(), pushed.trim());
    assert_eq!(git(&root, &["rev-parse", "origin/main"]), pushed);
    // Kept from a prune until it's pushed.
    assert_eq!(
        git(&root, &["rev-parse", "refs/bonsai/lfs-push/origin/main"]).trim(),
        update.new.as_ref().unwrap().as_str()
    );
    assert_eq!(
        git(&root, &["rev-parse", "HEAD~1"]).trim(),
        update.new.as_ref().unwrap().as_str()
    );
    for rev in [
        "HEAD:art/cover.psd",
        "HEAD~1:art/cover.psd",
        "HEAD:art/BACK.PSD",
    ] {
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
    assert_eq!(git(&root, &["status", "--porcelain"]), "?? scratch.txt\n");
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

    // Restoring puts history back and leaves the work tree clean.
    repository.restore_lfs_backup(&report.backup).unwrap();
    assert_eq!(
        git(&root, &["cat-file", "-s", "HEAD:art/cover.psd"]),
        "600000\n"
    );
    assert!(!root.join(".gitattributes").exists());
    assert_eq!(git(&root, &["for-each-ref", "refs/bonsai/lfs-push/"]), "");
    assert_eq!(git(&root, &["status", "--porcelain"]), "?? scratch.txt\n");
}

#[test]
fn refuses_before_any_backup() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let root = base.join("app");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    if repository.lfs_version().is_none() {
        eprintln!("Git LFS isn't installed; skipping");
        return;
    }
    std::fs::write(root.join("a.psd"), noise(300_000, 5)).unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Start"]);
    let backups = base.join("backups");

    // A hook of the repository's own where Git LFS needs its own.
    let hook = root.join(".git/hooks/pre-push");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, "#!/bin/sh\nexit 0\n").unwrap();
    let error = repository
        .lfs_migrate_history(&["*.psd".into()], &backups, &|_| {})
        .unwrap_err();
    assert!(
        matches!(&error, Error::Purge { backup: None, message } if message.contains("already has a pre-push hook")),
        "{error}"
    );

    // One that calls Git LFS already is enough.
    std::fs::write(&hook, "#!/bin/sh\nnpm test\ngit lfs pre-push \"$@\"\n").unwrap();

    std::fs::write(root.join(".gitattributes"), "*.sh text eol=lf\n").unwrap();
    let error = repository
        .lfs_migrate_history(&["*.psd".into()], &backups, &|_| {})
        .unwrap_err();
    assert!(
        error.to_string().contains(".gitattributes isn't committed"),
        "{error}"
    );
    std::fs::remove_file(root.join(".gitattributes")).unwrap();

    git(&root, &["checkout", "-q", "--detach"]);
    assert!(repository.lfs_history_scan(None).unwrap().detached);
    let error = repository
        .lfs_migrate_history(&["*.psd".into()], &backups, &|_| {})
        .unwrap_err();
    assert!(error.to_string().contains("isn't on a branch"), "{error}");
    assert!(!backups.exists());

    git(&root, &["checkout", "-q", "main"]);
    repository
        .lfs_migrate_history(&["*.psd".into()], &backups, &|_| {})
        .unwrap();
    assert!(git(&root, &["show", "HEAD:a.psd"]).starts_with("version https://git-lfs"));
    assert!(std::fs::read_to_string(&hook).unwrap().contains("npm test"));
}

/// Notes are kept by commit hash, and the move rewrites every commit, so
/// each note is copied to the commit that replaced its own.
#[test]
fn notes_stay_on_their_commits_after_the_move() {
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
    std::fs::write(root.join("cover.psd"), noise(700_000, 1)).unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Start"]);
    git(&root, &["notes", "add", "-m", "Reviewed by Grace"]);
    std::fs::write(root.join("cover.psd"), noise(600_000, 2)).unwrap();
    git(&root, &["commit", "-qam", "Cover, take two"]);
    git(&root, &["notes", "add", "-m", "Shipped in 1.0"]);
    assert_eq!(
        git(&root, &["log", "--format=%s: %N", "main"]),
        "Cover, take two: Shipped in 1.0\n\nStart: Reviewed by Grace\n\n"
    );

    repository
        .lfs_migrate_history(&["*.psd".into()], &base.join("backups"), &|_| {})
        .unwrap();

    assert_eq!(
        git(&root, &["log", "--format=%s: %N", "main"]),
        "Cover, take two: Shipped in 1.0\n\nStart: Reviewed by Grace\n\n",
        "the notes fell off the rewritten commits"
    );
}

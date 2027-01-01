use bonsai_git::{Git, NewWorktree, Repository};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

#[test]
fn adds_lists_and_removes_worktrees() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&git(), &root, Some("main")).unwrap();
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    let g = git();
    let run = |args: &[&str]| {
        g.run(&g.command(args.iter().copied()).cwd(&root)).unwrap();
    };
    run(&["add", "."]);
    run(&[
        "-c",
        "user.name=Ada",
        "-c",
        "user.email=ada@example.com",
        "commit",
        "-qm",
        "base",
    ]);
    run(&["branch", "feature"]);

    let login = dir.path().join("repo-login");
    repository
        .add_worktree(
            &login,
            &NewWorktree::NewBranch {
                name: "login".into(),
                start: None,
            },
        )
        .unwrap();
    let feature = dir.path().join("repo-feature");
    repository
        .add_worktree(&feature, &NewWorktree::Branch("feature".into()))
        .unwrap();
    // A branch can be checked out in one worktree only.
    assert!(
        repository
            .add_worktree(
                &dir.path().join("again"),
                &NewWorktree::Branch("main".into())
            )
            .is_err()
    );

    let list = repository.worktrees().unwrap();
    let branches: Vec<_> = list.iter().map(|w| w.branch.as_deref()).collect();
    // Git lists linked worktrees by path.
    assert_eq!(branches, [Some("main"), Some("feature"), Some("login")]);
    assert!(list[0].main && !list[1].main);
    assert!(login.join("a.txt").exists());
    assert_eq!(repository.snapshot().unwrap().worktrees, list);

    // A worktree with changes needs force.
    std::fs::write(feature.join("new.txt"), "x\n").unwrap();
    assert!(repository.remove_worktree(&feature, false).is_err());
    repository.remove_worktree(&feature, true).unwrap();
    repository.remove_worktree(&login, false).unwrap();
    assert_eq!(repository.worktrees().unwrap().len(), 1);
    assert!(!login.exists());
}

#[test]
fn locks_moves_and_repairs_worktrees() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&git(), &root, Some("main")).unwrap();
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    let g = git();
    let run = |args: &[&str]| {
        g.run(&g.command(args.iter().copied()).cwd(&root)).unwrap();
    };
    run(&["add", "."]);
    run(&[
        "-c",
        "user.name=Ada",
        "-c",
        "user.email=ada@example.com",
        "commit",
        "-qm",
        "base",
    ]);
    let first = dir.path().join("repo-login");
    repository
        .add_worktree(
            &first,
            &NewWorktree::NewBranch {
                name: "login".into(),
                start: None,
            },
        )
        .unwrap();
    let entry = |repository: &Repository| repository.worktrees().unwrap().pop().unwrap();

    repository.lock_worktree(&first).unwrap();
    assert!(entry(&repository).locked.is_some());
    let moved = dir.path().join("login moved");
    assert!(repository.move_worktree(&first, &moved).is_err(), "locked");
    repository.unlock_worktree(&first).unwrap();
    assert!(entry(&repository).locked.is_none());

    // Not onto something that exists.
    assert!(repository.move_worktree(&first, &root).is_err());
    repository.move_worktree(&first, &moved).unwrap();
    assert_eq!(entry(&repository).path, moved.canonicalize().unwrap());
    assert!(moved.join("a.txt").exists() && !first.exists());

    // Moved by hand, it shows as missing until it's found again.
    let by_hand = dir.path().join("by-hand");
    std::fs::rename(&moved, &by_hand).unwrap();
    assert!(entry(&repository).prunable);
    let missing = entry(&repository).path;
    repository.repair_worktree(&missing, &by_hand).unwrap();
    let found = entry(&repository);
    assert!(!found.prunable);
    assert_eq!(found.path, by_hand.canonicalize().unwrap());

    // A folder that isn't one of ours is refused.
    let other = dir.path().join("other");
    Repository::init(&git(), &other, Some("main")).unwrap();
    assert!(repository.repair_worktree(&missing, &other).is_err());

    // When the repository moved as well, the worktree is still found.
    let lost = entry(&repository).path;
    std::fs::rename(&by_hand, dir.path().join("lost")).unwrap();
    let moved_root = dir.path().join("repo2");
    std::fs::rename(&root, &moved_root).unwrap();
    let repository = Repository::open(&git(), &moved_root).unwrap();
    repository
        .repair_worktree(&lost, &dir.path().join("lost"))
        .unwrap();
    assert!(!entry(&repository).prunable);
}

/// A worktree made detached (Bonsai's "a revision, detached") with commits
/// made there: no branch has them, and its reflog goes with it. The
/// confirmation says "Its branch and commits stay in this repository."
#[test]
fn removing_a_detached_worktree_keeps_its_commits() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&git(), &root, Some("main")).unwrap();
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    let g = git();
    let run = |cwd: &std::path::Path, args: &[&str]| {
        let mut all = vec!["-c", "user.name=Ada", "-c", "user.email=ada@example.com"];
        all.extend_from_slice(args);
        g.run(&g.command(all).cwd(cwd))
            .unwrap()
            .stdout_lossy()
            .trim()
            .to_owned()
    };
    run(&root, &["add", "."]);
    run(&root, &["commit", "-qm", "base"]);

    let tryout = dir.path().join("repo-tryout");
    repository
        .add_worktree(&tryout, &NewWorktree::Detached("HEAD".into()))
        .unwrap();
    std::fs::write(tryout.join("a.txt"), "a day's work\n").unwrap();
    run(&tryout, &["commit", "-qam", "A day's work"]);
    let work = run(&tryout, &["rev-parse", "HEAD"]);

    // Clean, so nothing asks twice.
    let removed = repository.remove_worktree(&tryout, false);
    let kept = run(&root, &["rev-list", "--all", "--reflog"])
        .lines()
        .any(|oid| oid == work);
    assert!(
        removed.is_err() || kept,
        "the worktree was removed and nothing names commit {work} any more"
    );
    // The refusal names the commit and says what to do, forced or not.
    let refused = removed.unwrap_err().to_string();
    assert!(refused.contains("A day's work"), "{refused}");
    assert!(refused.contains("Make a branch"), "{refused}");
    assert!(repository.remove_worktree(&tryout, true).is_err());
    run(&tryout, &["switch", "-qc", "tryout"]);
    repository.remove_worktree(&tryout, false).unwrap();
    assert!(!tryout.exists());
}

/// The same when only the folder went: forgetting the worktree would
/// forget its commits.
#[test]
fn forgetting_a_missing_detached_worktree_keeps_its_commits() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&git(), &root, Some("main")).unwrap();
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    let g = git();
    let run = |cwd: &std::path::Path, args: &[&str]| {
        let mut all = vec!["-c", "user.name=Ada", "-c", "user.email=ada@example.com"];
        all.extend_from_slice(args);
        g.run(&g.command(all).cwd(cwd))
            .unwrap()
            .stdout_lossy()
            .trim()
            .to_owned()
    };
    run(&root, &["add", "."]);
    run(&root, &["commit", "-qm", "base"]);
    let tryout = dir.path().join("repo-tryout");
    repository
        .add_worktree(&tryout, &NewWorktree::Detached("HEAD".into()))
        .unwrap();
    std::fs::write(tryout.join("a.txt"), "a day's work\n").unwrap();
    run(&tryout, &["commit", "-qam", "A day's work"]);
    let work = run(&tryout, &["rev-parse", "HEAD"]);
    std::fs::remove_dir_all(&tryout).unwrap();

    let refused = repository.prune_worktrees().unwrap_err().to_string();
    assert!(refused.contains("A day's work"), "{refused}");
    assert!(refused.contains(&work[..7]), "{refused}");
    assert_eq!(repository.worktrees().unwrap().len(), 2);

    // With a branch for them, it's forgotten.
    run(&root, &["branch", "tryout", &work]);
    repository.prune_worktrees().unwrap();
    assert_eq!(repository.worktrees().unwrap().len(), 1);
}

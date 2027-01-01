use std::path::Path;

use bonsai_git::{Git, Repository, defaults_moved};

fn git(root: &Path, args: &[&str]) -> String {
    let mut full = vec![
        "-c",
        "user.name=Ada",
        "-c",
        "user.email=ada@example.com",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "init.defaultBranch=master",
        "-c",
        "protocol.file.allow=always",
    ];
    full.extend_from_slice(args);
    let git = Git::locate(None).unwrap();
    git.run(&git.command(full).cwd(root))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned()
}

/// A bare "server" with `master`, and a clone of it.
fn server_and_clone(dir: &Path) -> (std::path::PathBuf, Repository) {
    let server = dir.join("server.git");
    let seed = dir.join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    git(&seed, &["init", "-q"]);
    std::fs::write(seed.join("a.txt"), "a\n").unwrap();
    git(&seed, &["add", "a.txt"]);
    git(&seed, &["commit", "-qm", "Start"]);
    git(dir, &["clone", "-q", "--bare", "seed", "server.git"]);
    git(dir, &["clone", "-q", "server.git", "work"]);
    let repository = Repository::open(&Git::locate(None).unwrap(), &dir.join("work")).unwrap();
    (server, repository)
}

#[test]
fn follows_a_default_branch_the_remote_renamed() {
    let dir = tempfile::tempdir().unwrap();
    let (server, repository) = server_and_clone(dir.path());
    let work = dir.path().join("work");
    // The host renames master to main.
    git(&server, &["branch", "-m", "master", "main"]);
    git(&server, &["symbolic-ref", "HEAD", "refs/heads/main"]);

    repository.fetch(Some("origin"), true, None, None).unwrap();
    let snapshot = repository.snapshot().unwrap();
    assert_eq!(
        snapshot.remote_heads.get("origin").map(String::as_str),
        Some("main")
    );
    let moved = defaults_moved(&snapshot);
    assert_eq!(moved.len(), 1, "{moved:?}");
    assert_eq!(moved[0].branch, "master");
    assert_eq!(moved[0].new, "main");
    assert!(moved[0].renames());

    repository.follow_default_branch(&moved[0]).unwrap();
    assert_eq!(git(&work, &["branch", "--show-current"]), "main");
    assert_eq!(
        git(&work, &["rev-parse", "--abbrev-ref", "main@{upstream}"]),
        "origin/main"
    );
    assert_eq!(defaults_moved(&repository.snapshot().unwrap()), Vec::new());
    // Nothing tracks master any more, so the rename is forgotten.
    let git_bin = Git::locate(None).unwrap();
    assert!(
        git_bin
            .run(
                &git_bin
                    .command(["config", "remote.origin.bonsaiRenamedFrom"])
                    .cwd(&work)
            )
            .is_err()
    );
    // Following twice is refused rather than doing something else.
    assert!(repository.follow_default_branch(&moved[0]).is_err());
}

#[test]
fn another_branch_tracking_the_old_default_only_tracks_the_new_one() {
    let dir = tempfile::tempdir().unwrap();
    let (server, repository) = server_and_clone(dir.path());
    let work = dir.path().join("work");
    git(&work, &["branch", "-q", "--track", "dev", "origin/master"]);
    // A local main already exists, so master can't take the name.
    git(&work, &["branch", "-q", "main"]);
    git(&server, &["branch", "-m", "master", "main"]);
    git(&server, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    repository.fetch(None, true, None, None).unwrap();

    let moved = defaults_moved(&repository.snapshot().unwrap());
    assert_eq!(
        moved.iter().map(|m| m.branch.as_str()).collect::<Vec<_>>(),
        ["dev"]
    );
    assert_eq!(moved[0].action(), "Track origin/main from dev");
    repository.follow_default_branch(&moved[0]).unwrap();
    assert_eq!(
        git(&work, &["rev-parse", "--abbrev-ref", "dev@{upstream}"]),
        "origin/main"
    );
}

#[test]
fn a_remote_added_by_hand_gets_its_default_branch_on_fetch() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _) = server_and_clone(dir.path());
    let other = dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    git(&other, &["init", "-q"]);
    git(
        &other,
        &["remote", "add", "origin", server.to_str().unwrap()],
    );
    let repository = Repository::open(&Git::locate(None).unwrap(), &other).unwrap();
    repository.fetch(None, true, None, None).unwrap();
    assert_eq!(
        git(&other, &["symbolic-ref", "refs/remotes/origin/HEAD"]),
        "refs/remotes/origin/master"
    );
    assert_eq!(
        repository.update_remote_head("origin", None).unwrap(),
        "master"
    );
}

#[test]
fn a_merged_and_deleted_branch_is_no_rename() {
    let dir = tempfile::tempdir().unwrap();
    let (server, repository) = server_and_clone(dir.path());
    let work = dir.path().join("work");
    git(&work, &["switch", "-qc", "fix"]);
    git(&work, &["push", "-qu", "origin", "fix"]);
    git(&server, &["branch", "-D", "fix"]);
    repository.fetch(None, true, None, None).unwrap();
    let snapshot = repository.snapshot().unwrap();
    assert!(
        snapshot
            .branches
            .iter()
            .any(|b| b.name == "fix" && b.upstream.as_ref().is_some_and(|u| u.gone))
    );
    assert_eq!(defaults_moved(&snapshot), Vec::new());
}

#[test]
fn a_remote_without_a_default_is_asked_once() {
    let dir = tempfile::tempdir().unwrap();
    let (server, repository) = server_and_clone(dir.path());
    let work = dir.path().join("work");
    // The server's HEAD names a branch it doesn't have.
    git(&server, &["symbolic-ref", "HEAD", "refs/heads/nowhere"]);
    git(&work, &["remote", "set-head", "origin", "-d"]);
    repository.fetch(None, true, None, None).unwrap();
    assert_eq!(
        git(&work, &["config", "remote.origin.bonsaiHeadAsked"]),
        "(none)"
    );
    // Taken away on purpose after that: Bonsai leaves it alone.
    git(&server, &["symbolic-ref", "HEAD", "refs/heads/master"]);
    repository.fetch(None, true, None, None).unwrap();
    // Asking again would have found master and dropped the note.
    assert_eq!(
        git(&work, &["config", "remote.origin.bonsaiHeadAsked"]),
        "(none)"
    );
    let git_bin = Git::locate(None).unwrap();
    let head = git_bin
        .run(
            &git_bin
                .command(["symbolic-ref", "-q", "refs/remotes/origin/HEAD"])
                .cwd(&work),
        )
        .map(|output| output.stdout_lossy().trim().to_owned());
    if git_bin.version() >= bonsai_git::GitVersion::new(2, 48, 0) {
        // Git's own fetch sets a missing one since 2.48
        // (`remote.<name>.followRemoteHEAD`, `create` unless set).
        assert_eq!(head.ok().as_deref(), Some("refs/remotes/origin/master"));
    } else {
        assert!(head.is_err(), "{head:?}");
    }
}

#[test]
fn a_rename_fetched_without_pruning_shows_once_pruned() {
    let dir = tempfile::tempdir().unwrap();
    let (server, repository) = server_and_clone(dir.path());
    git(&server, &["branch", "-m", "master", "main"]);
    git(&server, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    repository.fetch(None, false, None, None).unwrap();
    assert_eq!(defaults_moved(&repository.snapshot().unwrap()), Vec::new());
    repository.fetch(None, true, None, None).unwrap();
    let moved = defaults_moved(&repository.snapshot().unwrap());
    assert_eq!(moved.len(), 1, "{moved:?}");
    assert_eq!(
        (moved[0].old.as_str(), moved[0].new.as_str()),
        ("master", "main")
    );
}

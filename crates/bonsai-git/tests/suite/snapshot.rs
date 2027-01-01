use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
};

use bonsai_git::{ChangeKind, ConflictKind, EntryStatus, Git, Head, InProgress, Oid, Repository};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

/// Runs git in `dir` with a fixed identity, panicking on failure.
fn sh(dir: &Path, args: &[&str]) -> String {
    let git = git();
    let mut all = vec![
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "-c",
        "commit.gpgsign=false",
    ];
    all.extend_from_slice(args);
    git.run(&git.command(all).cwd(dir))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned()
}

fn write(dir: &Path, path: &str, contents: &str) {
    let path = dir.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

fn repo() -> (tempfile::TempDir, Repository) {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    (dir, repository)
}

fn commit(dir: &Path, path: &str, contents: &str, message: &str) {
    write(dir, path, contents);
    sh(dir, &["add", "--", path]);
    sh(dir, &["commit", "-q", "-m", message]);
}

#[test]
fn an_unborn_branch_has_no_commit() {
    let (dir, repository) = repo();
    write(dir.path(), "README.md", "hi");
    let snapshot = repository.snapshot().unwrap();
    assert_eq!(
        snapshot.head,
        Head::Branch {
            name: "main".into(),
            oid: None
        }
    );
    assert_eq!(snapshot.changes.len(), 1);
    assert_eq!(snapshot.changes[0].kind, ChangeKind::Untracked);
    assert_eq!(snapshot.branches.len(), 0);
    assert_eq!(snapshot.remotes.len(), 0);
    assert_eq!(snapshot.operation, None);
}

#[test]
fn reads_changes_refs_remotes_and_stashes() {
    let (dir, repository) = repo();
    let d = dir.path();
    commit(d, "a.txt", "one\n", "one");
    commit(d, "b.txt", "two\n", "two");
    sh(d, &["tag", "light"]);
    sh(d, &["tag", "-a", "v1", "-m", "release"]);
    sh(d, &["branch", "feature/x"]);

    // A bare remote to track.
    let remote = tempfile::tempdir().unwrap();
    sh(remote.path(), &["init", "--bare", "-q"]);
    sh(
        d,
        &["remote", "add", "origin", remote.path().to_str().unwrap()],
    );
    sh(d, &["push", "-q", "-u", "origin", "main"]);
    commit(d, "c.txt", "three\n", "three");

    write(d, "a.txt", "one changed\n");
    sh(d, &["stash", "push", "-q", "-m", "tidy"]);
    write(d, "a.txt", "staged\n");
    sh(d, &["add", "a.txt"]);
    write(d, "a.txt", "staged then edited\n");
    sh(d, &["mv", "b.txt", "renamed.txt"]);
    write(d, "new dir/untracked.txt", "x");

    let snapshot = repository.snapshot().unwrap();
    let Head::Branch {
        name,
        oid: Some(oid),
    } = &snapshot.head
    else {
        panic!("expected main, got {:?}", snapshot.head);
    };
    assert_eq!(name, "main");
    assert_eq!(oid, &Oid::new(sh(d, &["rev-parse", "HEAD"])));

    let a = snapshot
        .changes
        .iter()
        .find(|c| c.path == Path::new("a.txt"))
        .unwrap();
    assert!(a.is_staged() && a.is_unstaged());
    let renamed = snapshot
        .changes
        .iter()
        .find(|c| c.path == Path::new("renamed.txt"))
        .unwrap();
    assert_eq!(renamed.original_path.as_deref(), Some(Path::new("b.txt")));
    assert!(matches!(
        renamed.kind,
        ChangeKind::Tracked {
            index: Some(EntryStatus::Renamed),
            ..
        }
    ));
    assert!(
        snapshot.changes.iter().any(
            |c| c.path == Path::new("new dir/untracked.txt") && c.kind == ChangeKind::Untracked
        )
    );

    let main = snapshot.branches.iter().find(|b| b.name == "main").unwrap();
    assert!(main.is_head);
    let upstream = main.upstream.as_ref().unwrap();
    assert_eq!(upstream.name, "origin/main");
    assert_eq!((upstream.ahead, upstream.behind), (1, 0));
    assert!(
        snapshot
            .branches
            .iter()
            .any(|b| b.name == "feature/x" && !b.is_head)
    );
    assert_eq!(snapshot.remote_branches.len(), 1);
    assert_eq!(snapshot.remote_branches[0].remote, "origin");

    let v1 = snapshot.tags.iter().find(|t| t.name == "v1").unwrap();
    let light = snapshot.tags.iter().find(|t| t.name == "light").unwrap();
    assert!(v1.annotated && !light.annotated);
    assert_eq!(
        v1.target, light.target,
        "annotated tags are peeled to the commit"
    );

    assert_eq!(snapshot.remotes.len(), 1);
    assert_eq!(snapshot.remotes[0].name, "origin");
    assert_eq!(snapshot.stashes.len(), 1);
    assert!(snapshot.stashes[0].message.contains("tidy"));
}

#[test]
fn a_detached_head_is_reported() {
    let (dir, repository) = repo();
    commit(dir.path(), "a.txt", "1", "one");
    commit(dir.path(), "a.txt", "2", "two");
    sh(dir.path(), &["checkout", "-q", "--detach", "HEAD~1"]);
    let snapshot = repository.snapshot().unwrap();
    assert_eq!(
        snapshot.head,
        Head::Detached {
            oid: Oid::new(sh(dir.path(), &["rev-parse", "HEAD"]))
        }
    );
}

fn conflicting_branches(dir: &Path) {
    commit(dir, "f.txt", "base\n", "base");
    sh(dir, &["checkout", "-q", "-b", "other"]);
    commit(dir, "f.txt", "theirs\n", "theirs");
    sh(dir, &["checkout", "-q", "main"]);
    commit(dir, "f.txt", "ours\n", "ours");
}

#[test]
fn a_conflicted_merge_is_in_progress() {
    let (dir, repository) = repo();
    conflicting_branches(dir.path());
    let git = git();
    let merge = git
        .run_unchecked(
            &git.command([
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@e",
                "merge",
                "other",
            ])
            .cwd(dir.path()),
        )
        .unwrap();
    assert!(!merge.status.success());

    let snapshot = repository.snapshot().unwrap();
    assert_eq!(snapshot.operation, Some(InProgress::Merge));
    let conflict = snapshot
        .changes
        .iter()
        .find(|c| c.path == Path::new("f.txt"))
        .unwrap();
    assert_eq!(
        conflict.kind,
        ChangeKind::Conflicted(ConflictKind::BothModified)
    );
    assert!(!conflict.is_staged());
}

#[test]
fn a_stopped_rebase_is_in_progress() {
    let (dir, repository) = repo();
    conflicting_branches(dir.path());
    let git = git();
    let rebase = git
        .run_unchecked(
            &git.command([
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@e",
                "rebase",
                "other",
            ])
            .cwd(dir.path()),
        )
        .unwrap();
    assert!(!rebase.status.success());
    assert_eq!(
        repository.snapshot().unwrap().operation,
        Some(InProgress::Rebase)
    );
}

#[test]
fn a_bare_repository_has_refs_but_no_changes() {
    let (dir, _) = repo();
    commit(dir.path(), "a.txt", "1", "one");
    let bare = tempfile::tempdir().unwrap();
    let bare_path: PathBuf = bare.path().join("b.git");
    sh(
        dir.path(),
        &["clone", "-q", "--bare", ".", bare_path.to_str().unwrap()],
    );
    let repository = Repository::open(&git(), &bare_path).unwrap();
    let snapshot = repository.snapshot().unwrap();
    assert!(matches!(snapshot.head, Head::Branch { ref name, oid: Some(_) } if name == "main"));
    assert_eq!(snapshot.changes.len(), 0);
    assert_eq!(snapshot.branches.len(), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn non_utf8_paths_survive() {
    use std::os::unix::ffi::OsStrExt as _;
    let (dir, repository) = repo();
    let name = std::ffi::OsStr::from_bytes(b"caf\xe9.txt");
    std::fs::write(dir.path().join(name), "x").unwrap();
    let snapshot = repository.snapshot().unwrap();
    assert_eq!(snapshot.changes[0].path, Path::new(name));
}

#[test]
fn a_summary_counts_changes_and_reads_the_branch() {
    let (dir, repository) = repo();
    let root = dir.path();
    commit(root, "a.txt", "1", "First");
    let upstream = tempfile::tempdir().unwrap();
    sh(upstream.path(), &["init", "-q", "--bare"]);
    sh(
        root,
        &["remote", "add", "origin", upstream.path().to_str().unwrap()],
    );
    sh(root, &["push", "-q", "-u", "origin", "main"]);
    commit(root, "b.txt", "2", "Second");
    write(root, "a.txt", "changed");
    write(root, "new/one.txt", "x");
    write(root, "new/two.txt", "y");

    let summary = repository.summary().unwrap();
    assert_eq!(summary.branch.as_deref(), Some("main"));
    // The untracked folder counts once.
    assert_eq!(summary.changes, 2);
    assert_eq!(summary.ahead_behind, Some((1, 0)));

    sh(root, &["checkout", "-q", "--detach"]);
    assert_eq!(repository.summary().unwrap().branch, None);
}

/// Each branch's name and how it compares with its upstream, as the
/// snapshot has it, checked against what Git itself says now.
fn tracking(repo: &Repository) -> Vec<(String, String)> {
    let found: Vec<(String, String)> = repo
        .snapshot()
        .unwrap()
        .branches
        .iter()
        .map(|branch| {
            let upstream = branch.upstream.as_ref().unwrap();
            let track = match (upstream.gone, upstream.ahead, upstream.behind) {
                (true, ..) => "gone".to_owned(),
                (_, 0, 0) => String::new(),
                (_, ahead, 0) => format!("ahead {ahead}"),
                (_, 0, behind) => format!("behind {behind}"),
                (_, ahead, behind) => format!("ahead {ahead}, behind {behind}"),
            };
            (branch.name.clone(), track)
        })
        .collect();
    let git: Vec<(String, String)> = sh(
        repo.root(),
        &[
            "for-each-ref",
            "--format=%(refname:short)=%(upstream:track,nobracket)",
            "refs/heads/",
        ],
    )
    .lines()
    .map(|line| {
        let (name, track) = line.split_once('=').unwrap();
        (name.to_owned(), track.to_owned())
    })
    .collect();
    assert_eq!(found, git);
    found
}

#[test]
fn kept_tracking_counts_follow_every_move() {
    let (_temp, repo) = repo();
    let dir = repo.root();
    for n in 0..5 {
        commit(dir, "a.txt", &format!("{n}\n"), &format!("Commit {n}"));
    }
    sh(dir, &["config", "remote.origin.url", "/nowhere"]);
    sh(
        dir,
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ],
    );
    let track = |name: &str, upstream: &str| {
        sh(dir, &["config", &format!("branch.{name}.remote"), "origin"]);
        sh(
            dir,
            &[
                "config",
                &format!("branch.{name}.merge"),
                &format!("refs/heads/{upstream}"),
            ],
        );
    };
    let head = sh(dir, &["symbolic-ref", "--short", "HEAD"]);
    let head = head.trim();
    track(head, "trunk");
    sh(dir, &["update-ref", "refs/remotes/origin/trunk", "HEAD~2"]);
    let of = |found: &[(String, String)], name: &str| {
        found.iter().find(|(n, _)| n == name).unwrap().1.clone()
    };
    assert_eq!(of(&tracking(&repo), head), "ahead 2");
    // The same commits again, from what was kept.
    assert_eq!(of(&tracking(&repo), head), "ahead 2");

    // The branch moves, then its upstream does.
    commit(dir, "a.txt", "more\n", "More");
    assert_eq!(of(&tracking(&repo), head), "ahead 3");
    sh(dir, &["branch", "side", "HEAD~3"]);
    track("side", "trunk");
    sh(dir, &["update-ref", "refs/remotes/origin/trunk", "HEAD"]);
    let found = tracking(&repo);
    assert_eq!(of(&found, head), "");
    assert_eq!(of(&found, "side"), "behind 3");

    // Its upstream goes, and comes back.
    sh(dir, &["update-ref", "-d", "refs/remotes/origin/trunk"]);
    assert_eq!(of(&tracking(&repo), "side"), "gone");
    sh(dir, &["update-ref", "refs/remotes/origin/trunk", "HEAD"]);
    assert_eq!(of(&tracking(&repo), "side"), "behind 3");

    // The same two commits, with fewer between them.
    sh(dir, &["replace", "--graft", "HEAD", "HEAD~3"]);
    assert_eq!(of(&tracking(&repo), "side"), "behind 1");
    sh(dir, &["replace", "-d", "HEAD"]);
    assert_eq!(of(&tracking(&repo), "side"), "behind 3");
    let cut = sh(dir, &["rev-parse", "HEAD~1"]);
    std::fs::write(repo.git_dir().join("shallow"), cut).unwrap();
    assert_eq!(of(&tracking(&repo), "side"), "ahead 3, behind 2");
    std::fs::remove_file(repo.git_dir().join("shallow")).unwrap();
    assert_eq!(of(&tracking(&repo), "side"), "behind 3");
}

#[test]
fn counts_many_branches_against_their_upstreams() {
    let (_temp, repo) = repo();
    let dir = repo.root();
    for n in 0..4 {
        commit(dir, "a.txt", &format!("{n}\n"), &format!("Commit {n}"));
    }
    let head = sh(dir, &["symbolic-ref", "--short", "HEAD"]);
    let head = head.trim();
    let mut config = std::fs::read_to_string(repo.git_dir().join("config")).unwrap();
    let mut refs = String::new();
    let commits: Vec<String> = (0..4)
        .map(|n| {
            sh(dir, &["rev-parse", &format!("HEAD~{n}")])
                .trim()
                .to_owned()
        })
        .collect();
    for n in 0..100 {
        let _ = writeln!(refs, "create refs/heads/many/b{n} {}", commits[n % 4]);
        let _ = writeln!(
            config,
            "[branch \"many/b{n}\"]\n\tremote = .\n\tmerge = refs/heads/{head}"
        );
    }
    let _ = writeln!(
        config,
        "[branch \"{head}\"]\n\tremote = .\n\tmerge = refs/heads/many/b2"
    );
    std::fs::write(repo.git_dir().join("config"), config).unwrap();
    let list = repo.git_dir().join("list");
    std::fs::write(&list, refs).unwrap();
    let status = std::process::Command::new("git")
        .args(["update-ref", "--stdin"])
        .current_dir(dir)
        .stdin(std::fs::File::open(&list).unwrap())
        .status()
        .unwrap();
    assert!(status.success());
    let found = tracking(&repo);
    assert_eq!(found.len(), 101);
    assert_eq!(found, tracking(&repo));
}

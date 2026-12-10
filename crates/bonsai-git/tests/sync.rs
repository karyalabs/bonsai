use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use bonsai_git::{Git, PullMode, PushRequest, Repository, SyncFailure};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str]) -> String {
    git()
        .run(&git().command(args.iter().copied()).cwd(path))
        .unwrap()
        .stdout_lossy()
}

fn configure(root: &Path) {
    for (key, value) in [
        ("user.name", "Ada"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(root, &["config", key, value]);
    }
}

fn commit(root: &Path, file: &str, contents: &str) {
    std::fs::write(root.join(file), contents).unwrap();
    run(root, &["add", "--all"]);
    run(root, &["commit", "-qm", file]);
}

/// A bare remote and two clones of it, `a` and `b`, with one commit.
struct Setup {
    _dirs: Vec<tempfile::TempDir>,
    remote: std::path::PathBuf,
    a: Repository,
    b: Repository,
}

fn setup() -> Setup {
    let remote = tempfile::tempdir().unwrap();
    run(remote.path(), &["init", "-q", "--bare", "-b", "main"]);
    let a = tempfile::tempdir().unwrap();
    let repo_a = Repository::init(&git(), a.path(), Some("main")).unwrap();
    configure(a.path());
    commit(a.path(), "one.txt", "1");
    repo_a
        .add_remote("origin", remote.path().to_str().unwrap())
        .unwrap();
    repo_a
        .push(
            &PushRequest::new("origin", "main").set_upstream(),
            None,
            None,
        )
        .unwrap();
    let b = tempfile::tempdir().unwrap();
    run(
        b.path(),
        &["clone", "-q", remote.path().to_str().unwrap(), "."],
    );
    configure(b.path());
    let repo_b = Repository::open(&git(), b.path()).unwrap();
    Setup {
        remote: remote.path().to_path_buf(),
        _dirs: vec![remote, a, b],
        a: repo_a,
        b: repo_b,
    }
}

fn upstream(repository: &Repository, branch: &str) -> Option<(String, u32, u32)> {
    repository
        .snapshot()
        .unwrap()
        .branches
        .into_iter()
        .find(|b| b.name == branch)?
        .upstream
        .map(|u| (u.name, u.ahead, u.behind))
}

#[test]
fn fetches_pulls_and_pushes() {
    let s = setup();
    assert_eq!(upstream(&s.a, "main"), Some(("origin/main".into(), 0, 0)));

    commit(s.b.root(), "two.txt", "2");
    s.b.push(&PushRequest::new("origin", "main"), None, None)
        .unwrap();

    let updates = Arc::new(Mutex::new(0));
    let counter = updates.clone();
    s.a.fetch(
        None,
        true,
        Some(Arc::new(move |_| *counter.lock().unwrap() += 1)),
        None,
    )
    .unwrap();
    assert_eq!(upstream(&s.a, "main"), Some(("origin/main".into(), 0, 1)));

    s.a.pull(PullMode::FastForwardOnly, None, None).unwrap();
    assert!(s.a.root().join("two.txt").exists());
    assert_eq!(upstream(&s.a, "main"), Some(("origin/main".into(), 0, 0)));
}

#[test]
fn a_rejected_push_explains_itself_and_pull_combines() {
    let s = setup();
    commit(s.b.root(), "theirs.txt", "b");
    s.b.push(&PushRequest::new("origin", "main"), None, None)
        .unwrap();
    commit(s.a.root(), "ours.txt", "a");

    let error =
        s.a.push(&PushRequest::new("origin", "main"), None, None)
            .unwrap_err();
    assert_eq!(error.sync_failure(), Some(SyncFailure::Rejected));
    assert!(error.to_string().contains("Pull first"), "{error}");

    let error = s.a.pull(PullMode::FastForwardOnly, None, None).unwrap_err();
    assert_eq!(error.sync_failure(), Some(SyncFailure::Diverged));

    s.a.pull(PullMode::Rebase, None, None).unwrap();
    assert_eq!(upstream(&s.a, "main"), Some(("origin/main".into(), 1, 0)));
    s.a.push(&PushRequest::new("origin", "main"), None, None)
        .unwrap();
    assert_eq!(
        run(&s.remote, &["log", "-1", "--format=%s", "main"]).trim(),
        "ours.txt"
    );
}

#[test]
fn pull_keeps_uncommitted_changes_to_the_files_it_updates() {
    let s = setup();
    commit(s.b.root(), "list.txt", "a\nb\nc\nd\ne\n");
    s.b.push(&PushRequest::new("origin", "main"), None, None)
        .unwrap();
    s.a.pull(PullMode::FastForwardOnly, None, None).unwrap();

    for (mode, theirs) in [(PullMode::Merge, "A"), (PullMode::Rebase, "B")] {
        let first = format!("{theirs}\nb\nc\nd\ne\n");
        commit(s.b.root(), "list.txt", &first);
        s.b.push(&PushRequest::new("origin", "main"), None, None)
            .unwrap();
        // Unsaved work at the other end of the file the pull changes, and
        // a staged change to another file, which stays staged.
        let ours = std::fs::read_to_string(s.a.root().join("list.txt"))
            .unwrap()
            .replace('e', "mine");
        std::fs::write(s.a.root().join("list.txt"), ours).unwrap();
        std::fs::write(s.a.root().join("one.txt"), theirs).unwrap();
        run(s.a.root(), &["add", "one.txt"]);

        s.a.pull(mode, None, None).unwrap();
        assert_eq!(
            std::fs::read_to_string(s.a.root().join("list.txt")).unwrap(),
            format!("{theirs}\nb\nc\nd\nmine\n")
        );
        assert_eq!(run(s.a.root(), &["stash", "list"]), "");
        assert_eq!(
            run(s.a.root(), &["status", "--porcelain"]),
            " M list.txt\nM  one.txt\n"
        );
        run(s.a.root(), &["reset", "-q", "--hard"]);
    }
}

#[test]
fn a_pull_that_stops_on_conflicts_says_so() {
    let s = setup();
    commit(s.b.root(), "one.txt", "theirs");
    s.b.push(&PushRequest::new("origin", "main"), None, None)
        .unwrap();
    commit(s.a.root(), "one.txt", "ours");
    let error = s.a.pull(PullMode::Merge, None, None).unwrap_err();
    assert_eq!(error.sync_failure(), Some(SyncFailure::Conflicts));
    assert!(error.to_string().starts_with("Pulled, but"), "{error}");
}

#[test]
fn changes_that_clash_with_a_pull_wait_in_the_stash() {
    let s = setup();
    commit(s.b.root(), "one.txt", "theirs");
    s.b.push(&PushRequest::new("origin", "main"), None, None)
        .unwrap();
    std::fs::write(s.a.root().join("one.txt"), "mine").unwrap();
    let error = s.a.pull(PullMode::Merge, None, None).unwrap_err();
    assert!(error.to_string().contains("keeps a copy"), "{error}");
    assert_eq!(upstream(&s.a, "main"), Some(("origin/main".into(), 0, 0)));
    assert!(run(s.a.root(), &["stash", "list"]).contains("Saved before pull"));
    assert!(
        std::fs::read_to_string(s.a.root().join("one.txt"))
            .unwrap()
            .contains("<<<<<<<")
    );
}

#[test]
fn force_push_with_lease_refuses_unseen_commits() {
    let s = setup();
    // b rewrites history and force pushes.
    commit(s.b.root(), "b.txt", "b");
    s.b.push(&PushRequest::new("origin", "main"), None, None)
        .unwrap();
    // a amends its last commit without fetching b's commit.
    run(s.a.root(), &["commit", "-q", "--amend", "-m", "rewritten"]);
    let error =
        s.a.push(
            &PushRequest::new("origin", "main").force_with_lease(),
            None,
            None,
        )
        .unwrap_err();
    assert_eq!(error.sync_failure(), Some(SyncFailure::StaleLease));

    // A fetch alone (as background fetch does) isn't enough: a's branch
    // never took b's commit in, so the push still stops.
    s.a.fetch(Some("origin"), false, None, None).unwrap();
    let error =
        s.a.push(
            &PushRequest::new("origin", "main").force_with_lease(),
            None,
            None,
        )
        .unwrap_err();
    assert_eq!(error.sync_failure(), Some(SyncFailure::NotIncluded));

    // Overwriting on purpose names the commit it replaces, and stops if the
    // remote moved on from it.
    let theirs = run(s.a.root(), &["rev-parse", "origin/main"]);
    let stale = run(s.a.root(), &["rev-parse", "origin/main~1"]);
    let error =
        s.a.push(
            &PushRequest::new("origin", "main").overwriting(stale.trim()),
            None,
            None,
        )
        .unwrap_err();
    assert_eq!(error.sync_failure(), Some(SyncFailure::StaleLease));
    s.a.push(
        &PushRequest::new("origin", "main").overwriting(theirs.trim()),
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        run(&s.remote, &["log", "-1", "--format=%s", "main"]).trim(),
        "rewritten"
    );
}

#[test]
fn publishes_branches_and_manages_remotes() {
    let s = setup();
    let root = s.a.root();
    s.a.create_branch("topic", None, true).unwrap();
    assert_eq!(upstream(&s.a, "topic"), None);
    let error = s.a.pull(PullMode::Merge, None, None).unwrap_err();
    assert_eq!(error.sync_failure(), Some(SyncFailure::NoUpstream));
    s.a.push(
        &PushRequest::new("origin", "topic").set_upstream(),
        None,
        None,
    )
    .unwrap();
    assert_eq!(upstream(&s.a, "topic"), Some(("origin/topic".into(), 0, 0)));
    s.a.delete_remote_branch("origin", "topic").unwrap();
    assert!(!run(&s.remote, &["branch"]).contains("topic"));

    s.a.rename_remote("origin", "upstream").unwrap();
    s.a.set_remote_url("upstream", "https://example.com/owner/repo.git")
        .unwrap();
    let remotes = s.a.snapshot().unwrap().remotes;
    assert_eq!(remotes.len(), 1);
    assert_eq!(remotes[0].name, "upstream");
    assert_eq!(
        remotes[0].fetch_url.as_deref(),
        Some("https://example.com/owner/repo.git")
    );
    assert_eq!(remotes[0].push_url, None);
    // Every push URL is replaced, including a second one for a mirror.
    run(
        root,
        &["config", "--add", "remote.upstream.pushurl", "ssh://one"],
    );
    run(
        root,
        &["config", "--add", "remote.upstream.pushurl", "ssh://two"],
    );
    s.a.set_remote_push_url("upstream", Some("git@example.com:owner/repo.git"))
        .unwrap();
    assert_eq!(
        run(root, &["config", "--get-all", "remote.upstream.pushurl"]).trim(),
        "git@example.com:owner/repo.git"
    );
    s.a.set_remote_push_url("upstream", None).unwrap();
    assert_eq!(s.a.snapshot().unwrap().remotes[0].push_url, None);
    // Clearing one that isn't set is fine too.
    s.a.set_remote_push_url("upstream", None).unwrap();
    // A URL that looks like an option is still taken as the URL.
    s.a.set_remote_push_url("upstream", Some("-weird")).unwrap();
    assert_eq!(
        run(root, &["config", "--get-all", "remote.upstream.pushurl"]).trim(),
        "-weird"
    );
    s.a.remove_remote("upstream").unwrap();
    assert_eq!(s.a.snapshot().unwrap().remotes.len(), 0);
}

#[test]
fn force_pushes_a_rebased_stack_in_one_go() {
    let s = setup();
    let root = s.a.root();
    // A stack: part-1 under part-2, both published.
    run(root, &["switch", "-q", "-c", "part-1"]);
    commit(root, "p1.txt", "1");
    run(root, &["switch", "-q", "-c", "part-2"]);
    commit(root, "p2.txt", "2");
    for branch in ["part-1", "part-2"] {
        s.a.push(
            &PushRequest::new("origin", branch).set_upstream(),
            None,
            None,
        )
        .unwrap();
    }
    // An unrelated branch isn't part of the stack.
    run(root, &["branch", "-q", "elsewhere", "main"]);
    // main moves on, and the stack is rebased onto it, moving part-1 too.
    run(root, &["switch", "-q", "main"]);
    commit(root, "m.txt", "m");
    s.a.push(&PushRequest::new("origin", "main"), None, None)
        .unwrap();
    run(root, &["switch", "-q", "part-2"]);
    run(root, &["rebase", "-q", "--update-refs", "main"]);

    assert_eq!(
        s.a.branch_stack("part-2", "origin/main").unwrap(),
        ["part-1", "part-2"]
    );
    assert_eq!(
        s.a.branch_stack("part-1", "origin/main").unwrap(),
        ["part-1"]
    );

    // Different remotes can't go in one push.
    let mixed = [
        PushRequest::new("origin", "part-1").force_with_lease(),
        PushRequest::new("upstream", "part-2").force_with_lease(),
    ];
    assert!(s.a.push_branches(&mixed, None, None).is_err());

    let stack = [
        PushRequest::new("origin", "part-1").force_with_lease(),
        PushRequest::new("origin", "part-2").force_with_lease(),
    ];
    s.a.push_branches(&stack, None, None).unwrap();
    for branch in ["part-1", "part-2"] {
        assert_eq!(
            run(&s.remote, &["rev-parse", branch]),
            run(root, &["rev-parse", branch]),
            "{branch}"
        );
    }
    assert_eq!(
        run(&s.remote, &["rev-parse", "part-1~1"]),
        run(&s.remote, &["rev-parse", "main"])
    );
}

#[test]
fn syncs_tags_both_ways_and_leaves_different_ones_alone() {
    let setup = setup();
    let (a, b) = (setup.a.root().to_path_buf(), setup.b.root().to_path_buf());
    run(&a, &["tag", "v1"]);
    run(&a, &["tag", "-a", "v2", "-m", "Two"]);
    run(&a, &["push", "-q", "origin", "v2"]);
    run(&b, &["fetch", "-q", "--no-tags"]);
    run(&b, &["tag", "from-b"]);
    run(&b, &["push", "-q", "origin", "from-b"]);
    commit(&a, "two.txt", "2");
    run(&a, &["tag", "clash"]);
    run(&b, &["tag", "clash", "HEAD"]);
    run(&b, &["push", "-q", "origin", "clash"]);

    let sync = setup.a.tag_sync("origin").unwrap();
    assert_eq!(sync.only_here, ["v1"]);
    assert_eq!(sync.only_there, ["from-b"]);
    assert_eq!(sync.different, ["clash"]);

    setup
        .a
        .sync_tags("origin", &sync.only_here, &sync.only_there)
        .unwrap();
    let after = setup.a.tag_sync("origin").unwrap();
    assert!(after.only_here.is_empty() && after.only_there.is_empty());
    assert_eq!(after.different, ["clash"], "left alone");
}

#[test]
fn a_refused_tag_push_still_fetches_the_remote_tags() {
    let setup = setup();
    let (a, b) = (setup.a.root().to_path_buf(), setup.b.root().to_path_buf());
    run(&b, &["tag", "from-b"]);
    run(&b, &["push", "-q", "origin", "from-b"]);
    run(&a, &["tag", "mine"]);
    // The remote refuses every push.
    let hook = setup.remote.join("hooks/pre-receive");
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let sync = setup.a.tag_sync("origin").unwrap();
    assert!(
        setup
            .a
            .sync_tags("origin", &sync.only_here, &sync.only_there)
            .is_err()
    );
    let after = setup.a.tag_sync("origin").unwrap();
    assert!(
        after.only_there.is_empty(),
        "fetched despite the refused push"
    );
    assert_eq!(after.only_here, ["mine"]);
}

#[test]
fn force_push_after_rebasing_onto_fetched_commits_goes_through() {
    let s = setup();
    commit(s.b.root(), "b.txt", "b");
    s.b.push(&PushRequest::new("origin", "main"), None, None)
        .unwrap();
    commit(s.a.root(), "a.txt", "a");
    s.a.fetch(Some("origin"), false, None, None).unwrap();
    run(s.a.root(), &["rebase", "-q", "origin/main"]);
    run(s.a.root(), &["commit", "-q", "--amend", "-m", "reworded"]);
    s.a.push(
        &PushRequest::new("origin", "main").force_with_lease(),
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        run(&s.remote, &["log", "-2", "--format=%s", "main"]).trim(),
        "reworded\nb.txt"
    );
}

#[test]
fn force_push_works_on_a_fresh_clone_and_a_renamed_upstream() {
    let s = setup();
    // b is a fresh clone: its remote-tracking ref has no reflog.
    run(
        s.b.root(),
        &["commit", "-q", "--amend", "-m", "amended in b"],
    );
    s.b.push(
        &PushRequest::new("origin", "main").force_with_lease(),
        None,
        None,
    )
    .unwrap();

    // A local branch pushed under another name.
    run(s.a.root(), &["fetch", "-q"]);
    run(s.a.root(), &["switch", "-q", "-c", "mine", "origin/main"]);
    run(s.a.root(), &["push", "-q", "origin", "mine:theirs"]);
    run(s.a.root(), &["fetch", "-q"]);
    run(
        s.a.root(),
        &["commit", "-q", "--amend", "-m", "amended mine"],
    );
    s.a.push(
        &PushRequest::new("origin", "mine")
            .to_branch("theirs")
            .force_with_lease(),
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        run(&s.remote, &["log", "-1", "--format=%s", "theirs"]).trim(),
        "amended mine"
    );
}

#[test]
fn force_push_after_the_reflog_was_cleared_relies_on_the_lease() {
    let s = setup();
    run(s.a.root(), &["commit", "-q", "--amend", "-m", "rewritten"]);
    run(s.a.root(), &["reflog", "expire", "--expire=now", "--all"]);
    s.a.push(
        &PushRequest::new("origin", "main").force_with_lease(),
        None,
        None,
    )
    .unwrap();
}

#[test]
fn sends_push_options_when_the_remote_accepts_them() {
    let s = setup();
    commit(s.a.root(), "two.txt", "2");
    let options = vec!["ci.skip".to_owned(), "merge_request.title=Two".to_owned()];
    let request = PushRequest::new("origin", "main").with_options(options);

    let error = s.a.push(&request, None, None).unwrap_err();
    assert_eq!(error.sync_failure(), Some(SyncFailure::NoPushOptions));
    assert!(
        error.to_string().contains("doesn't accept push options"),
        "{error}"
    );

    run(
        &s.remote,
        &["config", "receive.advertisePushOptions", "true"],
    );
    let hook = s.remote.join("hooks/pre-receive");
    let seen = s.remote.join("seen.txt");
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\ni=0\nwhile [ $i -lt \"$GIT_PUSH_OPTION_COUNT\" ]; do eval \"echo \\$GIT_PUSH_OPTION_$i\" >> '{}'; i=$((i+1)); done\n",
            seen.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    s.a.push(&request, None, None).unwrap();
    assert_eq!(
        std::fs::read_to_string(&seen).unwrap(),
        "ci.skip\nmerge_request.title=Two\n"
    );

    let split = PushRequest::new("origin", "main").with_options(vec!["a\nb".to_owned()]);
    assert!(s.a.push(&split, None, None).is_err());
}

#[test]
fn pushes_up_to_a_commit_keeping_later_ones_local() {
    let s = setup();
    commit(s.a.root(), "two.txt", "2");
    let two = run(s.a.root(), &["rev-parse", "HEAD"]).trim().to_owned();
    commit(s.a.root(), "three.txt", "3");
    assert_eq!(upstream(&s.a, "main"), Some(("origin/main".into(), 2, 0)));

    s.a.push_up_to("main", &two, None, None).unwrap();
    assert_eq!(
        run(&s.remote, &["rev-parse", "refs/heads/main"]).trim(),
        two
    );
    assert_eq!(upstream(&s.a, "main"), Some(("origin/main".into(), 1, 0)));
    let again = s.a.push_up_to("main", &two, None, None).unwrap_err();
    assert!(again.to_string().contains("already has"), "{again}");

    // A commit not on the branch, and an upstream that moved on.
    run(s.a.root(), &["switch", "-qc", "side", "HEAD~2"]);
    commit(s.a.root(), "side.txt", "s");
    let side = run(s.a.root(), &["rev-parse", "HEAD"]).trim().to_owned();
    run(s.a.root(), &["switch", "-q", "main"]);
    assert!(s.a.push_up_to("main", &side, None, None).is_err());

    commit(s.b.root(), "other.txt", "o");
    run(s.b.root(), &["pull", "-q", "--no-rebase"]);
    s.b.push(&PushRequest::new("origin", "main"), None, None)
        .unwrap();
    s.a.fetch(None, true, None, None).unwrap();
    let head = run(s.a.root(), &["rev-parse", "HEAD"]).trim().to_owned();
    let refused = s.a.push_up_to("main", &head, None, None).unwrap_err();
    assert!(refused.to_string().contains("Pull first"), "{refused}");

    // A branch that tracks nothing.
    assert!(s.a.push_up_to("side", &side, None, None).is_err());
}

#[test]
fn stops_a_push_whose_submodule_commits_are_not_pushed_and_pushes_them_first() {
    let s = setup();
    let sub_remote = tempfile::tempdir().unwrap();
    run(sub_remote.path(), &["init", "-q", "--bare", "-b", "main"]);
    let seed = tempfile::tempdir().unwrap();
    let seeded = Repository::init(&git(), seed.path(), Some("main")).unwrap();
    configure(seed.path());
    commit(seed.path(), "lib.txt", "1");
    seeded
        .add_remote("origin", sub_remote.path().to_str().unwrap())
        .unwrap();
    run(seed.path(), &["push", "-q", "origin", "main"]);

    let root = s.a.root();
    run(
        root,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            "-b",
            "main",
            sub_remote.path().to_str().unwrap(),
            "lib",
        ],
    );
    run(root, &["commit", "-qm", "Add lib"]);
    s.a.push(&PushRequest::new("origin", "main"), None, None)
        .unwrap();

    // A commit in the submodule that only this computer has.
    let lib = root.join("lib");
    configure(&lib);
    run(
        &lib,
        &["checkout", "-q", "-B", "main", "--track", "origin/main"],
    );
    commit(&lib, "lib.txt", "2");
    run(root, &["commit", "-qam", "Bump lib"]);
    let error =
        s.a.push(&PushRequest::new("origin", "main"), None, None)
            .unwrap_err();
    assert_eq!(error.sync_failure(), Some(SyncFailure::SubmodulesNotPushed));
    assert!(
        error.to_string().contains("Push the submodules first"),
        "{error}"
    );

    // With no branch checked out there, there's nothing to push it on.
    run(&lib, &["checkout", "-q", "--detach"]);
    let refused = s.a.push_submodules("main", None, None).unwrap_err();
    assert!(
        refused.to_string().contains("no branch checked out"),
        "{refused}"
    );
    run(&lib, &["checkout", "-q", "main"]);

    assert_eq!(
        s.a.push_submodules("main", None, None).unwrap(),
        vec!["lib".to_owned()]
    );
    s.a.push(&PushRequest::new("origin", "main"), None, None)
        .unwrap();
    assert_eq!(
        run(sub_remote.path(), &["rev-parse", "main"]),
        run(&lib, &["rev-parse", "HEAD"])
    );
    // Nothing left to push the second time.
    assert_eq!(
        s.a.push_submodules("main", None, None).unwrap(),
        Vec::<String>::new()
    );
}

#[test]
fn pulls_from_the_upstream_and_pushes_to_a_fork() {
    let s = setup();
    let root = s.a.root();
    let fork = tempfile::tempdir().unwrap();
    run(fork.path(), &["init", "-q", "--bare", "-b", "main"]);
    s.a.add_remote("fork", fork.path().to_str().unwrap())
        .unwrap();
    let head = |repository: &Repository| {
        let snapshot = repository.snapshot().unwrap();
        (
            snapshot.branches.into_iter().find(|b| b.is_head).unwrap(),
            snapshot.push_default,
        )
    };
    // Without a push default, pushes go to the upstream.
    assert_eq!(head(&s.a).0.push, None);
    // A default naming a remote this repository lacks changes nothing.
    s.a.set_push_default(Some("elsewhere")).unwrap();
    assert_eq!(head(&s.a).0.push, None);

    s.a.set_push_default(Some("fork")).unwrap();
    commit(root, "two.txt", "2");
    let (branch, push_default) = head(&s.a);
    assert_eq!(push_default.as_deref(), Some("fork"));
    let push = branch.push.clone().unwrap();
    assert_eq!(
        (push.remote.as_str(), push.branch.as_str()),
        ("fork", "main")
    );
    // Not there yet, so nothing to count against.
    assert_eq!(push.tracking, None);
    assert_eq!(branch.outgoing(), None);
    assert_eq!(branch.upstream.as_ref().unwrap().ahead, 1);

    s.a.push(&PushRequest::new("fork", "main"), None, None)
        .unwrap();
    let (branch, _) = head(&s.a);
    let tracking = branch.outgoing().unwrap();
    assert_eq!((tracking.name.as_str(), tracking.ahead), ("fork/main", 0));
    // Still one ahead of the upstream, which the push didn't change.
    assert_eq!(upstream(&s.a, "main"), Some(("origin/main".into(), 1, 0)));

    // Counted by Git once the fork and the upstream differ from both.
    commit(root, "three.txt", "3");
    let (branch, _) = head(&s.a);
    assert_eq!(branch.outgoing().map(|t| (t.ahead, t.behind)), Some((1, 0)));

    // A branch's own push remote wins over the default.
    run(root, &["config", "branch.main.pushRemote", "origin"]);
    assert_eq!(head(&s.a).0.push, None);
    run(root, &["config", "--unset", "branch.main.pushRemote"]);

    // Removing the remote takes the default with it.
    s.a.remove_remote("fork").unwrap();
    let (branch, push_default) = head(&s.a);
    assert_eq!(push_default, None);
    assert_eq!(branch.push, None);

    s.a.add_remote("fork", fork.path().to_str().unwrap())
        .unwrap();
    s.a.set_push_default(Some("fork")).unwrap();
    s.a.set_push_default(None).unwrap();
    assert_eq!(head(&s.a).1, None);
}

#[test]
fn force_push_without_a_remote_tracking_branch_asks_the_remote() {
    let s = setup();
    // A second remote that was pushed to but never fetched from.
    let backup_dir = tempfile::tempdir().unwrap();
    let backup = backup_dir.path().to_path_buf();
    run(&backup, &["init", "-q", "--bare", "-b", "main"]);
    run(
        s.a.root(),
        &["remote", "add", "backup", backup.to_str().unwrap()],
    );
    run(s.a.root(), &["push", "-q", "backup", "main"]);
    run(
        s.a.root(),
        &["update-ref", "-d", "refs/remotes/backup/main"],
    );
    run(s.a.root(), &["commit", "-q", "--amend", "-m", "rewritten"]);

    s.a.push(
        &PushRequest::new("backup", "main").force_with_lease(),
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        run(&backup, &["log", "-1", "--format=%s", "main"]).trim(),
        "rewritten"
    );

    // Someone else's commit there, which this branch never took in.
    commit(s.b.root(), "elsewhere.txt", "x");
    run(
        s.b.root(),
        &["push", "-q", "-f", backup.to_str().unwrap(), "main:main"],
    );
    run(
        s.a.root(),
        &["update-ref", "-d", "refs/remotes/backup/main"],
    );
    run(s.a.root(), &["commit", "-q", "--amend", "-m", "again"]);
    let error =
        s.a.push(
            &PushRequest::new("backup", "main").force_with_lease(),
            None,
            None,
        )
        .unwrap_err();
    assert_eq!(error.sync_failure(), Some(SyncFailure::NotIncluded));

    // A branch the remote doesn't have yet goes up.
    s.a.push(
        &PushRequest::new("backup", "main")
            .to_branch("fresh")
            .force_with_lease(),
        None,
        None,
    )
    .unwrap();
}

#[test]
fn force_push_without_a_tracking_branch_asks_the_push_url() {
    let s = setup();
    let dirs = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (fetch_from, push_to) = (dirs.0.path(), dirs.1.path());
    run(fetch_from, &["init", "-q", "--bare", "-b", "main"]);
    run(push_to, &["init", "-q", "--bare", "-b", "main"]);
    run(
        s.a.root(),
        &["remote", "add", "split", fetch_from.to_str().unwrap()],
    );
    run(
        s.a.root(),
        &[
            "remote",
            "set-url",
            "--push",
            "split",
            push_to.to_str().unwrap(),
        ],
    );
    run(s.a.root(), &["push", "-q", "split", "main"]);
    run(s.a.root(), &["update-ref", "-d", "refs/remotes/split/main"]);
    run(s.a.root(), &["commit", "-q", "--amend", "-m", "rewritten"]);

    s.a.push(
        &PushRequest::new("split", "main").force_with_lease(),
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        run(push_to, &["log", "-1", "--format=%s", "main"]).trim(),
        "rewritten"
    );
}

#[test]
fn fetching_every_remote_keeps_what_an_earlier_bundle_brought() {
    let setup = setup();
    let a = setup.a.root().to_path_buf();
    let dir = tempfile::tempdir().unwrap();
    let bundle = dir.path().join("work.bundle");
    // A bundle with a branch, fetched once.
    run(&a, &["branch", "old"]);
    run(
        &a,
        &["bundle", "create", "-q", bundle.to_str().unwrap(), "old"],
    );
    let b = setup.b.root().to_path_buf();
    run(&b, &["remote", "add", "bun", bundle.to_str().unwrap()]);
    run(&b, &["config", "remote.bun.bonsaiBundle", "true"]);
    setup.b.fetch(Some("bun"), true, None, None).unwrap();
    // Fails when it's gone.
    run(&b, &["rev-parse", "--verify", "refs/remotes/bun/old"]);
    // The next bundle holds only new work; origin moves on too.
    run(&a, &["branch", "new"]);
    run(
        &a,
        &["bundle", "create", "-q", bundle.to_str().unwrap(), "new"],
    );
    commit(&a, "more.txt", "more\n");
    run(&a, &["push", "-q", "origin", "HEAD"]);

    setup.b.fetch(None, true, None, None).unwrap();
    // Fails when it's gone.
    run(&b, &["rev-parse", "--verify", "refs/remotes/bun/old"]);
    // Fails when it's gone.
    run(&b, &["rev-parse", "--verify", "refs/remotes/bun/new"]);
    assert_eq!(run(&b, &["rev-parse", "origin/HEAD"]).trim().len(), 40);
    let head = run(&a, &["rev-parse", "HEAD"]);
    let branch = run(&a, &["symbolic-ref", "--short", "HEAD"]);
    assert_eq!(
        run(&b, &["rev-parse", &format!("origin/{}", branch.trim())]),
        head
    );
}

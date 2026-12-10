use std::path::Path;
use std::sync::Mutex;

use bonsai_git::{CancelToken, Git, Repository, TestEvent, TestOptions, TestOutcome, TestResult};

fn run(dir: &Path, args: &[&str]) -> String {
    let git = Git::locate(None).unwrap();
    let mut full = vec![
        "-c",
        "user.name=Ada",
        "-c",
        "user.email=ada@example.com",
        "-c",
        "commit.gpgsign=false",
    ];
    full.extend_from_slice(args);
    git.run(&git.command(full).cwd(dir))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned()
}

fn commit(dir: &Path, file: &str, text: &str, message: &str) {
    std::fs::write(dir.join(file), text).unwrap();
    std::fs::write(dir.join("notes"), message).unwrap();
    run(dir, &["add", "."]);
    run(dir, &["commit", "-qm", message]);
}

/// main has one commit; feature adds four on top. `status` holds the
/// exit code the test command uses.
fn repository(dir: &Path) -> Repository {
    let git = Git::locate(None).unwrap();
    let repository = Repository::init(&git, dir, Some("main")).unwrap();
    std::fs::write(dir.join(".gitignore"), "build/\n").unwrap();
    commit(dir, "status", "0", "Start");
    run(dir, &["switch", "-qc", "feature"]);
    commit(dir, "status", "0", "Works");
    commit(dir, "status", "1", "Breaks");
    commit(dir, "status", "125", "Can't tell");
    commit(dir, "status", "0", "Fixed");
    repository
}

fn options(repository: &Repository) -> TestOptions {
    TestOptions {
        shell: vec!["/bin/sh".into(), "-c".into()],
        worktree: repository.test_worktree_in(&std::env::temp_dir().join("bonsai-test-worktrees")),
        stop_at_failure: false,
        retest: false,
        clean_build: false,
    }
}

fn shell() -> Vec<std::ffi::OsString> {
    vec!["/bin/sh".into(), "-c".into()]
}

/// Counts runs in a file outside the worktree, prints the commit, and
/// exits with what `status` says.
const COMMAND: &str = "echo run >> \"$BONSAI_REPOSITORY/../runs\"; echo \"testing $BONSAI_COMMIT\"; exit $(cat status)";

fn test(repository: &Repository, command: &str, options: &TestOptions) -> Vec<(usize, TestResult)> {
    let commits = repository
        .commits_to_test("main", "feature", true)
        .unwrap()
        .commits;
    let results = Mutex::new(Vec::new());
    repository
        .test_commits(
            &commits,
            command,
            options,
            &|event| {
                if let TestEvent::Finished(index, result) = event {
                    results.lock().unwrap().push((index, result));
                }
            },
            &CancelToken::new(),
        )
        .unwrap();
    results.into_inner().unwrap()
}

#[test]
fn tests_each_commit_and_remembers_the_results() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    let repository = repository(&root);
    let commits = repository
        .commits_to_test("main", "feature", true)
        .unwrap()
        .commits;
    assert_eq!(
        commits
            .iter()
            .map(|c| c.summary.as_str())
            .collect::<Vec<_>>(),
        ["Works", "Breaks", "Can't tell", "Fixed"]
    );

    let results = test(&repository, COMMAND, &options(&repository));
    let outcomes: Vec<TestOutcome> = results.iter().map(|(_, r)| r.outcome).collect();
    assert_eq!(
        outcomes,
        [
            TestOutcome::Passed,
            TestOutcome::Failed(Some(1)),
            TestOutcome::Skipped,
            TestOutcome::Passed
        ]
    );
    assert!(
        results[1].1.output.contains(commits[1].oid.as_str()),
        "{results:?}"
    );
    assert!(results.iter().all(|(_, r)| !r.cached));
    // The repository's own checkout is untouched.
    assert_eq!(run(&root, &["branch", "--show-current"]), "feature");
    assert_eq!(run(&root, &["status", "--porcelain"]), "");
    let runs = || {
        std::fs::read_to_string(dir.path().join("runs"))
            .unwrap()
            .lines()
            .count()
    };
    assert_eq!(runs(), 4);

    // Rewording a commit keeps its files: its result carries over.
    run(&root, &["commit", "--amend", "-qm", "Fixed, really"]);
    let results = test(&repository, COMMAND, &options(&repository));
    assert!(results.iter().all(|(_, r)| r.cached));
    assert_eq!(runs(), 4);
    let cached = repository.cached_test_results(
        COMMAND,
        &shell(),
        &repository
            .commits_to_test("main", "feature", true)
            .unwrap()
            .commits,
    );
    assert_eq!(
        cached[1].as_ref().unwrap().outcome,
        TestOutcome::Failed(Some(1))
    );

    // Asked to, it tests again; and it can stop at the first failure.
    let again = TestOptions {
        retest: true,
        stop_at_failure: true,
        ..options(&repository)
    };
    let results = test(&repository, COMMAND, &again);
    assert_eq!(results.len(), 2);
    assert_eq!(runs(), 6);
}

#[test]
fn keeps_ignored_build_output_and_cleans_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let repository = repository(dir.path());
    // Each run checks what the last one left, then leaves more.
    let command = "test ! -e stray || exit 3; mkdir -p build; echo x >> build/cache; touch stray";
    let results = test(&repository, command, &options(&repository));
    assert!(
        results
            .iter()
            .all(|(_, r)| r.outcome == TestOutcome::Passed),
        "{results:?}"
    );
    let worktree = options(&repository).worktree;
    let cache = worktree.join("build/cache");
    assert_eq!(std::fs::read_to_string(cache).unwrap().lines().count(), 4);
    // The test worktree is locked, so Git keeps it.
    let worktrees = repository.worktrees().unwrap();
    let test_worktree = worktrees.iter().find(|w| !w.main).unwrap();
    // But it isn't the person's: the snapshot leaves it out.
    assert_eq!(repository.snapshot().unwrap().worktrees.len(), 1);
    assert_eq!(
        test_worktree.locked.as_deref(),
        Some(bonsai_git::TEST_WORKTREE_REASON)
    );

    repository.remove_test_worktree(&worktree).unwrap();
    assert_eq!(repository.worktrees().unwrap().len(), 1);
    assert!(!worktree.exists());
    // Its results went with it.
    let commits = repository
        .commits_to_test("main", "feature", true)
        .unwrap()
        .commits;
    assert!(
        repository
            .cached_test_results(command, &shell(), &commits)
            .iter()
            .all(Option::is_none)
    );
}

#[test]
fn a_cancel_stops_the_command() {
    let dir = tempfile::tempdir().unwrap();
    let repository = repository(dir.path());
    let commits = repository
        .commits_to_test("main", "feature", true)
        .unwrap()
        .commits;
    let cancel = CancelToken::new();
    let started = std::time::Instant::now();
    let result = repository.test_commits(
        &commits,
        "sleep 30",
        &options(&repository),
        &|event| {
            if matches!(event, TestEvent::Started(_)) {
                let cancel = cancel.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    cancel.cancel();
                });
            }
        },
        &cancel,
    );
    assert!(
        matches!(result, Err(bonsai_git::Error::Cancelled)),
        "{result:?}"
    );
    assert!(started.elapsed().as_secs() < 10);
}

#[test]
fn picks_the_branch_it_tracks_to_test_against() {
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("origin");
    std::fs::create_dir(&origin).unwrap();
    repository(&origin);
    run(&origin, &["switch", "-q", "main"]);
    run(
        dir.path(),
        &["clone", "-q", origin.to_str().unwrap(), "clone"],
    );
    let clone = dir.path().join("clone");
    let git = Git::locate(None).unwrap();
    let repository = Repository::open(&git, &clone).unwrap();
    // main is where origin/main is: test against the remote's default.
    assert_eq!(
        repository.default_test_base().as_deref(),
        Some("origin/main")
    );
    run(&clone, &["switch", "-q", "feature"]);
    commit(&clone, "status", "0", "Mine");
    assert_eq!(
        repository.default_test_base().as_deref(),
        Some("origin/feature")
    );
}

#[test]
fn starts_over_when_the_worktree_was_deleted_and_runs_no_hooks() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    let repository = repository(&root);
    let hooks = root.join(".git/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let hook = hooks.join("post-checkout");
    std::fs::write(
        &hook,
        "#!/bin/sh\ntouch \"$(git rev-parse --git-common-dir)/../hooked\"\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let first = test(&repository, "true", &options(&repository));
    assert_eq!(first.len(), 4);
    assert!(!root.join("hooked").exists(), "a hook ran");

    std::fs::remove_dir_all(options(&repository).worktree).unwrap();
    let again = TestOptions {
        retest: true,
        ..options(&repository)
    };
    let second = test(&repository, "true", &again);
    assert!(second.iter().all(|(_, r)| r.outcome == TestOutcome::Passed));
}

#[test]
fn one_run_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let repository = repository(dir.path());
    let commits = repository
        .commits_to_test("main", "feature", true)
        .unwrap()
        .commits;
    let cancel = CancelToken::new();
    std::thread::scope(|scope| {
        let (started, wait) = std::sync::mpsc::channel();
        let (repository, commits, cancel) = (&repository, &commits, &cancel);
        let first = scope.spawn(move || {
            repository.test_commits(
                commits,
                "sleep 30",
                &options(repository),
                &|event| {
                    if matches!(event, TestEvent::Started(_)) {
                        let _ = started.send(());
                    }
                },
                cancel,
            )
        });
        wait.recv().unwrap();
        let second = repository.test_commits(
            commits,
            "true",
            &options(repository),
            &|_| {},
            &CancelToken::new(),
        );
        assert!(
            matches!(&second, Err(bonsai_git::Error::Refused(message)) if message.contains("already testing")),
            "{second:?}"
        );
        cancel.cancel();
        assert!(matches!(
            first.join().unwrap(),
            Err(bonsai_git::Error::Cancelled)
        ));
    });
    // Free again once the first stopped.
    assert_eq!(test(&repository, "true", &options(&repository)).len(), 4);
}

#[test]
fn lists_merges_once_and_says_how_many_there_are() {
    let dir = tempfile::tempdir().unwrap();
    let repository = repository(dir.path());
    run(dir.path(), &["switch", "-qc", "side", "main"]);
    commit(dir.path(), "side", "1", "Side one");
    commit(dir.path(), "side", "2", "Side two");
    run(dir.path(), &["switch", "-q", "feature"]);
    run(
        dir.path(),
        &["merge", "-q", "--no-edit", "-X", "ours", "side"],
    );
    let first = repository.commits_to_test("main", "feature", true).unwrap();
    assert_eq!(first.total, 5);
    assert_eq!(
        first.commits.last().unwrap().summary,
        "Merge branch 'side' into feature"
    );
    let all = repository
        .commits_to_test("main", "feature", false)
        .unwrap();
    assert_eq!(all.total, 7);
    // Parents before children.
    let position = |summary: &str| {
        all.commits
            .iter()
            .position(|c| c.summary == summary)
            .unwrap()
    };
    assert!(position("Side one") < position("Side two"));
    assert!(position("Fixed") < position("Merge branch 'side' into feature"));
    assert!(repository.commits_to_test("main", "-x", true).is_err());
    assert!(repository.commits_to_test("nope", "feature", true).is_err());
}

#[test]
fn a_command_that_cant_run_isnt_remembered() {
    let dir = tempfile::tempdir().unwrap();
    let repository = repository(dir.path());
    let results = test(&repository, "no-such-command-here", &options(&repository));
    assert!(
        results
            .iter()
            .all(|(_, r)| r.outcome == TestOutcome::Failed(Some(127)))
    );
    let commits = repository
        .commits_to_test("main", "feature", true)
        .unwrap()
        .commits;
    assert!(
        repository
            .cached_test_results("no-such-command-here", &shell(), &commits)
            .iter()
            .all(Option::is_none)
    );
}

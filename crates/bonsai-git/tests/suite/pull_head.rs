//! A pull request's head and base fetched into hidden refs, and a
//! file's diff made from them.

use std::path::Path;

use std::time::{Duration, Instant};

use bonsai_git::{
    CancelToken, Git, LogFilter, LogScope, MOST_PULL_HEADS, PullFetch, PullFetched, PullLimits,
    PullPatch, PullStop, Repository, pull_base_ref, pull_head_ref,
};

/// Fetches with limits no test here comes near.
fn fetch(repository: &Repository, fetch: &PullFetch) -> PullFetched {
    let limits = PullLimits::new(CancelToken::new(), Duration::from_secs(60));
    repository.fetch_pull(fetch, &limits, &[])
}

/// `path`'s diff in pull request `number`, from where its head left
/// its base.
fn patch(repository: &Repository, number: u64, path: &str) -> bonsai_git::Result<PullPatch> {
    let from = repository.pull_merge_base(&pull_base_ref(number), &pull_head_ref(number))?;
    repository.pull_file_patch(
        &from,
        &pull_head_ref(number),
        path,
        None,
        &CancelToken::new(),
    )
}

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str]) -> String {
    let mut full = vec![
        "-c",
        "user.name=Ada",
        "-c",
        "user.email=ada@example.com",
        "-c",
        "commit.gpgsign=false",
    ];
    full.extend_from_slice(args);
    git()
        .run(&git().command(full).cwd(path))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned()
}

fn commit(path: &Path, file: &str, text: &str, message: &str) -> String {
    std::fs::write(path.join(file), text).unwrap();
    run(path, &["add", "--all"]);
    run(path, &["commit", "-qm", message]);
    run(path, &["rev-parse", "HEAD"])
}

/// A host's repository with `main`, and pull request 7's head at
/// `refs/pull/7/head` (as GitHub keeps it) and on the branch `topic`;
/// and a clone of it made before the pull request was pushed.
fn host_and_clone(dir: &Path) -> (std::path::PathBuf, Repository, String, String) {
    let host = dir.join("host");
    Repository::init(&git(), &host, Some("main")).unwrap();
    let lines = (1..=30)
        .map(|n| format!("line {n}\n"))
        .collect::<Vec<_>>()
        .concat();
    commit(&host, "a.txt", &lines, "Start");
    let local = dir.join("local");
    run(dir, &["clone", "-q", host.to_str().unwrap(), "local"]);
    run(&host, &["switch", "-qc", "topic"]);
    let first = commit(
        &host,
        "a.txt",
        &lines.replace("line 9\n", "line nine\n"),
        "Nine",
    );
    std::fs::write(host.join("art.bin"), [0u8, 159, 146, 150, 0, 1]).unwrap();
    let head = commit(&host, "b.txt", "new\n", "Add b");
    run(&host, &["update-ref", "refs/pull/7/head", &head]);
    run(&host, &["switch", "-q", "main"]);
    // The base moves on after the branch left it.
    commit(&host, "c.txt", "c\n", "Move main on");
    let repository = Repository::open(&git(), &local).unwrap();
    (host, repository, first, head)
}

#[test]
fn fetches_a_pull_request_without_a_branch_and_diffs_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let (_host, repository, first, head) = host_and_clone(dir.path());
    let local = repository.root().to_path_buf();
    assert!(!repository.has_commit(&head));
    let branches = run(
        &local,
        &["for-each-ref", "refs/heads", "refs/remotes", "refs/tags"],
    );
    let checked_out = run(&local, &["rev-parse", "HEAD"]);

    let fetched = fetch(
        &repository,
        &PullFetch {
            number: 7,
            remote: "origin".into(),
            base: "main".into(),
            head: Some("refs/pull/7/head".into()),
            fork: None,
        },
    );
    assert_eq!(
        fetched,
        PullFetched {
            head: true,
            base: true,
            stopped: None,
            pruned: Vec::new()
        }
    );
    assert_eq!(repository.commit_of(&pull_head_ref(7)), Some(head.clone()));
    assert!(repository.commit_of(&pull_base_ref(7)).is_some());
    assert!(repository.has_commit(&first));
    // No branch or tag was made or moved, nothing was checked out, and
    // FETCH_HEAD wasn't written.
    assert_eq!(
        run(
            &local,
            &["for-each-ref", "refs/heads", "refs/remotes", "refs/tags"]
        ),
        branches
    );
    assert_eq!(run(&local, &["rev-parse", "HEAD"]), checked_out);
    assert!(!repository.git_dir().join("FETCH_HEAD").exists());
    assert_eq!(run(&local, &["status", "--porcelain"]), "");

    // The file's diff since the branch left main, as a host sends it.
    let PullPatch::Lines(lines) = patch(&repository, 7, "a.txt").unwrap() else {
        panic!("a.txt has lines");
    };
    assert!(lines.starts_with("@@ -6,7 +6,7 @@"), "{lines}");
    assert!(lines.contains("\n-line 9\n+line nine\n"));
    assert!(!lines.ends_with('\n'));
    // What main got since isn't in it, and a binary file has no lines.
    for (path, why) in [("c.txt", "only on main"), ("art.bin", "binary")] {
        let none = patch(&repository, 7, path).unwrap();
        assert_eq!(none, PullPatch::NoLines, "{why}");
    }
    // Commits that aren't here are an error, not an empty diff.
    assert!(patch(&repository, 8, "a.txt").is_err());

    // The history leaves the hidden head out, and walks from it when
    // asked to; no branch reaches it.
    assert!(!repository.is_on_a_branch_or_tag(&first));
    let shown = |filter: &LogFilter| -> Vec<String> {
        repository
            .log_filtered(&LogScope::All, filter, 0, 100)
            .unwrap()
            .into_iter()
            .map(|c| c.summary)
            .collect()
    };
    assert_eq!(shown(&LogFilter::default()), ["Start"]);
    let with_head = LogFilter {
        also: vec![pull_head_ref(7)],
        ..LogFilter::default()
    };
    assert_eq!(shown(&with_head), ["Add b", "Nine", "Start"]);
}

#[test]
fn fetches_a_head_from_a_fork_and_survives_a_missing_ref() {
    let dir = tempfile::tempdir().unwrap();
    let (host, repository, _first, head) = host_and_clone(dir.path());
    // The host has no ref for pull request 9: its base still comes.
    let fetched = fetch(
        &repository,
        &PullFetch {
            number: 9,
            remote: "origin".into(),
            base: "main".into(),
            head: Some("refs/pull/9/head".into()),
            fork: None,
        },
    );
    // What came is said: the base, not the head.
    assert_eq!((fetched.head, fetched.base), (false, true));
    assert!(repository.commit_of(&pull_base_ref(9)).is_some());
    assert_eq!(repository.commit_of(&pull_head_ref(9)), None);
    // A head that is only in a fork is fetched from there, by URL: no
    // remote is added.
    let _ = fetch(
        &repository,
        &PullFetch {
            number: 9,
            remote: "origin".into(),
            base: "main".into(),
            head: None,
            fork: Some((host.to_str().unwrap().to_owned(), "topic".into())),
        },
    );
    assert_eq!(repository.commit_of(&pull_head_ref(9)), Some(head));
    let local = repository.root().to_path_buf();
    assert_eq!(run(&local, &["remote"]), "origin");
    // Names that aren't refs are never handed to Git.
    let _ = fetch(
        &repository,
        &PullFetch {
            number: 10,
            remote: "origin".into(),
            base: "--upload-pack=x".into(),
            head: Some("refs/heads/topic:refs/heads/main".into()),
            fork: None,
        },
    );
    assert_eq!(repository.commit_of(&pull_head_ref(10)), None);
    assert_eq!(repository.commit_of(&pull_base_ref(10)), None);
}

fn pull(number: u64) -> PullFetch {
    PullFetch {
        number,
        remote: "origin".into(),
        base: "main".into(),
        head: Some("refs/pull/7/head".into()),
        fork: None,
    }
}

/// A server that takes a connection and never says a word, as a remote
/// that is down behind a firewall does: its address.
fn silent_server() -> (std::net::TcpListener, String) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("git://{}/engine.git", listener.local_addr().unwrap());
    (listener, address)
}

/// Before, nothing stopped the fetch of a pull request: with a remote
/// that never answers it ran for as long as Bonsai did.
#[test]
fn a_fetch_from_a_remote_that_never_answers_is_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let (_host, repository, _first, _head) = host_and_clone(dir.path());
    let (listener, address) = silent_server();
    // Connections are taken and kept open, unanswered.
    let held = std::thread::spawn(move || {
        let mut kept = Vec::new();
        for stream in listener.incoming().take(2).flatten() {
            kept.push(stream);
        }
        std::thread::sleep(Duration::from_secs(20));
        drop(kept);
    });
    run(
        repository.root(),
        &["remote", "set-url", "origin", &address],
    );
    let (sender, receiver) = std::sync::mpsc::channel();
    let fetching = repository.clone();
    std::thread::spawn(move || {
        let started = Instant::now();
        let limits = PullLimits::new(CancelToken::new(), Duration::from_millis(400));
        let fetched = fetching.fetch_pull(&pull(7), &limits, &[]);
        let _ = sender.send((fetched, started.elapsed()));
    });
    let (fetched, took) = receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("the fetch was still running after 10 seconds");
    assert_eq!(fetched.stopped, Some(PullStop::Stalled));
    assert!(!fetched.head && !fetched.base);
    // Once: the refs aren't each tried again against a remote that is
    // silent.
    assert!(took < Duration::from_secs(3), "{took:?}");
    assert_eq!(repository.commit_of(&pull_head_ref(7)), None);
    drop(held);
}

#[test]
fn a_fetch_is_stopped_when_cancelled_and_when_it_runs_too_long() {
    let dir = tempfile::tempdir().unwrap();
    let (_host, repository, _first, _head) = host_and_clone(dir.path());
    let (listener, address) = silent_server();
    std::thread::spawn(move || {
        let kept: Vec<_> = listener.incoming().take(4).flatten().collect();
        std::thread::sleep(Duration::from_secs(20));
        drop(kept);
    });
    run(
        repository.root(),
        &["remote", "set-url", "origin", &address],
    );
    // Cancelled from elsewhere, as when another pull request is chosen.
    let cancel = CancelToken::new();
    let limits = PullLimits::new(cancel.clone(), Duration::from_secs(60));
    let stopper = std::thread::spawn({
        let cancel = cancel.clone();
        move || {
            std::thread::sleep(Duration::from_millis(300));
            cancel.cancel();
        }
    });
    let started = Instant::now();
    let fetched = repository.fetch_pull(&pull(7), &limits, &[]);
    assert_eq!(fetched.stopped, Some(PullStop::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(5));
    stopper.join().unwrap();
    // Cancelled already: Git isn't started.
    let started = Instant::now();
    let fetched = repository.fetch_pull(&pull(7), &limits, &[]);
    assert_eq!(fetched.stopped, Some(PullStop::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(2));
    // The whole time it may take, whatever the remote says meanwhile.
    let limits = PullLimits {
        total: Duration::from_millis(300),
        ..PullLimits::new(CancelToken::new(), Duration::from_secs(60))
    };
    let fetched = repository.fetch_pull(&pull(7), &limits, &[]);
    assert_eq!(fetched.stopped, Some(PullStop::TimedOut));
}

/// A fetch that brings more than it may is stopped as soon as Git says
/// how much has come.
#[test]
fn a_fetch_that_brings_too_much_is_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let (host, repository, _first, _head) = host_and_clone(dir.path());
    // The pull request brings eight megabytes that don't compress, in
    // enough files that Git says how much has come as it comes.
    run(&host, &["switch", "-q", "topic"]);
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    std::fs::create_dir(host.join("noise")).unwrap();
    for file in 0..400 {
        let mut noise = Vec::with_capacity(20 * 1024);
        while noise.len() < 20 * 1024 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            noise.extend_from_slice(&seed.to_le_bytes());
        }
        std::fs::write(host.join(format!("noise/{file}.bin")), noise).unwrap();
    }
    let head = commit(&host, "d.txt", "d\n", "Add noise");
    run(&host, &["update-ref", "refs/pull/7/head", &head]);
    run(&host, &["switch", "-q", "main"]);
    // Over a transport that packs what it sends, as a real remote does.
    let url = format!("file://{}", host.display());
    run(repository.root(), &["remote", "set-url", "origin", &url]);
    let limits = PullLimits {
        most: 64 * 1024,
        ..PullLimits::new(CancelToken::new(), Duration::from_secs(60))
    };
    let fetched = repository.fetch_pull(&pull(7), &limits, &[]);
    assert_eq!(fetched.stopped, Some(PullStop::TooLarge));
    assert_eq!(repository.commit_of(&pull_head_ref(7)), None);
    // With room for it, it comes.
    let fetched = fetch(&repository, &pull(7));
    assert_eq!(fetched.stopped, None);
    assert_eq!(repository.commit_of(&pull_head_ref(7)), Some(head));
}

/// Before, every pull request ever opened kept its two refs, and their
/// commits, for good.
#[test]
fn only_the_latest_pull_requests_keep_their_refs() {
    let dir = tempfile::tempdir().unwrap();
    let (_host, repository, _first, _head) = host_and_clone(dir.path());
    let local = repository.root().to_path_buf();
    // Refs that aren't a pull request's head or base are never touched.
    let start = run(&local, &["rev-parse", "HEAD"]);
    for name in [
        "refs/bonsai/history/main/000000001000",
        "refs/bonsai/pull/keep/me",
        "refs/bonsai/pull/3000/other",
        "refs/bonsai/pulls",
    ] {
        run(&local, &["update-ref", name, &start]);
    }
    let others = || {
        run(
            &local,
            &[
                "for-each-ref",
                "--format=%(refname)",
                "refs/heads",
                "refs/remotes",
                "refs/tags",
                "refs/bonsai/history",
                "refs/bonsai/pull/keep",
                "refs/bonsai/pull/3000",
                "refs/bonsai/pulls",
            ],
        )
    };
    let before = others();
    let most = u64::try_from(MOST_PULL_HEADS).unwrap();
    let mut pruned = Vec::new();
    for number in 1..=most + 2 {
        pruned.extend(fetch(&repository, &pull(number)).pruned);
    }
    // The two fetched first went as the last two came.
    assert_eq!(pruned, [1, 2]);
    let kept: Vec<u64> = {
        let mut kept: Vec<u64> = repository.pull_refs().iter().map(|(n, _)| *n).collect();
        kept.sort_unstable();
        kept
    };
    assert_eq!(kept, (3..=most + 2).collect::<Vec<_>>());
    assert_eq!(repository.commit_of(&pull_head_ref(1)), None);
    assert_eq!(repository.commit_of(&pull_base_ref(1)), None);
    assert_eq!(others(), before);

    // One fetched again is the latest: it outlives ones fetched since
    // it first came.
    let _ = fetch(&repository, &pull(3));
    let pruned = fetch(&repository, &pull(100)).pruned;
    assert_eq!(pruned, [4]);
    assert!(repository.commit_of(&pull_head_ref(3)).is_some());

    // Pull requests known to be closed or merged go at once, but never
    // the one being fetched.
    let limits = PullLimits::new(CancelToken::new(), Duration::from_secs(60));
    let fetched = repository.fetch_pull(&pull(101), &limits, &[10, 11, 101, 999]);
    let mut gone = fetched.pruned;
    gone.sort_unstable();
    // 5 went to make room for 101; 10 and 11 are closed.
    assert_eq!(gone, [5, 10, 11]);
    assert!(repository.commit_of(&pull_head_ref(101)).is_some());
    assert_eq!(others(), before);

    // Refs whose list was lost are older than any it names, the lowest
    // number the oldest: eighteen are left, so the third more is one
    // too many.
    std::fs::remove_file(repository.common_dir().join(bonsai_git::PULL_HEADS_FILE)).unwrap();
    assert_eq!(fetch(&repository, &pull(200)).pruned, [] as [u64; 0]);
    assert_eq!(fetch(&repository, &pull(201)).pruned, [] as [u64; 0]);
    assert_eq!(fetch(&repository, &pull(202)).pruned, [3]);
    assert_eq!(others(), before);
}

/// Before, the person's own settings for their fetches applied to this
/// one: a commit graph was written, and `gc --auto` ran after it.
#[test]
fn a_fetch_starts_no_maintenance_and_writes_no_commit_graph() {
    let dir = tempfile::tempdir().unwrap();
    let (_host, repository, _first, head) = host_and_clone(dir.path());
    let local = repository.root().to_path_buf();
    for (key, value) in [
        ("fetch.writeCommitGraph", "true"),
        ("gc.auto", "1"),
        ("gc.autoDetach", "false"),
        ("maintenance.auto", "true"),
    ] {
        run(&local, &["config", key, value]);
    }
    let packs = || {
        std::fs::read_dir(repository.common_dir().join("objects/pack"))
            .map_or(0, |entries| entries.flatten().count())
    };
    let before = packs();
    let fetched = fetch(&repository, &pull(7));
    assert!(fetched.head && fetched.base);
    assert_eq!(repository.commit_of(&pull_head_ref(7)), Some(head));
    let info = repository.common_dir().join("objects/info");
    assert!(
        !info.join("commit-graphs").exists() && !info.join("commit-graph").exists(),
        "a commit graph was written"
    );
    assert_eq!(packs(), before, "the loose objects were packed: gc ran");
}

/// Before, a file's whole diff was read into memory before its size
/// was looked at.
#[test]
fn a_diff_past_the_limit_is_stopped_while_it_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let (host, repository, _first, _head) = host_and_clone(dir.path());
    run(&host, &["switch", "-q", "topic"]);
    // More lines than a diff may have here.
    let line = "x".repeat(1023) + "\n";
    let big = line.repeat(bonsai_git::MOST_PULL_PATCH / 1024 + 64);
    let head = commit(&host, "big.txt", &big, "Add a big file");
    run(&host, &["update-ref", "refs/pull/7/head", &head]);
    run(&host, &["switch", "-q", "main"]);
    fetch(&repository, &pull(7));
    assert_eq!(
        patch(&repository, 7, "big.txt").unwrap(),
        PullPatch::TooLarge
    );
    // The others are made as before.
    assert!(matches!(
        patch(&repository, 7, "a.txt").unwrap(),
        PullPatch::Lines(_)
    ));
    // A diff nobody waits for any more isn't made.
    let cancel = CancelToken::new();
    cancel.cancel();
    let from = repository
        .pull_merge_base(&pull_base_ref(7), &pull_head_ref(7))
        .unwrap();
    let stopped = repository.pull_file_patch(&from, &pull_head_ref(7), "big.txt", None, &cancel);
    assert!(
        matches!(stopped, Err(bonsai_git::Error::Cancelled)),
        "{stopped:?}"
    );
}

/// Before, a filter that only added a pull request's head to the walk
/// said it was empty, so the history took itself for unfiltered.
#[test]
fn a_filter_that_walks_from_a_pull_requests_head_isnt_empty() {
    assert!(LogFilter::default().is_empty());
    let with_head = LogFilter {
        also: vec![pull_head_ref(7)],
        ..LogFilter::default()
    };
    assert!(!with_head.is_empty());
}

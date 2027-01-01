use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use bonsai_git::{
    CancelToken, CloneOptions, CloneProgress, Error, Git, RemoteFailure, RemoteRefs, Repository,
};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str]) {
    let mut full = vec![
        "-c",
        "user.name=Bonsai",
        "-c",
        "user.email=bonsai@example.com",
    ];
    full.extend_from_slice(args);
    git().run(&git().command(full).cwd(path)).unwrap();
}

/// A source repository with a few commits.
fn source(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("source");
    Repository::init(&git(), &path, Some("main")).unwrap();
    for i in 0..20 {
        std::fs::write(
            path.join(format!("file{i}.txt")),
            format!("content {i}\n").repeat(50),
        )
        .unwrap();
        run(&path, &["add", "."]);
        run(&path, &["commit", "--quiet", "-m", &format!("commit {i}")]);
    }
    path
}

#[test]
fn clones_a_file_url_with_progress() {
    let dir = tempfile::tempdir().unwrap();
    let source = source(dir.path());
    let url = format!("file://{}", source.display());
    let destination = dir.path().join("clone");
    let updates: Arc<Mutex<Vec<CloneProgress>>> = Arc::default();
    let sink = updates.clone();

    let repository = Repository::clone_from(
        &git(),
        &url,
        &destination,
        move |p| sink.lock().unwrap().push(p),
        None,
    )
    .unwrap();

    assert!(destination.join("file19.txt").exists());
    assert_eq!(
        repository.work_dir().unwrap().canonicalize().unwrap(),
        destination.canonicalize().unwrap()
    );
    let updates = updates.lock().unwrap();
    assert!(
        updates.iter().any(|p| p.phase == "Receiving objects"),
        "{updates:?}"
    );
    let snapshot = repository.snapshot().unwrap();
    assert_eq!(snapshot.remotes.len(), 1);
    assert_eq!(snapshot.remotes[0].name, "origin");
}

#[test]
fn a_missing_source_is_reported_as_not_found_and_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("clone");
    let url = format!("file://{}", dir.path().join("nope").display());
    let error = Repository::clone_from(&git(), &url, &destination, |_| {}, None).unwrap_err();
    assert_eq!(
        error.remote_failure(),
        Some(RemoteFailure::NotFound),
        "{error}"
    );
    assert!(
        error
            .to_string()
            .starts_with("The repository was not found.")
    );
    assert!(!destination.exists());
}

#[test]
fn a_cancelled_clone_removes_its_folder() {
    let dir = tempfile::tempdir().unwrap();
    let source = source(dir.path());
    let destination = dir.path().join("clone");
    let token = CancelToken::new();
    token.cancel();
    let error = Repository::clone_from(
        &git(),
        &format!("file://{}", source.display()),
        &destination,
        |_| {},
        Some(token),
    )
    .unwrap_err();
    assert!(matches!(error, Error::Cancelled));
    assert!(!destination.exists());
}

#[test]
fn a_shallow_clone_keeps_every_branch_and_fills_in_history_later() {
    let dir = tempfile::tempdir().unwrap();
    let source = source(dir.path());
    run(&source, &["branch", "side", "HEAD~5"]);
    let destination = dir.path().join("clone");
    let options = CloneOptions {
        shallow: true,
        ..CloneOptions::default()
    };

    let repository = Repository::clone_with(
        &git(),
        &format!("file://{}", source.display()),
        &destination,
        options,
        |_| {},
        None,
    )
    .unwrap();

    assert!(repository.is_shallow().unwrap());
    let count = |repository: &Repository| {
        let output = git()
            .run(
                &git()
                    .command(["rev-list", "--count", "HEAD"])
                    .cwd(repository.root()),
            )
            .unwrap();
        output.stdout_lossy().trim().parse::<usize>().unwrap()
    };
    assert_eq!(count(&repository), 1);
    let remote = repository.snapshot().unwrap().remote_branches;
    assert!(
        remote.iter().any(|b| b.name == "side"),
        "the other branch came too: {remote:?}"
    );

    repository.fetch_full_history().unwrap();
    assert!(!repository.is_shallow().unwrap());
    assert_eq!(count(&repository), 20);
}

#[test]
fn a_partial_clone_downloads_file_contents_as_needed() {
    let dir = tempfile::tempdir().unwrap();
    let source = source(dir.path());
    run(&source, &["config", "uploadpack.allowFilter", "true"]);
    let destination = dir.path().join("clone");
    let options = CloneOptions {
        files_on_demand: true,
        ..CloneOptions::default()
    };
    let repository = Repository::clone_with(
        &git(),
        &format!("file://{}", source.display()),
        &destination,
        options,
        |_| {},
        None,
    )
    .unwrap();
    assert!(repository.is_partial().unwrap());
    assert!(!repository.is_shallow().unwrap());
    // Every commit is there; an old file's contents arrive when read.
    let output = git()
        .run(
            &git()
                .command(["log", "-p", "--format=%H"])
                .cwd(repository.root()),
        )
        .unwrap();
    assert!(
        output
            .stdout_lossy()
            .lines()
            .filter(|l| l.len() == 40)
            .count()
            >= 20
    );

    let full = Repository::clone_from(
        &git(),
        &format!("file://{}", source.display()),
        &dir.path().join("full"),
        |_| {},
        None,
    )
    .unwrap();
    assert!(!full.is_partial().unwrap());
}

#[test]
fn saves_a_bundle_that_clones_like_a_url() {
    let dir = tempfile::tempdir().unwrap();
    let source_path = source(dir.path());
    run(&source_path, &["branch", "topic", "HEAD~3"]);
    run(&source_path, &["tag", "v1", "HEAD~5"]);
    let source = Repository::discover(&git(), &source_path).unwrap();
    let bundle = dir.path().join("source.bundle");

    source.save_bundle(&bundle).unwrap();

    assert_eq!(
        bonsai_git::clone_name(&bundle.to_string_lossy()).as_deref(),
        Some("source")
    );
    let destination = dir.path().join("copy");
    Repository::clone_from(
        &git(),
        &bundle.to_string_lossy(),
        &destination,
        |_| {},
        None,
    )
    .unwrap();
    assert!(destination.join("file19.txt").exists());
    let refs = git()
        .run(
            &git()
                .command(["for-each-ref", "--format=%(refname)"])
                .cwd(&destination),
        )
        .unwrap()
        .stdout_lossy();
    assert!(refs.contains("refs/remotes/origin/topic"), "{refs}");
    assert!(refs.contains("refs/tags/v1"), "{refs}");
}

#[test]
fn a_bundle_clones_the_branch_shown_as_its_default() {
    let dir = tempfile::tempdir().unwrap();
    let source_path = source(dir.path());
    // `main` (checked out) and `master` share a commit, so the bundle's
    // HEAD could be either. Older Git alone picks `master`; newer Git
    // reads HEAD's branch from the bundle and agrees with Bonsai.
    run(&source_path, &["branch", "master"]);
    let source = Repository::discover(&git(), &source_path).unwrap();
    let bundle = dir.path().join("source.bundle");
    source.save_bundle(&bundle).unwrap();
    let url = bundle.to_string_lossy().into_owned();

    let refs = RemoteRefs::list(&git(), &url, None).unwrap();
    assert_eq!(refs.default_branch.as_deref(), Some("main"));
    assert!(refs.default_guessed);

    let head = |repository: &Repository| match repository.snapshot().unwrap().head {
        bonsai_git::Head::Branch { name, .. } => name,
        other @ bonsai_git::Head::Detached { .. } => panic!("{other:?}"),
    };
    let plain =
        Repository::clone_from(&git(), &url, &dir.path().join("plain"), |_| {}, None).unwrap();
    let guessed = head(&plain);
    assert!(
        guessed == "master" || guessed == "main",
        "Git's own guess: {guessed}"
    );

    for (folder, single_branch) in [("all", false), ("one", true)] {
        let options = CloneOptions {
            branch: refs.branch_to_clone(refs.default_branch.as_deref()),
            single_branch,
            ..CloneOptions::default()
        };
        let clone = Repository::clone_with(
            &git(),
            &url,
            &dir.path().join(folder),
            options,
            |_| {},
            None,
        )
        .unwrap();
        assert_eq!(head(&clone), "main", "{folder}");
    }
}

#[test]
fn refuses_to_bundle_missing_history() {
    let dir = tempfile::tempdir().unwrap();
    let empty_path = dir.path().join("empty");
    let empty = Repository::init(&git(), &empty_path, Some("main")).unwrap();
    let bundle = dir.path().join("x.bundle");
    assert!(matches!(empty.save_bundle(&bundle), Err(Error::Refused(_))));

    let source = source(dir.path());
    let shallow = Repository::clone_with(
        &git(),
        &format!("file://{}", source.display()),
        &dir.path().join("shallow"),
        CloneOptions {
            shallow: true,
            ..CloneOptions::default()
        },
        |_| {},
        None,
    )
    .unwrap();
    assert!(matches!(
        shallow.save_bundle(&bundle),
        Err(Error::Refused(_))
    ));
    assert!(!bundle.exists());
}

#[test]
fn lists_a_remotes_branches_and_clones_one_of_them_alone() {
    let dir = tempfile::tempdir().unwrap();
    let source = source(dir.path());
    run(&source, &["branch", "side", "HEAD~5"]);
    run(&source, &["tag", "v1"]);
    let url = format!("file://{}", source.display());

    let refs = RemoteRefs::list(&git(), &url, None).unwrap();
    assert_eq!(refs.default_branch.as_deref(), Some("main"));
    assert_eq!(refs.branches, ["main", "side"]);
    assert_eq!(refs.tags, ["v1"]);

    let options = CloneOptions {
        branch: Some("side".into()),
        single_branch: true,
        ..CloneOptions::default()
    };
    let repository = Repository::clone_with(
        &git(),
        &url,
        &dir.path().join("clone"),
        options,
        |_| {},
        None,
    )
    .unwrap();
    let snapshot = repository.snapshot().unwrap();
    assert!(
        matches!(&snapshot.head, bonsai_git::Head::Branch { name, .. } if name == "side"),
        "{:?}",
        snapshot.head
    );
    let remote: Vec<_> = snapshot
        .remote_branches
        .iter()
        .map(|b| b.name.as_str())
        .filter(|name| *name != "HEAD")
        .collect();
    assert_eq!(remote, ["side"]);
}

#[test]
fn listing_a_missing_repository_says_it_was_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let error = RemoteRefs::list(
        &git(),
        &dir.path().join("missing").display().to_string(),
        None,
    )
    .unwrap_err();
    assert_eq!(
        error.remote_failure(),
        Some(RemoteFailure::NotFound),
        "{error}"
    );
}

#[test]
fn an_ext_url_never_runs_its_command() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("ran");
    let url = format!("ext::sh -c touch% {}", marker.display());
    // Even when the user's configuration allows the transport.
    let git = git()
        .with_env("GIT_CONFIG_COUNT", "1")
        .with_env("GIT_CONFIG_KEY_0", "protocol.ext.allow")
        .with_env("GIT_CONFIG_VALUE_0", "always");
    assert!(RemoteRefs::list(&git, &url, None).is_err());
    assert!(Repository::clone_from(&git, &url, &dir.path().join("clone"), |_| {}, None).is_err());
    assert!(!marker.exists());
}

#[test]
fn starts_from_a_bundle_and_fetches_only_whats_newer() {
    if git().version() < bonsai_git::CLONE_BUNDLE_URI_SINCE {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let source = source(dir.path());
    let bundle = dir.path().join("old.bundle");
    // A bundle needs a ref: history up to five commits ago.
    run(&source, &["branch", "old", "main~5"]);
    run(
        &source,
        &["bundle", "create", bundle.to_str().unwrap(), "old"],
    );
    run(&source, &["branch", "-D", "old"]);
    let url = format!("file://{}", source.display());
    let repository = Repository::clone_with(
        &git(),
        &url,
        &dir.path().join("clone"),
        CloneOptions {
            start_from: Some(bundle.to_string_lossy().into_owned()),
            // Git can't make a shallow clone from a bundle: left out.
            shallow: true,
            ..CloneOptions::default()
        },
        |_| {},
        None,
    )
    .unwrap();
    assert!(!repository.is_shallow().unwrap());
    assert!(repository.root().join("file19.txt").exists());
    assert_eq!(bonsai_git::bundle_start_problem(&bundle), None);
    // Git used the bundle; its refs go.
    assert!(repository.forget_clone_bundle());
    let refs = git()
        .run(
            &git()
                .command(["for-each-ref", "refs/bundles/"])
                .cwd(repository.root()),
        )
        .unwrap();
    assert_eq!(refs.stdout_lossy(), "");

    // A bundle Git can't read: the clone still works, from the server.
    let repository = Repository::clone_with(
        &git(),
        &url,
        &dir.path().join("without"),
        CloneOptions {
            start_from: Some(
                dir.path()
                    .join("missing.bundle")
                    .to_string_lossy()
                    .into_owned(),
            ),
            ..CloneOptions::default()
        },
        |_| {},
        None,
    )
    .unwrap();
    assert!(repository.root().join("file19.txt").exists());
    assert!(!repository.forget_clone_bundle());
}

#[test]
fn says_why_a_clone_cant_start_from_a_bundle() {
    use bonsai_git::bundle_start_problem;
    let dir = tempfile::tempdir().unwrap();
    let source = source(dir.path());
    let file = |name: &str| dir.path().join(name);
    // Only HEAD: Git starts from branches.
    run(
        &source,
        &[
            "bundle",
            "create",
            file("head.bundle").to_str().unwrap(),
            "HEAD",
        ],
    );
    assert_eq!(
        bundle_start_problem(&file("head.bundle")),
        Some("This bundle has no branches to start from.")
    );
    // Only what's after an earlier commit.
    run(
        &source,
        &[
            "bundle",
            "create",
            file("recent.bundle").to_str().unwrap(),
            "main~3..main",
        ],
    );
    assert!(
        bundle_start_problem(&file("recent.bundle"))
            .unwrap()
            .contains("only adds to earlier history")
    );
    // Without file contents.
    let filtered = file("filtered.bundle");
    run(
        &source,
        &[
            "bundle",
            "create",
            filtered.to_str().unwrap(),
            "--filter=blob:none",
            "main",
        ],
    );
    if std::fs::read(&filtered).is_ok_and(|bytes| bytes.starts_with(b"# v3")) {
        assert!(
            bundle_start_problem(&filtered)
                .unwrap()
                .contains("leaves out file contents")
        );
    }
    // Many branches: a header over a megabyte.
    let mut input = String::new();
    for i in 0..15_000 {
        input += "create refs/heads/topic/a-rather-long-branch-name-";
        input += &i.to_string();
        input += " main
";
    }
    git()
        .run(
            &git()
                .command(["update-ref", "--stdin"])
                .cwd(&source)
                .stdin(input.into_bytes()),
        )
        .unwrap();
    run(
        &source,
        &[
            "bundle",
            "create",
            file("big.bundle").to_str().unwrap(),
            "--branches",
        ],
    );
    assert_eq!(bundle_start_problem(&file("big.bundle")), None);
    std::fs::write(file("notes.txt"), "not a bundle\n").unwrap();
    assert_eq!(
        bundle_start_problem(&file("notes.txt")),
        Some("This file isn't a Git bundle.")
    );
    assert_eq!(
        bundle_start_problem(&file("missing.bundle")),
        Some("Bonsai can't read this file.")
    );
    run(
        &source,
        &[
            "bundle",
            "create",
            file("all.bundle").to_str().unwrap(),
            "--all",
        ],
    );
    assert_eq!(bundle_start_problem(&file("all.bundle")), None);
}

/// A password in the address never reaches the command record (the
/// activity log, and the error a failed clone shows), also when it has
/// a `'`, which a URL allows there.
#[test]
fn keeps_a_password_with_an_apostrophe_out_of_the_record() {
    let dir = tempfile::tempdir().unwrap();
    let git = git()
        .with_env("GIT_CONFIG_GLOBAL", "/dev/null")
        .with_env("GIT_CONFIG_NOSYSTEM", "1")
        .with_env("NO_PROXY", "127.0.0.1")
        .with_env("no_proxy", "127.0.0.1");
    // Nothing listens on port 9.
    let plain = Repository::clone_from(
        &git,
        "http://ada:hunt-secret@127.0.0.1:9/app.git",
        &dir.path().join("a"),
        |_| {},
        None,
    );
    let Err(Error::Failed { record }) = plain else {
        panic!("the clone should fail");
    };
    assert!(!format!("{record:?}").contains("hunt-secret"), "{record:?}");

    let quoted = Repository::clone_from(
        &git,
        "http://ada:it's-hunt-secret@127.0.0.1:9/app.git",
        &dir.path().join("b"),
        |_| {},
        None,
    );
    let Err(Error::Failed { record }) = quoted else {
        panic!("the clone should fail");
    };
    assert!(
        !format!("{record:?}").contains("hunt-secret"),
        "the record shows the password: {:?}",
        record.args
    );
}

use std::path::{Path, PathBuf};

use bonsai_git::{Git, Oid, Repository, SubmoduleCheckout, SubmoduleState};

/// Git that may clone submodules from a local folder, which Git refuses by
/// default since 2.38.
fn git() -> Git {
    Git::locate(None)
        .expect("git is installed")
        .with_env("GIT_CONFIG_COUNT", "1")
        .with_env("GIT_CONFIG_KEY_0", "protocol.file.allow")
        .with_env("GIT_CONFIG_VALUE_0", "always")
}

fn run(path: &Path, args: &[&str]) -> String {
    git()
        .run(&git().command(args.iter().copied()).cwd(path))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned()
}

fn repo(path: &Path) -> Repository {
    std::fs::create_dir_all(path).unwrap();
    let repository = Repository::init(&git(), path, Some("main")).unwrap();
    for (key, value) in [
        ("user.name", "Ada Lovelace"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(path, &["config", key, value]);
    }
    repository
}

#[test]
fn adds_lists_updates_and_removes_submodules() {
    let dir = tempfile::tempdir().unwrap();
    let library = dir.path().join("library");
    repo(&library);
    std::fs::write(library.join("lib.txt"), "one\n").unwrap();
    run(&library, &["add", "."]);
    run(&library, &["commit", "-qm", "One"]);
    let first = run(&library, &["rev-parse", "HEAD"]);

    let app = dir.path().join("app");
    let repository = repo(&app);
    std::fs::write(app.join("app.txt"), "app\n").unwrap();
    run(&app, &["add", "."]);
    run(&app, &["commit", "-qm", "App"]);
    assert_eq!(repository.submodules().unwrap(), []);

    let url = library.to_string_lossy().into_owned();
    repository
        .add_submodule(&url, Path::new("vendor/library"))
        .unwrap();
    run(&app, &["commit", "-qm", "Add library"]);
    let submodules = repository.submodules().unwrap();
    assert_eq!(submodules.len(), 1);
    assert_eq!(submodules[0].path, PathBuf::from("vendor/library"));
    assert_eq!(submodules[0].url.as_deref(), Some(url.as_str()));
    assert_eq!(submodules[0].oid.as_str(), first);
    assert_eq!(submodules[0].state, SubmoduleState::UpToDate);
    assert_eq!(repository.snapshot().unwrap().submodules, submodules);

    // A new commit upstream: Update to Latest checks it out, and the
    // submodule shows as on another commit until that is committed.
    std::fs::write(library.join("lib.txt"), "two\n").unwrap();
    run(&library, &["commit", "-qam", "Two"]);
    let second = run(&library, &["rev-parse", "HEAD"]);
    repository.update_submodules_remote(&[]).unwrap();
    let submodule = &repository.submodules().unwrap()[0];
    assert_eq!(submodule.oid.as_str(), second);
    assert_eq!(submodule.state, SubmoduleState::OtherCommit);
    let path = Path::new("vendor/library");
    let forward =
        repository.submodule_move(path, Some(Oid::new(&first)), Some(Oid::new(&second)), false);
    assert!(forward.readable);
    let summaries: Vec<&str> = forward.added.iter().map(|c| c.summary.as_str()).collect();
    assert_eq!(summaries, ["Two"]);
    assert_eq!(forward.removed, []);
    let back =
        repository.submodule_move(path, Some(Oid::new(&second)), Some(Oid::new(&first)), false);
    assert_eq!(back.added, []);
    assert_eq!(back.removed.len(), 1);

    // Update goes back to the recorded commit.
    repository
        .update_submodules(&[PathBuf::from("vendor/library")])
        .unwrap();
    let submodule = &repository.submodules().unwrap()[0];
    assert_eq!(submodule.oid.as_str(), first);
    assert_eq!(submodule.state, SubmoduleState::UpToDate);

    repository
        .remove_submodule(Path::new("vendor/library"))
        .unwrap();
    run(&app, &["commit", "-qm", "Remove library"]);
    assert_eq!(repository.submodules().unwrap(), []);
    assert!(!app.join("vendor/library").exists());
}

#[test]
fn a_fresh_clone_lists_submodules_as_not_initialized() {
    let dir = tempfile::tempdir().unwrap();
    let library = dir.path().join("library");
    repo(&library);
    run(&library, &["commit", "-q", "--allow-empty", "-m", "One"]);
    let app = dir.path().join("app");
    let repository = repo(&app);
    repository
        .add_submodule(&library.to_string_lossy(), Path::new("lib"))
        .unwrap();
    run(&app, &["commit", "-qm", "Add lib"]);

    let clone = dir.path().join("clone");
    run(
        dir.path(),
        &[
            "clone",
            "-q",
            &app.to_string_lossy(),
            &clone.to_string_lossy(),
        ],
    );
    let cloned = Repository::open(&git(), &clone).unwrap();
    assert_eq!(
        cloned.submodules().unwrap()[0].state,
        SubmoduleState::NotInitialized
    );
    cloned.update_submodules(&[]).unwrap();
    assert_eq!(
        cloned.submodules().unwrap()[0].state,
        SubmoduleState::UpToDate
    );
}

#[test]
fn changes_a_submodules_url_and_branch_and_syncs_a_pulled_url() {
    let dir = tempfile::tempdir().unwrap();
    let library = dir.path().join("library");
    repo(&library);
    run(&library, &["commit", "-q", "--allow-empty", "-m", "One"]);
    let moved = dir.path().join("moved-library");
    run(
        dir.path(),
        &[
            "clone",
            "-q",
            "--bare",
            library.to_str().unwrap(),
            moved.to_str().unwrap(),
        ],
    );

    let app = dir.path().join("app");
    let repository = repo(&app);
    let url = library.to_string_lossy().into_owned();
    repository.add_submodule(&url, Path::new("lib")).unwrap();
    run(&app, &["commit", "-qm", "Add library"]);
    let submodule_remote = || run(&app.join("lib"), &["remote", "get-url", "origin"]);

    let new_url = moved.to_string_lossy().into_owned();
    repository
        .set_submodule_url(Path::new("lib"), &new_url)
        .unwrap();
    repository
        .set_submodule_branch(Path::new("lib"), Some("main"))
        .unwrap();
    let submodule = &repository.submodules().unwrap()[0];
    assert_eq!(submodule.url.as_deref(), Some(new_url.as_str()));
    assert_eq!(submodule.branch.as_deref(), Some("main"));
    assert_eq!(submodule_remote(), new_url);
    assert_eq!(submodule.local_url.as_deref(), Some(new_url.as_str()));
    repository
        .set_submodule_branch(Path::new("lib"), None)
        .unwrap();
    assert_eq!(repository.submodules().unwrap()[0].branch, None);
    run(&app, &["commit", "-qam", "Move library"]);

    // Another clone pulls the move: syncing points it at the new URL.
    let other = dir.path().join("other");
    run(
        dir.path(),
        &[
            "clone",
            "-q",
            app.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    let other_repository = Repository::open(&git(), &other).unwrap();
    other_repository.update_submodules(&[]).unwrap();
    run(&other, &["config", "submodule.lib.url", &url]);
    run(&other.join("lib"), &["remote", "set-url", "origin", &url]);
    other_repository.sync_submodule_urls(&[]).unwrap();
    assert_eq!(run(&other, &["config", "submodule.lib.url"]), new_url);
    assert_eq!(
        run(&other.join("lib"), &["remote", "get-url", "origin"]),
        new_url
    );
}

#[test]
fn edits_a_submodule_named_apart_from_its_path() {
    let dir = tempfile::tempdir().unwrap();
    // Git resolves a relative URL from where the repository really is, and
    // a Mac's temporary folder is behind a link.
    let base = dir.path().canonicalize().unwrap();
    let library = base.join("library");
    repo(&library);
    run(&library, &["commit", "-q", "--allow-empty", "-m", "One"]);
    let app = base.join("app");
    let repository = repo(&app);
    run(
        &app,
        &[
            "submodule",
            "add",
            "-q",
            "--name",
            "my parser.v2",
            library.to_str().unwrap(),
            "vendor/lib",
        ],
    );
    run(&app, &["commit", "-qm", "Add library"]);
    let path = Path::new("vendor/lib");
    repository.set_submodule_url(path, "../elsewhere").unwrap();
    repository.set_submodule_branch(path, Some("dev")).unwrap();
    let submodule = &repository.submodules().unwrap()[0];
    assert_eq!(submodule.name, "my parser.v2");
    assert_eq!(
        submodule.local_url.as_deref(),
        Some(base.join("elsewhere").to_str().unwrap())
    );
    assert_eq!(submodule.url.as_deref(), Some("../elsewhere"));
    assert_eq!(submodule.branch.as_deref(), Some("dev"));
    repository.set_submodule_branch(path, None).unwrap();
    repository.set_submodule_branch(path, None).unwrap();
    assert_eq!(
        run(
            &app,
            &["config", "-f", ".gitmodules", "--get-regexp", "submodule"]
        )
        .lines()
        .count(),
        2
    );
}

#[test]
fn settles_a_submodule_both_sides_moved() {
    let dir = tempfile::tempdir().unwrap();
    let library = dir.path().join("library");
    repo(&library);
    let commit = |file: &str, message: &str| {
        std::fs::write(library.join(file), "x\n").unwrap();
        run(&library, &["add", "."]);
        run(&library, &["commit", "-qm", message]);
        run(&library, &["rev-parse", "HEAD"])
    };
    let start = commit("lib.txt", "Start");
    run(&library, &["switch", "-qc", "fast"]);
    let fast = commit("fast.txt", "Faster parsing");
    run(&library, &["switch", "-qc", "safe", &start]);
    let safe = commit("safe.txt", "Safer defaults");
    run(
        &library,
        &["merge", "-q", "--no-edit", "fast", "-m", "Merge fast"],
    );
    let both = run(&library, &["rev-parse", "HEAD"]);
    // A later merge has both too, but isn't the earliest.
    commit("later.txt", "Later");

    let app = dir.path().join("app");
    let repository = repo(&app);
    std::fs::write(app.join("app.txt"), "app\n").unwrap();
    run(&app, &["add", "."]);
    run(&app, &["commit", "-qm", "App"]);
    let url = library.to_string_lossy().into_owned();
    repository
        .add_submodule(&url, Path::new("vendor/lib"))
        .unwrap();
    let sub = app.join("vendor/lib");
    let pin = |oid: &str, message: &str| {
        run(&sub, &["checkout", "-q", "--detach", oid]);
        run(&app, &["add", "vendor/lib"]);
        run(&app, &["commit", "-qm", message]);
    };
    pin(&start, "Add the library");
    run(&app, &["switch", "-qc", "parser"]);
    pin(&fast, "Use the faster parser");
    run(&app, &["switch", "-q", "main"]);
    pin(&safe, "Use safer defaults");
    let merge = git()
        .run_unchecked(&git().command(["merge", "-q", "parser"]).cwd(&app))
        .unwrap();
    assert!(!merge.status.success());

    assert_eq!(
        repository.submodule_conflict(Path::new("app.txt")).unwrap(),
        None
    );
    let conflict = repository
        .submodule_conflict(Path::new("vendor/lib"))
        .unwrap()
        .unwrap();
    assert!(conflict.cloned);
    assert_eq!(conflict.base, Some(Oid::new(&start)));
    let ours = conflict.ours.unwrap();
    assert_eq!(ours.oid, Oid::new(&safe));
    assert_eq!(ours.summary.as_deref(), Some("Safer defaults"));
    assert_eq!(conflict.theirs.unwrap().oid, Oid::new(&fast));
    let containing: Vec<Oid> = conflict.containing.iter().map(|c| c.oid.clone()).collect();
    assert_eq!(containing, [Oid::new(&both)]);
    assert_eq!(conflict.checked_out, None);

    // Taking theirs records their commit, not the one checked out.
    repository
        .resolve_with(&[PathBuf::from("vendor/lib")], bonsai_git::Side::Theirs)
        .unwrap();
    assert_eq!(run(&app, &["rev-parse", ":vendor/lib"]), fast);
    assert_eq!(run(&sub, &["rev-parse", "HEAD"]), fast);

    // Settling on the commit with both instead checks it out too.
    assert_eq!(
        repository
            .submodule_conflict(Path::new("vendor/lib"))
            .unwrap(),
        None
    );
    assert_eq!(
        repository
            .resolve_submodule(Path::new("vendor/lib"), &Oid::new(&both))
            .unwrap(),
        SubmoduleCheckout::Moved
    );
    assert_eq!(run(&app, &["rev-parse", ":vendor/lib"]), both);
    assert_eq!(run(&sub, &["rev-parse", "HEAD"]), both);

    // A submodule with its own changes keeps its checkout.
    std::fs::write(sub.join("lib.txt"), "mine\n").unwrap();
    assert_eq!(
        repository
            .resolve_submodule(Path::new("vendor/lib"), &Oid::new(&safe))
            .unwrap(),
        SubmoduleCheckout::HasChanges
    );
    assert_eq!(run(&app, &["rev-parse", ":vendor/lib"]), safe);
    assert_eq!(run(&sub, &["rev-parse", "HEAD"]), both);
}

#[test]
fn removes_a_submodule_one_side_deleted_without_losing_its_changes() {
    let dir = tempfile::tempdir().unwrap();
    let library = dir.path().join("library");
    repo(&library);
    let commit = |file: &str| {
        std::fs::write(library.join(file), "x\n").unwrap();
        run(&library, &["add", "."]);
        run(&library, &["commit", "-qm", file]);
        run(&library, &["rev-parse", "HEAD"])
    };
    let start = commit("lib.txt");
    let newer = commit("more.txt");

    let app = dir.path().join("app");
    let repository = repo(&app);
    std::fs::write(app.join("app.txt"), "app\n").unwrap();
    run(&app, &["add", "."]);
    run(&app, &["commit", "-qm", "App"]);
    let url = library.to_string_lossy().into_owned();
    repository
        .add_submodule(&url, Path::new("vendor/lib"))
        .unwrap();
    let sub = app.join("vendor/lib");
    run(&sub, &["checkout", "-q", "--detach", &start]);
    run(&app, &["add", "vendor/lib"]);
    run(&app, &["commit", "-qm", "Add the library"]);
    run(&app, &["switch", "-qc", "drop"]);
    run(&app, &["rm", "-q", "--cached", "vendor/lib"]);
    run(&app, &["commit", "-qm", "Drop the library"]);
    run(&app, &["switch", "-q", "main"]);
    run(&sub, &["checkout", "-q", "--detach", &newer]);
    run(&app, &["add", "vendor/lib"]);
    run(&app, &["commit", "-qm", "Newer library"]);
    let merge = git()
        .run_unchecked(&git().command(["merge", "-q", "drop"]).cwd(&app))
        .unwrap();
    assert!(!merge.status.success());

    let conflict = repository
        .submodule_conflict(Path::new("vendor/lib"))
        .unwrap()
        .unwrap();
    assert_eq!(conflict.ours.unwrap().oid, Oid::new(&newer));
    assert_eq!(conflict.theirs, None);
    assert_eq!(conflict.containing, []);

    // Their side deleted it; its folder has work of its own, so it stays.
    std::fs::write(sub.join("notes.txt"), "mine\n").unwrap();
    repository
        .resolve_with(&[PathBuf::from("vendor/lib")], bonsai_git::Side::Theirs)
        .unwrap();
    assert_eq!(run(&app, &["ls-files", "--stage", "--", "vendor/lib"]), "");
    assert!(sub.join("notes.txt").exists());

    // Clean and absorbed, the folder goes; its history stays in the
    // repository's own Git folder.
    std::fs::remove_file(sub.join("notes.txt")).unwrap();
    assert_eq!(
        repository
            .remove_conflicted_submodule(Path::new("vendor/lib"))
            .unwrap(),
        bonsai_git::SubmoduleFolder::Removed
    );
    assert!(!sub.exists());

    // Recording a commit for a submodule that isn't cloned here says so.
    let other = Oid::new("1".repeat(40));
    let checkout = repository
        .resolve_submodule(Path::new("vendor/lib"), &other)
        .unwrap();
    assert_eq!(checkout, SubmoduleCheckout::NotCloned);
    assert!(
        checkout
            .note(Path::new("vendor/lib"), &other)
            .unwrap()
            .contains("isn't cloned here")
    );
}

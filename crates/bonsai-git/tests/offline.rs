use std::path::{Path, PathBuf};

use bonsai_git::{Git, OfflinePlan, OfflineScope, Repository};

/// Git that may clone from a local folder, which Git refuses for
/// submodules by default since 2.38.
fn git() -> Git {
    Git::locate(None)
        .expect("git is installed")
        .with_env("GIT_CONFIG_COUNT", "1")
        .with_env("GIT_CONFIG_KEY_0", "protocol.file.allow")
        .with_env("GIT_CONFIG_VALUE_0", "always")
}

fn run(dir: &Path, args: &[&str]) -> String {
    let output = git()
        .run(
            &git()
                .command(
                    ["-c", "user.name=Ada", "-c", "user.email=ada@example.com"]
                        .into_iter()
                        .chain(["-c", "commit.gpgsign=false"])
                        .chain(args.iter().copied()),
                )
                .cwd(dir),
        )
        .unwrap();
    output.stdout_lossy().trim().to_owned()
}

fn commit(dir: &Path, file: &str, text: &str) {
    std::fs::write(dir.join(file), text).unwrap();
    run(dir, &["add", "."]);
    run(dir, &["commit", "-qm", text]);
}

/// A server with three versions of `a.txt` on main and a `side` branch.
fn origin(base: &Path) -> PathBuf {
    let origin = base.join("origin");
    std::fs::create_dir(&origin).unwrap();
    run(&origin, &["init", "-q", "-b", "main"]);
    run(&origin, &["config", "uploadpack.allowFilter", "true"]);
    run(
        &origin,
        &["config", "uploadpack.allowAnySHA1InWant", "true"],
    );
    for version in ["one", "two", "three"] {
        commit(&origin, "a.txt", version);
    }
    run(&origin, &["switch", "-qc", "side"]);
    commit(&origin, "b.txt", "side");
    run(&origin, &["switch", "-q", "main"]);
    origin
}

fn clone(base: &Path, origin: &Path, options: &[&str], name: &str) -> Repository {
    let url = format!("file://{}", origin.display());
    let mut args = vec!["clone", "-q", "--no-local"];
    args.extend(options);
    args.extend([url.as_str(), name]);
    run(base, &args);
    Repository::open(&git(), &base.join(name)).unwrap()
}

#[test]
fn a_full_clone_only_needs_new_commits() {
    let dir = tempfile::tempdir().unwrap();
    let origin = origin(dir.path());
    let repository = clone(dir.path(), &origin, &[], "clone");
    let readiness = repository.offline_readiness(None).unwrap();
    assert!(readiness.ready(), "{readiness:?}");
    assert_eq!(readiness.remotes, ["origin"]);
    assert!(!readiness.shallow);
    assert_eq!(readiness.files, None);
    assert_eq!(readiness.lfs_missing, None);
    assert!(readiness.submodules.is_empty());

    // A fetch is all there is to do, and it's remembered.
    let plan = OfflinePlan::everything(&readiness);
    assert_eq!(
        plan,
        OfflinePlan {
            fetch: true,
            ..OfflinePlan::default()
        }
    );
    commit(&origin, "a.txt", "four");
    repository.prepare_offline(plan, None, None).unwrap();
    let readiness = repository.offline_readiness(None).unwrap();
    assert!(readiness.last_fetch.is_some());
    assert_eq!(
        run(
            repository.root(),
            &["log", "-1", "--format=%s", "origin/main"]
        ),
        "four"
    );
}

#[test]
fn downloads_a_partial_clones_files_for_the_branch_then_everything() {
    let dir = tempfile::tempdir().unwrap();
    let origin = origin(dir.path());
    let repository = clone(dir.path(), &origin, &["--filter=blob:none"], "clone");
    let readiness = repository.offline_readiness(None).unwrap();
    let files = readiness.files.clone().expect("a partial clone");
    // "one" and "two" on main; "three" is checked out. Side's b.txt only
    // counts for everything.
    assert_eq!(files.branch, 2, "{files:?}");
    assert_eq!(files.all, 3, "{files:?}");
    assert!(files.complete);
    assert!(!readiness.ready());

    // The upstream's history counts as the branch's: a commit only it
    // has is downloaded with it.
    commit(&origin, "a.txt", "four");
    commit(&origin, "a.txt", "five");
    let plan = OfflinePlan {
        fetch: true,
        files: Some(OfflineScope::Branch),
        ..OfflinePlan::default()
    };
    repository.prepare_offline(plan, None, None).unwrap();
    let readiness = repository.offline_readiness(None).unwrap();
    let files = readiness.files.clone().unwrap();
    assert_eq!((files.branch, files.all), (0, 1), "{files:?}");

    repository
        .prepare_offline(OfflinePlan::everything(&readiness), None, None)
        .unwrap();
    let readiness = repository.offline_readiness(None).unwrap();
    // Still a partial clone, with nothing left on the server.
    assert_eq!(readiness.files.unwrap().all, 0);
    assert!(readiness.lfs_missing.is_none());
}

#[test]
fn fetches_what_a_shallow_clone_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let origin = origin(dir.path());
    let repository = clone(dir.path(), &origin, &["--depth=1"], "clone");
    let readiness = repository.offline_readiness(None).unwrap();
    assert!(readiness.shallow);
    assert!(!readiness.ready());
    let plan = OfflinePlan::everything(&readiness);
    assert!(plan.full_history && plan.fetch, "{plan:?}");
    repository.prepare_offline(plan, None, None).unwrap();
    let readiness = repository.offline_readiness(None).unwrap();
    assert!(!readiness.shallow);
    assert_eq!(
        run(repository.root(), &["rev-list", "--count", "HEAD"]),
        "3"
    );
}

#[test]
fn clones_submodules_that_arent_yet() {
    let dir = tempfile::tempdir().unwrap();
    let library = origin(dir.path());
    let app = dir.path().join("app");
    std::fs::create_dir(&app).unwrap();
    run(&app, &["init", "-q", "-b", "main"]);
    run(
        &app,
        &[
            "submodule",
            "add",
            "-q",
            &format!("file://{}", library.display()),
            "vendor/library",
        ],
    );
    run(&app, &["commit", "-qm", "Add the library"]);
    let repository = clone(dir.path(), &app, &[], "clone");
    let readiness = repository.offline_readiness(None).unwrap();
    assert_eq!(readiness.submodules, [PathBuf::from("vendor/library")]);
    let plan = OfflinePlan::everything(&readiness);
    assert!(plan.submodules);
    repository.prepare_offline(plan, None, None).unwrap();
    assert!(repository.root().join("vendor/library/a.txt").exists());
    let readiness = repository.offline_readiness(None).unwrap();
    assert!(readiness.submodules.is_empty());
    assert!(readiness.ready(), "{readiness:?}");
}

#[test]
fn downloads_the_checked_out_commits_lfs_files() {
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("origin");
    std::fs::create_dir(&origin).unwrap();
    let server = Repository::init(&git(), &origin, Some("main")).unwrap();
    if server.lfs_version().is_none() {
        eprintln!("Git LFS isn't installed; skipping");
        return;
    }
    server.lfs_track("*.psd").unwrap();
    commit(&origin, "cover.psd", "first cover");
    commit(&origin, "cover.psd", "second cover");
    commit(&origin, "back.psd", "back cover");

    // Without Git LFS's filters set up, as a clone made elsewhere.
    let repository = clone(dir.path(), &origin, &[], "clone");
    let readiness = repository.offline_readiness(None).unwrap();
    // Only the checked-out commit's two.
    assert_eq!(readiness.lfs_missing, Some(2), "{readiness:?}");
    assert!(!readiness.ready());
    let plan = OfflinePlan::everything(&readiness);
    assert!(plan.lfs);
    repository.prepare_offline(plan, None, None).unwrap();
    let readiness = repository.offline_readiness(None).unwrap();
    assert_eq!(readiness.lfs_missing, Some(0));
    assert!(readiness.ready(), "{readiness:?}");
}

#[test]
fn a_new_repository_has_nothing_to_download() {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    let readiness = repository.offline_readiness(None).unwrap();
    assert!(readiness.ready());
    assert!(readiness.remotes.is_empty());
    assert!(OfflinePlan::everything(&readiness).is_empty());
}

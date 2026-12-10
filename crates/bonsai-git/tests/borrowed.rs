use std::path::Path;

use bonsai_git::{CloneOptions, Git, Repository};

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

/// A bare "server" with a few commits, and its file:// URL.
fn server(dir: &Path) -> String {
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    run(&work, &["init", "-q", "-b", "main"]);
    for n in 0..3 {
        std::fs::write(work.join(format!("f{n}")), "x".repeat(1000 * (n + 1))).unwrap();
        run(&work, &["add", "."]);
        run(&work, &["commit", "-qm", &format!("Commit {n}")]);
    }
    run(dir, &["clone", "-q", "--bare", "work", "server.git"]);
    format!("file://{}", dir.join("server.git").display())
}

#[test]
fn a_clone_copies_from_another_clone_and_stands_alone() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let url = server(dir);
    let git = Git::locate(None).unwrap();
    let first = dir.join("first");
    Repository::clone_with(&git, &url, &first, CloneOptions::default(), |_| {}, None).unwrap();

    let second = dir.join("second");
    let options = CloneOptions {
        reuse_from: Some(first.clone()),
        ..CloneOptions::default()
    };
    let repository = Repository::clone_with(&git, &url, &second, options, |_| {}, None).unwrap();
    assert_eq!(
        repository.borrowed_objects().unwrap(),
        Vec::<std::path::PathBuf>::new()
    );
    std::fs::remove_dir_all(&first).unwrap();
    assert_eq!(run(&second, &["rev-list", "--count", "HEAD"]), "3");
    run(&second, &["fsck", "--no-dangling", "--no-progress"]);

    // A copy that's gone is skipped.
    let third = dir.join("third");
    let options = CloneOptions {
        reuse_from: Some(dir.join("nowhere")),
        ..CloneOptions::default()
    };
    Repository::clone_with(&git, &url, &third, options, |_| {}, None).unwrap();
    assert_eq!(run(&third, &["rev-list", "--count", "HEAD"]), "3");
}

#[test]
fn a_shared_clone_stops_borrowing() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    server(dir);
    run(dir, &["clone", "-q", "--shared", "server.git", "shared"]);
    let shared = dir.join("shared");
    let git = Git::locate(None).unwrap();
    let repository = Repository::open(&git, &shared).unwrap();
    let borrowed = repository.borrowed_objects().unwrap();
    assert_eq!(borrowed.len(), 1);
    assert_eq!(
        borrowed[0].canonicalize().unwrap(),
        dir.join("server.git/objects").canonicalize().unwrap()
    );

    repository.stop_borrowing_objects().unwrap();
    assert_eq!(
        repository.borrowed_objects().unwrap(),
        Vec::<std::path::PathBuf>::new()
    );
    std::fs::remove_dir_all(dir.join("server.git")).unwrap();
    assert_eq!(run(&shared, &["rev-list", "--count", "HEAD"]), "3");
    run(&shared, &["fsck", "--no-dangling", "--no-progress"]);
}

#[test]
fn an_alternates_file_left_aside_is_put_back_before_copying() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    server(dir);
    run(dir, &["clone", "-q", "--shared", "server.git", "shared"]);
    let shared = dir.join("shared");
    let info = shared.join(".git/objects/info");
    // As if Bonsai quit while Git was checking nothing is missing.
    std::fs::rename(info.join("alternates"), info.join("alternates.bonsai-old")).unwrap();
    let git = Git::locate(None).unwrap();
    let repository = Repository::open(&git, &shared).unwrap();
    // Listing only reads it.
    assert_eq!(repository.borrowed_objects().unwrap().len(), 1);
    assert!(info.join("alternates.bonsai-old").exists());
    // Copying starts by putting it back.
    repository.stop_borrowing_objects().unwrap();
    assert!(!info.join("alternates").exists());
    assert!(!info.join("alternates.bonsai-old").exists());
    std::fs::remove_dir_all(dir.join("server.git")).unwrap();
    run(&shared, &["fsck", "--no-dangling", "--no-progress"]);
}

#[test]
fn a_clone_with_files_on_demand_downloads_rather_than_borrows() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let url = server(dir);
    run(
        dir,
        &[
            "config",
            "-f",
            "server.git/config",
            "uploadpack.allowFilter",
            "true",
        ],
    );
    let git = Git::locate(None).unwrap();
    let first = dir.join("first");
    Repository::clone_with(&git, &url, &first, CloneOptions::default(), |_| {}, None).unwrap();
    let second = dir.join("second");
    let options = CloneOptions {
        files_on_demand: true,
        reuse_from: Some(first.clone()),
        ..CloneOptions::default()
    };
    let repository = Repository::clone_with(&git, &url, &second, options, |_| {}, None).unwrap();
    assert_eq!(
        repository.borrowed_objects().unwrap(),
        Vec::<std::path::PathBuf>::new()
    );
    std::fs::remove_dir_all(&first).unwrap();
    assert_eq!(run(&second, &["rev-list", "--count", "HEAD"]), "3");
}

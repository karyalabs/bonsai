use std::path::Path;

use bonsai_git::{Git, Repository};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str]) -> String {
    git()
        .run(&git().command(args.iter().copied()).cwd(path))
        .unwrap()
        .stdout_lossy()
}

fn run_unchecked(path: &Path, args: &[&str]) {
    git()
        .run_unchecked(&git().command(args.iter().copied()).cwd(path))
        .unwrap();
}

/// A repository where `topic` and `main` change `f.txt` differently, with
/// that conflict resolved once and remembered.
fn remembered(auto_update: bool) -> (tempfile::TempDir, Repository) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    for (key, value) in [
        ("user.name", "Ada"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
        ("rerere.enabled", "true"),
        (
            "rerere.autoUpdate",
            if auto_update { "true" } else { "false" },
        ),
    ] {
        run(root, &["config", key, value]);
    }
    std::fs::write(root.join("f.txt"), "base\n").unwrap();
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "base"]);
    run(root, &["switch", "-qc", "topic"]);
    std::fs::write(root.join("f.txt"), "topic\n").unwrap();
    run(root, &["commit", "-qam", "topic"]);
    run(root, &["switch", "-q", "main"]);
    std::fs::write(root.join("f.txt"), "main\n").unwrap();
    run(root, &["commit", "-qam", "main"]);
    run_unchecked(root, &["merge", "-q", "topic"]);
    std::fs::write(root.join("f.txt"), "wrong\n").unwrap();
    run(root, &["add", "f.txt"]);
    run(root, &["commit", "-qm", "merge"]);
    run(root, &["reset", "-q", "--hard", "HEAD~1"]);
    assert_eq!(repository.remembered_resolution_count().unwrap(), 1);
    run_unchecked(root, &["merge", "-q", "topic"]);
    (dir, repository)
}

#[test]
fn forgets_a_remembered_resolution_and_restores_the_conflict() {
    let (dir, repository) = remembered(false);
    let root = dir.path();
    assert_eq!(
        std::fs::read_to_string(root.join("f.txt")).unwrap(),
        "wrong\n"
    );
    assert!(
        repository
            .is_remembered_resolution(Path::new("f.txt"))
            .unwrap()
    );

    repository.forget_resolution(Path::new("f.txt")).unwrap();
    let text = std::fs::read_to_string(root.join("f.txt")).unwrap();
    assert!(text.contains("<<<<<<<") && text.contains("topic"), "{text}");
    assert!(
        !repository
            .is_remembered_resolution(Path::new("f.txt"))
            .unwrap()
    );
    assert_eq!(repository.remembered_resolution_count().unwrap(), 0);
}

#[test]
fn brings_back_a_conflict_already_staged_during_a_merge() {
    let (dir, repository) = remembered(true);
    let root = dir.path();
    // Staged for you: nothing is conflicted any more.
    assert_eq!(run(root, &["ls-files", "--unmerged"]), "");

    repository.forget_resolution(Path::new("f.txt")).unwrap();
    assert_ne!(run(root, &["ls-files", "--unmerged"]), "");
    let text = std::fs::read_to_string(root.join("f.txt")).unwrap();
    assert!(text.contains("<<<<<<<"), "{text}");
}

#[test]
fn forgets_every_resolution() {
    let (dir, repository) = remembered(false);
    run(dir.path(), &["merge", "--abort"]);
    repository.forget_all_resolutions().unwrap();
    assert_eq!(repository.remembered_resolution_count().unwrap(), 0);
}

#[test]
fn knows_a_remembered_resolution_replayed_into_a_changed_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    for (key, value) in [
        ("user.name", "Ada"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
        ("rerere.enabled", "true"),
    ] {
        run(root, &["config", key, value]);
    }
    let write = |text: &str| std::fs::write(root.join("dir/f.txt"), text).unwrap();
    std::fs::create_dir(root.join("dir")).unwrap();
    write("top\n\n\n\nbase\n");
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "base"]);
    run(root, &["switch", "-qc", "topic"]);
    write("top\n\n\n\ntopic\n");
    run(root, &["commit", "-qam", "topic"]);
    run(root, &["switch", "-q", "main"]);
    write("top\n\n\n\nmain\n");
    run(root, &["commit", "-qam", "main"]);
    run_unchecked(root, &["merge", "-q", "topic"]);
    write("top\n\n\n\nboth\n");
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "merge"]);
    run(root, &["reset", "-q", "--hard", "HEAD~1"]);
    // An unrelated change: the file is no longer the remembered one, but
    // Git still replays the resolution into it.
    write("changed top\n\n\n\nmain\n");
    run(root, &["commit", "-qam", "unrelated"]);
    run_unchecked(root, &["merge", "-q", "topic"]);
    assert_eq!(
        std::fs::read_to_string(root.join("dir/f.txt")).unwrap(),
        "changed top\n\n\n\nboth\n"
    );
    let path = Path::new("dir/f.txt");
    assert!(repository.is_remembered_resolution(path).unwrap());

    // Turned off, Git doesn't replay, so nothing is claimed.
    run(root, &["config", "rerere.enabled", "false"]);
    assert!(!repository.is_remembered_resolution(path).unwrap());
}

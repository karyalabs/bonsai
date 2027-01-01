#![cfg(unix)]
//! Putting a file back never deletes something else that took its place,
//! and names that read as patterns stay names.

use std::{
    fs,
    path::{Path, PathBuf},
};

use bonsai_git::{
    DiffOptions, DiffOutput, DiffTarget, Git, PurgeTarget, Repository, Undo, UndoStep,
};

fn git() -> Git {
    // Submodules in these tests are local folders.
    Git::locate(None)
        .unwrap()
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

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn read(root: &Path, file: &str) -> String {
    fs::read_to_string(root.join(file)).unwrap_or_else(|error| format!("<{error}>"))
}

fn fixture(files: &[&str]) -> (tempfile::TempDir, PathBuf, Repository) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&git(), &root, Some("main")).unwrap();
    for (key, value) in [("user.name", "Ada"), ("user.email", "ada@example.com")] {
        run(&root, &["config", key, value]);
    }
    for file in files {
        write(&root, file, "base\n");
    }
    run(&root, &["add", "-A"]);
    run(&root, &["commit", "-qm", "base", "--allow-empty"]);
    (dir, root, repository)
}

#[test]
fn a_file_where_the_folder_was_stays() {
    let (_d, root, repository) = fixture(&["d/f"]);
    fs::remove_dir_all(root.join("d")).unwrap();
    write(&root, "d", "work\n");
    let paths = [PathBuf::from("d/f")];
    assert!(repository.discard(&paths).is_err());
    assert!(repository.restore_from("HEAD", &paths).is_err());
    assert_eq!(read(&root, "d"), "work\n");
}

#[test]
fn a_folder_where_the_file_was_stays() {
    let (_d, root, repository) = fixture(&["a"]);
    fs::remove_file(root.join("a")).unwrap();
    write(&root, "a/x", "work\n");
    let paths = [PathBuf::from("a")];
    assert!(repository.discard(&paths).is_err());
    assert!(repository.restore_from("HEAD", &paths).is_err());
    assert_eq!(read(&root, "a/x"), "work\n");
    // An empty one holds nothing.
    fs::remove_file(root.join("a/x")).unwrap();
    repository.discard(&paths).unwrap();
    assert_eq!(read(&root, "a"), "base\n");
}

#[test]
fn discards_a_whole_folder() {
    let (_d, root, repository) = fixture(&["sub/a", "sub/b"]);
    write(&root, "sub/a", "edit\n");
    fs::remove_file(root.join("sub/b")).unwrap();
    repository.discard(&["sub".into()]).unwrap();
    assert_eq!(run(&root, &["status", "--short"]), "");
}

/// Both sides of a swap chosen: the untracked one makes room.
#[test]
fn discards_a_file_and_what_took_its_place_together() {
    let (_d, root, repository) = fixture(&["d/f", "a", "other"]);
    fs::remove_dir_all(root.join("d")).unwrap();
    write(&root, "d", "work\n");
    fs::remove_file(root.join("a")).unwrap();
    write(&root, "a/x", "work\n");
    write(&root, "other", "edit\n");
    repository
        .discard_all(
            &["d/f".into(), "a".into(), "other".into()],
            &["d".into(), "a/x".into()],
        )
        .unwrap();
    assert_eq!(run(&root, &["status", "--short"]), "");
    assert_eq!(read(&root, "d/f"), "base\n");
}

#[test]
fn a_snapshot_doesnt_reach_through_a_link() {
    let (d, root, repository) = fixture(&["d/f", "d/g"]);
    fs::remove_file(root.join("d/f")).unwrap();
    write(&root, "d/g", "edit\n");
    let snapshot = repository
        .take_local_snapshot(&["d/f".into(), "d/g".into()], 1_000)
        .unwrap()
        .unwrap();
    fs::remove_dir_all(root.join("d")).unwrap();
    let elsewhere = d.path().join("elsewhere");
    write(&elsewhere, "f", "theirs\n");
    write(&elsewhere, "g", "theirs\n");
    std::os::unix::fs::symlink(&elsewhere, root.join("d")).unwrap();
    repository
        .restore_from_snapshot(&snapshot, &["d/f".into()])
        .unwrap();
    assert!(
        repository
            .restore_from_snapshot(&snapshot, &["d/f".into(), "d/g".into()])
            .is_err()
    );
    assert_eq!(read(&elsewhere, "f"), "theirs\n");
    assert_eq!(read(&elsewhere, "g"), "theirs\n");
    assert!(root.join("d").is_symlink());
}

#[test]
fn undoes_a_discard_where_a_file_had_replaced_a_folder() {
    let (_d, root, repository) = fixture(&["x/in"]);
    fs::remove_dir_all(root.join("x")).unwrap();
    write(&root, "x", "work\n");
    let paths = ["x".into(), "x/in".into()];
    let files = repository.back_up_files(&paths).unwrap();
    repository
        .discard_all(&["x/in".into()], &["x".into()])
        .unwrap();
    // The folder is moved away, as the refusal asks.
    fs::remove_dir_all(root.join("x")).unwrap();
    let redo = repository
        .apply_undo(&Undo {
            name: "Discard".into(),
            steps: vec![UndoStep::RestoreFiles {
                files,
                expect: Vec::new(),
                settled: false,
            }],
        })
        .unwrap();
    assert!(redo.is_some());
    assert_eq!(read(&root, "x"), "work\n");
}

#[test]
fn the_diff_of_a_bracketed_file_shows_only_it() {
    let (_d, root, repository) = fixture(&["[x].txt", "x.txt"]);
    write(&root, "[x].txt", "one\n");
    write(&root, "x.txt", "two\n");
    let diff = |target: &DiffTarget| match repository.diff(target, DiffOptions::default()).unwrap()
    {
        DiffOutput::Patch(patch) => patch,
        other @ DiffOutput::TooLarge { .. } => panic!("{other:?}"),
    };
    let paths = || vec![PathBuf::from("[x].txt")];
    let since = DiffTarget::WorkTreeSince {
        from: bonsai_git::Oid::new(run(&root, &["rev-parse", "HEAD"])),
        paths: paths(),
    };
    for target in [DiffTarget::Unstaged(paths()), since] {
        let patch = diff(&target);
        assert!(patch.contains("+one") && !patch.contains("+two"), "{patch}");
    }
    run(&root, &["add", "-A"]);
    let patch = diff(&DiffTarget::Staged(paths()));
    assert!(patch.contains("+one") && !patch.contains("+two"), "{patch}");
}

#[test]
fn removing_a_bracketed_submodule_leaves_its_neighbour() {
    let (d, root, repository) = fixture(&["a"]);
    let library = d.path().join("library");
    Repository::init(&git(), &library, Some("main")).unwrap();
    write(&library, "s", "base\n");
    run(&library, &["add", "-A"]);
    let who = ["-c", "user.name=Ada", "-c", "user.email=ada@example.com"];
    run(&library, &[&who[..], &["commit", "-qm", "s"]].concat());
    for path in ["lib[1]", "lib1"] {
        repository
            .add_submodule(&library.to_string_lossy(), Path::new(path))
            .unwrap();
    }
    run(&root, &["commit", "-qm", "Libraries"]);
    write(&root, "lib1/s", "edit\n");
    repository.remove_submodule(Path::new("lib[1]")).unwrap();
    assert_eq!(read(&root, "lib1/s"), "edit\n");
    assert!(!root.join("lib[1]").exists());
}

#[test]
fn a_merge_tool_isnt_given_a_pattern() {
    let (_d, _root, repository) = fixture(&["[x].txt"]);
    let refused = repository
        .merge_tool(Path::new("[x].txt"), None)
        .unwrap_err()
        .to_string();
    assert!(refused.contains("[x].txt"), "{refused}");
}

/// The purge turns one commit into another that was there all along.
#[test]
fn a_note_on_an_unchanged_twin_stays() {
    let (d, root, repository) = fixture(&[]);
    let dated = |args: &[&str]| {
        git()
            .run(
                &git()
                    .command(args.iter().copied())
                    .cwd(&root)
                    .env("GIT_AUTHOR_DATE", "1700000000 +0000")
                    .env("GIT_COMMITTER_DATE", "1700000000 +0000"),
            )
            .unwrap();
    };
    write(&root, "a", "a");
    run(&root, &["add", "-A"]);
    dated(&["commit", "-qm", "Work"]);
    run(&root, &["branch", "old"]);
    run(&root, &["notes", "add", "-m", "Note one"]);
    write(&root, "secret", "x");
    run(&root, &["add", "-A"]);
    dated(&["commit", "-q", "--amend", "--no-edit"]);
    run(&root, &["notes", "add", "-m", "Note two"]);
    repository
        .purge(
            &[PurgeTarget::Path("secret".into())],
            &d.path().join("backup"),
            &|_| {},
        )
        .unwrap();
    let notes = run(&root, &["log", "-1", "--format=%N"]);
    assert!(
        notes.contains("Note one") && notes.contains("Note two"),
        "{notes}"
    );
}

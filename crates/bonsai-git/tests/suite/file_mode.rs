#![cfg(unix)]

//! Making files executable, on disk and in the index.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use bonsai_git::{FileModes, Git, Repository, file_is_executable};

fn git_output(root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn git(root: &Path, args: &[&str]) {
    git_output(root, args);
}

/// A repository with one commit, and its folder.
fn repo_with_commit() -> (tempfile::TempDir, PathBuf, Repository) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("app");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    std::fs::write(root.join("README.md"), "hi\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Start"]);
    (dir, root, repository)
}

fn index_mode(repo: &Repository, path: &str) -> String {
    git_output(repo.root(), &["ls-files", "-s", "--", path])
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn makes_a_file_executable_on_disk_and_when_asked_in_the_index() {
    let (_dir, root, repo) = repo_with_commit();
    let root = root.as_path();
    std::fs::write(root.join("run.sh"), "echo hi\n").unwrap();
    git(root, &["add", "run.sh"]);
    git(root, &["commit", "-qm", "script"]);
    let paths = [PathBuf::from("run.sh")];

    repo.set_executable(&paths, true, false).unwrap();
    assert_eq!(file_is_executable(&root.join("run.sh")), Some(true));
    assert_eq!(index_mode(&repo, "run.sh"), "100644");
    let diff = git_output(root, &["diff"]);
    assert!(diff.contains("new mode 100755"), "{diff}");
    let snapshot = repo.snapshot().unwrap();
    assert_eq!(
        snapshot.changes[0].modes,
        Some(FileModes {
            index: FileModes::REGULAR,
            work_tree: FileModes::EXECUTABLE,
        })
    );

    repo.set_executable(&paths, true, true).unwrap();
    assert_eq!(index_mode(&repo, "run.sh"), "100755");
    assert_eq!(git_output(root, &["diff"]), "");

    repo.set_executable(&paths, false, true).unwrap();
    assert_eq!(file_is_executable(&root.join("run.sh")), Some(false));
    assert_eq!(index_mode(&repo, "run.sh"), "100644");
    let mode = std::fs::metadata(root.join("run.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o111, 0);
}

#[test]
fn updates_the_index_when_git_ignores_modes_on_disk() {
    let (_dir, root, repo) = repo_with_commit();
    let root = root.as_path();
    std::fs::write(root.join("tool"), "#!/bin/sh\n").unwrap();
    git(root, &["add", "tool"]);
    git(root, &["commit", "-qm", "tool"]);
    git(root, &["config", "core.fileMode", "false"]);
    repo.set_executable(&[PathBuf::from("tool")], true, false)
        .unwrap();
    assert_eq!(index_mode(&repo, "tool"), "100755");
}

#[test]
fn refuses_folders_and_links() {
    let (_dir, root, repo) = repo_with_commit();
    let root = root.as_path();
    std::fs::create_dir(root.join("folder")).unwrap();
    std::os::unix::fs::symlink("folder", root.join("link")).unwrap();
    assert!(
        repo.set_executable(
            &[PathBuf::from("folder"), PathBuf::from("link")],
            true,
            false
        )
        .is_err()
    );
    assert_eq!(file_is_executable(&root.join("link")), None);
    assert_eq!(file_is_executable(&root.join("folder")), None);
}

#[test]
fn leaves_untracked_files_out_of_the_index() {
    let (_dir, root, repo) = repo_with_commit();
    let root = root.as_path();
    std::fs::write(root.join("new.sh"), "echo\n").unwrap();
    repo.set_executable(&[PathBuf::from("new.sh")], true, true)
        .unwrap();
    assert_eq!(file_is_executable(&root.join("new.sh")), Some(true));
    assert_eq!(index_mode(&repo, "new.sh"), "");
}

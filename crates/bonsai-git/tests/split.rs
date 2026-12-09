use std::path::Path;

use bonsai_git::{Error, Git, Repository};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

#[test]
fn moves_a_folders_history_into_a_new_repository() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("trunk")).unwrap();
    write(&root, "README", "app");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Start"]);
    write(&root, "lib/a.rs", "a");
    write(&root, "lib/deep/b.rs", "b");
    write(&root, "app.rs", "main");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Add lib"]);
    write(&root, "app.rs", "main 2");
    git(&root, &["commit", "-qam", "Change app only"]);
    git(&root, &["switch", "-qc", "side"]);
    write(&root, "lib/a.rs", "a 2");
    git(&root, &["commit", "-qam", "Change a on side"]);
    git(&root, &["switch", "-q", "trunk"]);
    git(&root, &["rm", "-q", "lib/deep/b.rs"]);
    git(&root, &["commit", "-qm", "Remove b"]);
    git(&root, &["merge", "-q", "--no-edit", "side"]);
    let before = git(&root, &["for-each-ref"]);

    let destination = dir.path().join("lib-only");
    let report = repository
        .split_folder(Path::new("lib"), &destination)
        .unwrap();

    assert_eq!(report.branch, "trunk");
    assert_eq!(report.commits, 4, "{report:?}");
    assert_eq!(
        git(&destination, &["log", "--format=%s", "--first-parent"]),
        "Merge branch 'side' into trunk\nRemove b\nAdd lib\n"
    );
    assert_eq!(
        git(&destination, &["log", "-1", "--format=%s", "HEAD^2"]),
        "Change a on side\n"
    );
    assert_eq!(git(&destination, &["ls-files"]), "a.rs\n");
    assert_eq!(
        std::fs::read_to_string(destination.join("a.rs")).unwrap(),
        "a 2"
    );
    assert_eq!(git(&destination, &["status", "--porcelain"]), "");
    assert!(!destination.join(".git/objects/info/alternates").exists());
    git(&destination, &["fsck", "--no-dangling"]);
    // The original repository is untouched.
    assert_eq!(git(&root, &["for-each-ref"]), before);
}

#[test]
fn refuses_what_it_cannot_split() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    write(&root, "a.txt", "a");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "One"]);
    let destination = dir.path().join("out");
    let refused = |folder: &str, destination: &Path| {
        matches!(
            repository.split_folder(Path::new(folder), destination),
            Err(Error::Refused(_))
        )
    };
    assert!(refused("missing", &destination));
    assert!(!destination.exists(), "nothing is left behind");
    assert!(refused("../elsewhere", &destination));
    std::fs::create_dir(&destination).unwrap();
    std::fs::write(destination.join("keep.txt"), "x").unwrap();
    write(&root, "lib/a.rs", "a");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Two"]);
    assert!(refused("lib", &destination), "a folder with files in it");
    git(&root, &["switch", "-q", "--detach"]);
    assert!(refused("lib", &dir.path().join("fresh")));
}

fn repo(dir: &Path) -> (std::path::PathBuf, Repository) {
    let root = dir.join("repo");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    write(&root, "README", "app");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Start"]);
    (root, repository)
}

#[test]
fn a_merge_that_dropped_the_folder_keeps_it_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let (root, repository) = repo(dir.path());
    git(&root, &["switch", "-qc", "side"]);
    write(&root, "lib/f1", "1");
    write(&root, "lib/f2", "2");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Add f1 and f2"]);
    git(&root, &["switch", "-q", "main"]);
    git(&root, &["merge", "-q", "-s", "ours", "--no-edit", "side"]);
    write(&root, "lib/f0", "0");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Add f0"]);

    let destination = dir.path().join("lib");
    repository
        .split_folder(Path::new("lib"), &destination)
        .unwrap();
    assert_eq!(git(&destination, &["ls-files"]), "f0\n");
}

#[test]
fn leaves_out_empty_commits_and_merges_that_bring_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (root, repository) = repo(dir.path());
    git(
        &root,
        &["commit", "-q", "--allow-empty", "-m", "Trigger CI"],
    );
    write(&root, "lib/a", "a");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Add a"]);
    git(&root, &["switch", "-qc", "docs"]);
    write(&root, "docs.md", "docs");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Docs only"]);
    git(&root, &["switch", "-q", "main"]);
    write(&root, "lib/a", "a 2");
    git(&root, &["commit", "-qam", "Change a"]);
    git(&root, &["merge", "-q", "--no-ff", "--no-edit", "docs"]);

    let destination = dir.path().join("lib");
    let report = repository
        .split_folder(Path::new("lib"), &destination)
        .unwrap();
    assert_eq!(
        git(&destination, &["log", "--format=%s"]),
        "Change a\nAdd a\n"
    );
    assert_eq!(report.commits, 2);
}

#[test]
fn refuses_submodules_and_a_destination_inside() {
    let dir = tempfile::tempdir().unwrap();
    let (root, repository) = repo(dir.path());
    write(&root, "lib/a", "a");
    let head = git(&root, &["rev-parse", "HEAD"]);
    git(
        &root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{},lib/sub", head.trim()),
        ],
    );
    git(&root, &["add", "lib/a"]);
    git(&root, &["commit", "-qm", "Add a submodule"]);
    assert!(matches!(
        repository.split_folder(Path::new("lib"), &dir.path().join("out")),
        Err(Error::Refused(_))
    ));
    git(&root, &["rm", "-q", "--cached", "lib/sub"]);
    git(&root, &["commit", "-qm", "Drop it"]);
    assert!(matches!(
        repository.split_folder(Path::new("lib"), &root.join("nested")),
        Err(Error::Refused(_))
    ));
    repository
        .split_folder(Path::new("lib"), &dir.path().join("out"))
        .unwrap();
}

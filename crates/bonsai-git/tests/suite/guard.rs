//! The commit guard: secrets and very large files about to be committed.

use std::path::{Path, PathBuf};

use bonsai_git::{CommitWarning, Git, LARGE_FILE, Repository, added_lines};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn config(path: &Path, key: &str, value: &str) {
    git()
        .run(&git().command(["config", key, value]).cwd(path))
        .unwrap();
}

#[test]
fn reads_added_lines_per_file() {
    let patch = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-old\n+new\n+++ not a header\ndiff --git a/b b/b\nnew file mode 100644\n--- /dev/null\n+++ b/b\n@@ -0,0 +1 @@\n+b\n";
    assert_eq!(
        added_lines(patch),
        [
            ("a.txt".to_owned(), "new\n++ not a header\n".to_owned()),
            ("b".to_owned(), "b\n".to_owned()),
        ]
    );
}

#[test]
fn warns_about_secrets_and_large_files_about_to_be_committed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    config(root, "user.name", "Bonsai");
    config(root, "user.email", "bonsai@example.com");
    config(root, "commit.gpgsign", "false");
    std::fs::write(root.join("app.py"), "print('hi')\n").unwrap();
    repository.stage_all().unwrap();
    repository.commit("First", false).unwrap();
    assert_eq!(repository.commit_warnings(false).unwrap(), []);

    // A tracked file gains a key; nothing is staged yet.
    let key = format!("AKIA{}", "ABCDEFGHIJKLMNOP");
    std::fs::write(root.join("app.py"), format!("print('hi')\nKEY = '{key}'\n")).unwrap();
    assert_eq!(repository.commit_warnings(false).unwrap(), []);
    assert_eq!(
        repository.commit_warnings(true).unwrap(),
        [CommitWarning::Credential {
            path: "app.py".to_owned(),
            kind: "AWS access key",
        }]
    );

    std::fs::write(root.join(".env"), format!("AWS_KEY={key}\n")).unwrap();
    let big = root.join("data.bin");
    std::fs::File::create(&big)
        .unwrap()
        .set_len(LARGE_FILE)
        .unwrap();
    repository
        .stage(&[PathBuf::from(".env"), PathBuf::from("data.bin")])
        .unwrap();
    let warnings = repository.commit_warnings(false).unwrap();
    assert_eq!(
        warnings,
        [
            CommitWarning::SensitiveFile {
                path: ".env".to_owned()
            },
            CommitWarning::LargeFile {
                path: "data.bin".to_owned(),
                bytes: LARGE_FILE
            },
        ]
    );
    assert_eq!(warnings[1].path(), "data.bin");
}

#[test]
fn reads_names_git_quotes_or_ends_with_a_tab() {
    let patch = "diff --git a/sp ace b/sp ace\n--- a/sp ace\t\n+++ b/sp ace\t\n@@ -1 +1 @@\n-old\n+new\ndiff --git \"a/qu\\\"ote\" \"b/qu\\\"ote\"\n--- \"a/qu\\\"ote\"\n+++ \"b/qu\\\"ote\"\n@@ -1 +1 @@\n+q\n";
    assert_eq!(
        added_lines(patch),
        [
            ("sp ace".to_owned(), "new\n".to_owned()),
            ("qu\"ote".to_owned(), "q\n".to_owned()),
        ]
    );
}

#[test]
fn checks_this_repository_s_paths_whatever_diff_submodule_says() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    let sub = root.join("sub");
    let sub_repository = Repository::init(&git(), &sub, Some("main")).unwrap();
    for path in [root, sub.as_path()] {
        config(path, "user.name", "Bonsai");
        config(path, "user.email", "bonsai@example.com");
        config(path, "commit.gpgsign", "false");
    }
    std::fs::write(sub.join("in.txt"), "1\n").unwrap();
    sub_repository.stage_all().unwrap();
    sub_repository.commit("s1", false).unwrap();
    std::fs::write(root.join("app.py"), "print('hi')\n").unwrap();
    repository.stage_all().unwrap();
    repository.commit("First", false).unwrap();

    // The submodule moves to a commit with a key in it, and a file whose
    // name has a space gains one.
    let key = format!("AKIA{}", "ABCDEFGHIJKLMNOP");
    std::fs::write(sub.join("in.txt"), format!("{key}\n")).unwrap();
    sub_repository.stage_all().unwrap();
    sub_repository.commit("s2", false).unwrap();
    std::fs::write(root.join("my app.py"), format!("KEY = '{key}'\n")).unwrap();
    config(root, "diff.submodule", "diff");
    repository.stage_all().unwrap();
    assert_eq!(
        repository.commit_warnings(false).unwrap(),
        [CommitWarning::Credential {
            path: "my app.py".to_owned(),
            kind: "AWS access key",
        }]
    );
}

#[test]
fn warns_about_conflict_markers_left_in_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    config(root, "user.name", "Bonsai");
    config(root, "user.email", "bonsai@example.com");
    config(root, "commit.gpgsign", "false");
    std::fs::write(root.join("app.py"), "print('hi')\n").unwrap();
    repository.stage_all().unwrap();
    repository.commit("First", false).unwrap();

    std::fs::write(
        root.join("app.py"),
        "print('hi')\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> topic\n",
    )
    .unwrap();
    let markers = CommitWarning::ConflictMarkers {
        path: "app.py".to_owned(),
        line: 2,
        count: 3,
    };
    assert_eq!(repository.commit_warnings(false).unwrap(), []);
    assert_eq!(
        repository.commit_warnings(true).unwrap(),
        std::slice::from_ref(&markers)
    );
    repository.stage(&[PathBuf::from("app.py")]).unwrap();
    assert_eq!(repository.commit_warnings(false).unwrap(), [markers]);
}

#[test]
fn finds_markers_while_a_merge_is_in_progress_and_before_the_first_commit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    config(root, "user.name", "Bonsai");
    config(root, "user.email", "bonsai@example.com");
    config(root, "commit.gpgsign", "false");
    // No commit yet: committing every tracked change still gets checked.
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    repository.stage_all().unwrap();
    std::fs::write(
        root.join("a.txt"),
        "<<<<<<< HEAD\none\n=======\ntwo\n>>>>>>> x\n",
    )
    .unwrap();
    assert_eq!(repository.commit_warnings(true).unwrap().len(), 1);
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    repository.commit("First", false).unwrap();

    let run = |args: &[&str]| {
        let output = git().run_unchecked(&git().command(args).cwd(root)).unwrap();
        output.status.success()
    };
    assert!(run(&["checkout", "-q", "-b", "topic"]));
    std::fs::write(root.join("a.txt"), "topic\n").unwrap();
    assert!(run(&["commit", "-qam", "Topic"]));
    assert!(run(&["checkout", "-q", "main"]));
    std::fs::write(root.join("a.txt"), "main\n").unwrap();
    assert!(run(&["commit", "-qam", "Main"]));
    assert!(!run(&["merge", "-q", "topic"]), "conflicts");
    // Resolved by staging the file with its markers still in.
    repository.stage(&[PathBuf::from("a.txt")]).unwrap();
    let warnings = repository.commit_warnings(false).unwrap();
    assert!(
        matches!(&warnings[..], [CommitWarning::ConflictMarkers { path, line: 1, count: 3 }] if path == "a.txt"),
        "{warnings:?}"
    );
}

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

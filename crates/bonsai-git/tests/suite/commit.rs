use std::path::Path;

use bonsai_git::{Error, Git, Repository, Signing};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn config(path: &Path, key: &str, value: &str) {
    git()
        .run(&git().command(["config", key, value]).cwd(path))
        .unwrap();
}

fn repository() -> (tempfile::TempDir, Repository) {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    config(dir.path(), "user.name", "Bonsai");
    config(dir.path(), "user.email", "bonsai@example.com");
    config(dir.path(), "commit.gpgsign", "false");
    config(dir.path(), "gpg.format", "openpgp");
    (dir, repository)
}

#[test]
fn commits_amends_and_lists_recent_messages() {
    let (dir, repository) = repository();
    assert_eq!(repository.last_commit_message().unwrap(), None);
    std::fs::write(dir.path().join("a.txt"), "a").unwrap();
    repository.stage_all().unwrap();
    let first = repository
        .commit(
            "Add a\n\nThe first file.\n# Kept, as the user wrote it\n\n\n",
            false,
        )
        .unwrap();
    assert_eq!(
        repository.last_commit_message().unwrap().as_deref(),
        Some("Add a\n\nThe first file.\n# Kept, as the user wrote it")
    );

    std::fs::write(dir.path().join("b.txt"), "b").unwrap();
    repository.stage_all().unwrap();
    repository.commit("Add b", false).unwrap();
    let amended = repository.commit("Add b, better", true).unwrap();
    assert_ne!(amended, first);
    assert_eq!(
        repository.recent_messages(5).unwrap(),
        [
            "Add b, better",
            "Add a\n\nThe first file.\n# Kept, as the user wrote it"
        ]
    );
    assert_eq!(repository.snapshot().unwrap().changes.len(), 0);
}

#[test]
fn an_empty_index_or_failing_hook_is_an_error_with_its_output() {
    let (dir, repository) = repository();
    let error = repository.commit("Nothing", false).unwrap_err();
    assert!(matches!(error, Error::Failed { .. }), "{error}");

    std::fs::write(dir.path().join("a.txt"), "a").unwrap();
    repository.stage_all().unwrap();
    let hook = dir.path().join(".git/hooks/pre-commit");
    std::fs::write(&hook, "#!/bin/sh\necho 'lint failed: a.txt' >&2\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    // Another test's process can briefly hold the new hook open for
    // writing as it forks, so exec fails with "Text file busy" for a
    // moment.
    let mut error = repository.commit("Blocked", false).unwrap_err();
    for _ in 0..20 {
        if !error.to_string().contains("Text file busy") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        error = repository.commit("Blocked", false).unwrap_err();
    }
    assert!(error.to_string().contains("lint failed: a.txt"), "{error}");
    assert!(repository.head_is_unborn().unwrap());
}

#[test]
fn reports_signing_configuration() {
    let (dir, repository) = repository();
    assert_eq!(repository.commit_signing().unwrap(), None);
    config(dir.path(), "commit.gpgsign", "true");
    assert_eq!(repository.commit_signing().unwrap(), Some(Signing::OpenPgp));
    config(dir.path(), "gpg.format", "ssh");
    assert_eq!(repository.commit_signing().unwrap(), Some(Signing::Ssh));
}

#[test]
fn lists_recent_authors_other_than_me() {
    let (dir, repository) = repository();
    let commit_as = |name: &str, email: &str, file: &str| {
        std::fs::write(dir.path().join(file), file).unwrap();
        repository.stage_all().unwrap();
        git()
            .run(
                &git()
                    .command([
                        "commit",
                        "-q",
                        "-m",
                        file,
                        &format!("--author={name} <{email}>"),
                    ])
                    .cwd(dir.path()),
            )
            .unwrap();
    };
    commit_as("Grace Hopper", "grace@example.com", "a");
    commit_as("Bonsai", "bonsai@example.com", "b");
    commit_as("Ada Lovelace", "ada@example.com", "c");
    commit_as("Ada Lovelace", "ADA@example.com", "d");
    commit_as(
        "dependabot[bot]",
        "49699333+dependabot[bot]@users.noreply.github.com",
        "e",
    );
    assert_eq!(
        repository.recent_authors(5).unwrap(),
        [
            ("Ada Lovelace".to_owned(), "ADA@example.com".to_owned()),
            ("Grace Hopper".to_owned(), "grace@example.com".to_owned()),
        ]
    );
}

#[test]
fn reads_the_commit_template() {
    let (dir, repository) = repository();
    assert_eq!(repository.commit_template().unwrap(), None);
    std::fs::write(dir.path().join(".gitmessage"), "Area: \n\n# Why?\n\n").unwrap();
    config(dir.path(), "commit.template", ".gitmessage");
    assert_eq!(
        repository.commit_template().unwrap().as_deref(),
        Some("Area: \n\n# Why?")
    );
    config(dir.path(), "commit.template", "missing.txt");
    assert_eq!(repository.commit_template().unwrap(), None);
}

#[test]
fn signs_off_and_skips_hooks_when_asked() {
    use bonsai_git::CommitOptions;
    let (dir, repository) = repository();
    std::fs::write(dir.path().join("a.txt"), "a").unwrap();
    repository.stage_all().unwrap();

    // A pre-commit hook that always refuses.
    let hooks = dir.path().join(".git/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let hook = hooks.join("pre-commit");
    std::fs::write(&hook, "#!/bin/sh\necho no >&2\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert!(repository.commit("Add a", false).is_err());

    assert!(!repository.sign_off());
    repository.set_sign_off(true).unwrap();
    assert!(repository.sign_off());
    repository
        .commit_with_options(
            "Add a",
            CommitOptions {
                sign_off: true,
                skip_hooks: true,
                ..CommitOptions::default()
            },
        )
        .unwrap();
    assert_eq!(
        repository.commit_message("HEAD").unwrap(),
        "Add a\n\nSigned-off-by: Bonsai <bonsai@example.com>"
    );
}

#[test]
fn a_sign_off_goes_last_even_after_a_line_starting_with_a_hash() {
    let (dir, repository) = repository();
    std::fs::write(dir.path().join("a.txt"), "a").unwrap();
    repository.stage_all().unwrap();
    repository
        .commit_with_options(
            "Fix\n\nBody.\n# Fixes #42",
            bonsai_git::CommitOptions {
                sign_off: true,
                ..bonsai_git::CommitOptions::default()
            },
        )
        .unwrap();
    assert_eq!(
        repository.last_commit_message().unwrap().as_deref(),
        Some("Fix\n\nBody.\n# Fixes #42\n\nSigned-off-by: Bonsai <bonsai@example.com>")
    );
}

#[test]
fn reads_the_comment_prefix() {
    let (dir, repository) = repository();
    assert_eq!(repository.comment_prefix(), "#");
    config(dir.path(), "core.commentChar", "auto");
    assert_eq!(repository.comment_prefix(), "#");
    config(dir.path(), "core.commentChar", ";");
    assert_eq!(repository.comment_prefix(), ";");
}

#[test]
fn commits_with_no_changes_when_asked() {
    let (dir, repository) = repository();
    std::fs::write(dir.path().join("a.txt"), "a").unwrap();
    repository.stage_all().unwrap();
    repository.commit("Add a", false).unwrap();
    assert!(repository.commit("Nothing", false).is_err());
    let oid = repository
        .commit_with_options(
            "Run CI again",
            bonsai_git::CommitOptions {
                allow_empty: true,
                ..bonsai_git::CommitOptions::default()
            },
        )
        .unwrap();
    assert_eq!(
        repository.commit_message(oid.as_str()).unwrap(),
        "Run CI again"
    );
}

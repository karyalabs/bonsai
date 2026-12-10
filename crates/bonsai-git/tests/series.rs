//! Patch series for mailing lists: versions, cover letters, base and the
//! changes since the last version.

use bonsai_git::{CoverLetter, Git, Repository, SeriesOptions};

fn git(root: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@x.io"])
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn commit(root: &std::path::Path, line: &str, message: &str) -> String {
    let file = root.join("notes.txt");
    let mut text = std::fs::read_to_string(&file).unwrap_or_default();
    text.push_str(line);
    text.push('\n');
    std::fs::write(&file, text).unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", message]);
    git(root, &["rev-parse", "HEAD"])
}

#[test]
fn saves_versions_with_a_cover_letter_and_the_changes_since() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("series");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    let base = commit(&root, "start", "Start");
    git(&root, &["checkout", "-qb", "topic"]);
    let first = commit(&root, "one", "Add one");
    let second = commit(&root, "two", "Add two");

    let plan = repository
        .plan_series(&[&second, &first], Some("topic"))
        .unwrap();
    assert_eq!(plan.range, Some((base.clone(), second.clone())));
    assert_eq!(plan.saved, Vec::new());
    let options = SeriesOptions {
        version: 1,
        prefix: "PATCH".into(),
        cover: Some(CoverLetter {
            subject: "Count to two".into(),
            body: "Adds one, then two.".into(),
        }),
        base: true,
        since_previous: false,
        to: vec!["list@x.io".into()],
        cc: Vec::new(),
    };
    let files = repository
        .save_series(&[&second, &first], &dir.path().join("v1"), &options, &plan)
        .unwrap();
    assert_eq!(files.len(), 3);
    let letter = std::fs::read_to_string(&files[0]).unwrap();
    assert!(
        letter.contains("Subject: [PATCH 0/2] Count to two"),
        "{letter}"
    );
    assert!(letter.contains("Adds one, then two."));
    assert!(letter.contains("To: list@x.io"));
    assert!(letter.contains(&format!("base-commit: {base}")));
    assert!(
        std::fs::read_to_string(&files[1])
            .unwrap()
            .contains("[PATCH 1/2] Add one")
    );

    // Version 2 after rewording the second commit.
    git(&root, &["commit", "--amend", "-qm", "Add two, properly"]);
    let second = git(&root, &["rev-parse", "HEAD"]);
    let plan = repository
        .plan_series(&[&second, &first], Some("topic"))
        .unwrap();
    let previous = plan.previous(2).cloned().unwrap();
    assert_eq!(previous.version, 1);
    assert_eq!(previous.base, base);
    let options = SeriesOptions {
        version: 2,
        prefix: "RFC PATCH".into(),
        since_previous: true,
        ..options
    };
    let files = repository
        .save_series(&[&second, &first], &dir.path().join("v2"), &options, &plan)
        .unwrap();
    let letter = std::fs::read_to_string(&files[0]).unwrap();
    assert!(
        letter.contains("Subject: [RFC PATCH v2 0/2] Count to two"),
        "{letter}"
    );
    assert!(letter.contains("Range-diff against v1:"), "{letter}");
    assert!(letter.contains("Add two, properly"));
    assert_eq!(
        repository
            .plan_series(&[&second], Some("topic"))
            .unwrap()
            .next_version(),
        3
    );

    // The changes since need a cover letter for more than one patch.
    let error = repository
        .save_series(
            &[&second, &first],
            &dir.path().join("v3"),
            &SeriesOptions {
                version: 3,
                cover: None,
                ..options
            },
            &plan,
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("cover letter"), "{error}");
}

#[test]
fn commits_not_in_a_row_have_no_base() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("gaps");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    let root_commit = commit(&root, "start", "Start");
    let a = commit(&root, "a", "A");
    commit(&root, "b", "B");
    let c = commit(&root, "c", "C");
    let plan = repository.plan_series(&[&c, &a], None).unwrap();
    assert_eq!(plan.range, None, "B is left out");
    let plan = repository.plan_series(&[&root_commit], None).unwrap();
    assert_eq!(plan.range, None, "the first commit has no parent");
    let files = repository
        .save_series(
            &[&c, &a],
            &dir.path().join("out"),
            &SeriesOptions {
                version: 1,
                prefix: "PATCH".into(),
                base: true,
                ..SeriesOptions::default()
            },
            &repository.plan_series(&[&c, &a], None).unwrap(),
        )
        .unwrap();
    assert_eq!(files.len(), 2);
    assert!(
        std::fs::read_to_string(&files[0])
            .unwrap()
            .contains("[PATCH 1/2] A")
    );
}

#[test]
fn keeps_versions_with_the_branch() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("pins");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    commit(&root, "start", "Start");
    git(&root, &["checkout", "-qb", "team/topic"]);
    let one = commit(&root, "one", "One");
    let options = SeriesOptions {
        version: 1,
        prefix: "PATCH".into(),
        ..SeriesOptions::default()
    };
    let plan = repository.plan_series(&[&one], Some("team/topic")).unwrap();
    repository
        .save_series(&[&one], &dir.path().join("v1"), &options, &plan)
        .unwrap();
    assert_eq!(
        git(
            &root,
            &["for-each-ref", "--format=%(refname)", "refs/bonsai/series/"]
        ),
        "refs/bonsai/series/team%2Ftopic/v1\nrefs/bonsai/series/team%2Ftopic/v1-base"
    );
    // Commits not on the branch get no versions from it.
    git(&root, &["checkout", "-q", "main"]);
    let other = commit(&root, "other", "Other");
    assert_eq!(
        repository
            .plan_series(&[&other], Some("team/topic"))
            .unwrap()
            .branch,
        None
    );

    repository.rename_branch("team/topic", "topic").unwrap();
    assert_eq!(
        repository
            .plan_series(&[&one], Some("topic"))
            .unwrap()
            .next_version(),
        2
    );
    repository.delete_branch("topic", true).unwrap();
    assert_eq!(git(&root, &["for-each-ref", "refs/bonsai/series/"]), "");
}

#[test]
fn compares_with_an_older_version_and_ignores_format_settings() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("gap");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    commit(&root, "start", "Start");
    git(&root, &["checkout", "-qb", "topic"]);
    let one = commit(&root, "one", "One");
    let plan = repository.plan_series(&[&one], Some("topic")).unwrap();
    let options = SeriesOptions {
        version: 1,
        prefix: "PATCH".into(),
        ..SeriesOptions::default()
    };
    repository
        .save_series(&[&one], &dir.path().join("v1"), &options, &plan)
        .unwrap();
    for (key, value) in [
        ("format.to", "hidden@x.io"),
        ("format.numbered", "true"),
        ("format.headers", "Reply-To: hidden@x.io"),
        ("diff.noprefix", "true"),
    ] {
        git(&root, &["config", key, value]);
    }
    git(&root, &["commit", "--amend", "-qm", "One, again"]);
    let one = git(&root, &["rev-parse", "HEAD"]);
    let plan = repository.plan_series(&[&one], Some("topic")).unwrap();
    // v3 straight after v1: compared with v1, and labelled so.
    let files = repository
        .save_series(
            &[&one],
            &dir.path().join("v3"),
            &SeriesOptions {
                version: 3,
                since_previous: true,
                ..options
            },
            &plan,
        )
        .unwrap();
    let patch = std::fs::read_to_string(&files[0]).unwrap();
    assert!(patch.contains("Subject: [PATCH v3] One, again"), "{patch}");
    assert!(patch.contains("Range-diff against v1:"), "{patch}");
    assert!(!patch.contains("hidden@x.io"), "{patch}");
    assert!(patch.contains("--- a/notes.txt"), "{patch}");
}

#[test]
fn a_rename_takes_the_place_of_stale_versions() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("stale");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    let start = commit(&root, "start", "Start");
    git(&root, &["checkout", "-qb", "topic"]);
    let one = commit(&root, "one", "One");
    // Left behind by a branch called `old`, deleted outside Bonsai.
    git(&root, &["update-ref", "refs/bonsai/series/old/v4", &start]);
    git(
        &root,
        &["update-ref", "refs/bonsai/series/old/v4-base", &start],
    );
    let plan = repository.plan_series(&[&one], Some("topic")).unwrap();
    repository
        .save_series(
            &[&one],
            &dir.path().join("v1"),
            &SeriesOptions {
                version: 1,
                prefix: "PATCH".into(),
                ..SeriesOptions::default()
            },
            &plan,
        )
        .unwrap();
    repository.rename_branch("topic", "old").unwrap();
    let plan = repository.plan_series(&[&one], Some("old")).unwrap();
    assert_eq!(plan.next_version(), 2, "the stale v4 gave way");
}

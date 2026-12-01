use std::path::{Path, PathBuf};

use bonsai_git::{Git, Repository, civil_from_days};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str], date: &str) {
    git()
        .run(
            &git()
                .command(args.iter().copied())
                .cwd(path)
                .env("GIT_AUTHOR_DATE", date)
                .env("GIT_COMMITTER_DATE", date)
                .env("TZ", "UTC"),
        )
        .unwrap();
}

#[test]
fn reads_who_committed_when_and_what_changed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    let empty = repository.insights().unwrap();
    assert!(empty.commits.is_empty(), "no commits yet");
    assert!(empty.today > 20_000, "today is read");

    run(root, &["config", "user.name", "Ada Lovelace"], "");
    run(root, &["config", "user.email", "ada@example.com"], "");
    run(root, &["config", "commit.gpgsign", "false"], "");
    std::fs::write(root.join("a.txt"), "1").unwrap();
    run(root, &["add", "."], "");
    run(root, &["commit", "-qm", "One"], "2026-11-02T09:15:00+00:00");
    std::fs::write(root.join("a.txt"), "2").unwrap();
    std::fs::write(root.join("b.txt"), "b").unwrap();
    run(root, &["add", "."], "");
    run(
        root,
        &[
            "-c",
            "user.name=Grace Hopper",
            "-c",
            "user.email=grace@example.com",
            "commit",
            "-qm",
            "Two",
        ],
        "2026-11-03T22:40:00+00:00",
    );

    let insights = repository.insights().unwrap();
    assert_eq!(insights.commits.len(), 2);
    assert_eq!(insights.authors.len(), 2);
    let newest = insights.commits[0];
    assert_eq!(
        insights.authors[newest.author as usize].name,
        "Grace Hopper"
    );
    assert_eq!(insights.churn.len(), 2);
    assert_eq!(insights.churn[0].paths.len(), 2);
    assert!(!insights.churn_truncated);
    assert!(insights.paths.contains(&PathBuf::from("b.txt")));
    // Dates are on this machine's calendar; in UTC they are the dates written.
    if std::env::var("TZ").as_deref() == Ok("UTC") {
        assert_eq!(civil_from_days(newest.day), (2026, 11, 3));
        assert_eq!(newest.hour, 22);
        assert_eq!(newest.weekday, 1);
    }
}

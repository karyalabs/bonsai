//! Branch versions: comparing a branch with itself before a rebase.

use std::path::Path;

use bonsai_git::{Git, Repository, VersionChange};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(root: &Path, args: &[&str]) -> String {
    git()
        .run(&git().command(args.iter().copied()).cwd(root))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned()
}

fn commit(root: &Path, file: &str, text: &str, message: &str) {
    std::fs::write(root.join(file), text).unwrap();
    run(root, &["add", "--all"]);
    run(root, &["commit", "-q", "-m", message]);
}

#[test]
fn compares_a_branch_with_its_version_before_a_rebase() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    run(root, &["config", "user.name", "Bonsai"]);
    run(root, &["config", "user.email", "bonsai@example.com"]);
    run(root, &["config", "commit.gpgsign", "false"]);
    commit(root, "base", "1\n", "Base");
    run(root, &["switch", "-q", "-c", "feature"]);
    let lines: String = (1..=20).map(|n| n.to_string() + "\n").collect();
    commit(root, "a", &lines, "Add a");
    commit(root, "b", "b\n", "Add b");
    commit(root, "c", "c\n", "Add c");
    run(root, &["switch", "-q", "main"]);
    commit(root, "base", "2\n", "Move main on");
    run(root, &["switch", "-q", "feature"]);
    let before = run(root, &["rev-parse", "HEAD"]);

    // Rebase onto main, then change "Add a" and drop "Add c".
    run(root, &["rebase", "-q", "main"]);
    let b = run(root, &["rev-parse", "HEAD~1"]);
    run(root, &["reset", "-q", "--hard", "HEAD~2"]);
    std::fs::write(root.join("a"), lines.replace("\n5\n", "\nfive\n")).unwrap();
    run(root, &["commit", "-q", "-a", "--amend", "--no-edit"]);
    run(root, &["cherry-pick", &b]);
    commit(root, "d", "d\n", "Add d");

    let versions = repository.branch_versions("feature", None).unwrap();
    assert!(
        versions.iter().any(|v| v.oid.as_str() == before),
        "{versions:?}"
    );
    let first = &versions[0];
    assert!(first.label.starts_with("Before"), "{}", first.label);

    let commits = repository
        .compare_versions(&before, "feature", Some("main"))
        .unwrap();
    let summary: Vec<(VersionChange, &str)> = commits
        .iter()
        .map(|c| (c.change, c.summary.as_str()))
        .collect();
    assert!(
        summary.contains(&(VersionChange::Changed, "Add a")),
        "{summary:?}"
    );
    assert!(
        summary.contains(&(VersionChange::Same, "Add b")),
        "{summary:?}"
    );
    assert!(
        summary.contains(&(VersionChange::Dropped, "Add c")),
        "{summary:?}"
    );
    assert!(
        summary.contains(&(VersionChange::Added, "Add d")),
        "{summary:?}"
    );
    // Main's own commit isn't counted as part of either version.
    assert!(
        !summary.iter().any(|(_, s)| *s == "Move main on"),
        "{summary:?}"
    );
    let changed = commits.iter().find(|c| c.summary == "Add a").unwrap();
    assert!(
        changed.interdiff.contains("++five"),
        "{}",
        changed.interdiff
    );

    // The upstream counts as a version once the two have diverged.
    run(root, &["branch", "-q", "elsewhere", &before]);
    let versions = repository
        .branch_versions("feature", Some("elsewhere"))
        .unwrap();
    assert_eq!(versions[0].label, "elsewhere");
    assert_eq!(versions[0].time, None);
}

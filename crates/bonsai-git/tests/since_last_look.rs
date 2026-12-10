use std::path::Path;

use bonsai_git::{Git, Repository, VersionChange};

fn run(dir: &Path, args: &[&str]) -> String {
    let git = Git::locate(None).unwrap();
    let mut full = vec![
        "-c",
        "user.name=Ada",
        "-c",
        "user.email=ada@example.com",
        "-c",
        "commit.gpgsign=false",
    ];
    full.extend_from_slice(args);
    git.run(&git.command(full).cwd(dir))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned()
}

fn lines(name: &str) -> String {
    (0..20)
        .map(|n| [name, " line ", &n.to_string(), "\n"].concat())
        .collect()
}

fn commit(dir: &Path, file: &str, text: &str, message: &str) {
    std::fs::write(dir.join(file), text).unwrap();
    run(dir, &["add", "."]);
    run(dir, &["commit", "-qm", message]);
}

#[test]
fn reviews_a_force_pushed_branch_since_you_last_looked() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let theirs = dir.join("theirs");
    std::fs::create_dir(&theirs).unwrap();
    run(&theirs, &["init", "-q", "-b", "main"]);
    commit(&theirs, "a", "a\n", "Start");
    run(dir, &["clone", "-q", "--bare", "theirs", "server.git"]);
    run(&theirs, &["remote", "add", "origin", "../server.git"]);
    run(&theirs, &["switch", "-q", "-c", "feature"]);
    commit(&theirs, "b", "b\n", "Add b");
    commit(&theirs, "c", &lines("c"), "Add c");
    run(&theirs, &["push", "-q", "origin", "feature"]);

    run(dir, &["clone", "-q", "server.git", "mine"]);
    let mine = dir.join("mine");
    let git = Git::locate(None).unwrap();
    let repository = Repository::open(&git, &mine).unwrap();
    // Nothing earlier to compare with yet.
    let first = repository.remote_branch_versions("origin/feature").unwrap();
    assert_eq!(first.versions, []);
    assert!(!first.nothing_new && !first.looked_before);
    let seen = bonsai_git::Oid::new(run(&mine, &["rev-parse", "origin/feature"]));
    repository.mark_looked("origin/feature", &seen).unwrap();
    assert_eq!(
        repository.last_looked("origin/feature").map(|(oid, _)| oid),
        Some(seen.clone())
    );

    // They rewrite "Add c", add a commit, and force push; I fetch.
    run(&theirs, &["reset", "-q", "--hard", "HEAD~1"]);
    commit(
        &theirs,
        "c",
        &lines("c").replace("line 5", "line five"),
        "Add c",
    );
    commit(&theirs, "d", "d\n", "Add d");
    run(&theirs, &["push", "-q", "-f", "origin", "feature"]);
    run(&mine, &["fetch", "-q"]);

    let versions = repository.remote_branch_versions("origin/feature").unwrap();
    let labels: Vec<&str> = versions.versions.iter().map(|v| v.label.as_str()).collect();
    // The fetch moved it from where I last looked: shown once.
    assert_eq!(labels, ["When you last looked"]);
    assert_eq!(versions.versions[0].oid, seen);
    assert!(!versions.nothing_new);

    let commits = repository
        .compare_versions(
            seen.as_str(),
            "refs/remotes/origin/feature",
            Some("origin/main"),
        )
        .unwrap();
    let changes: Vec<(VersionChange, &str)> = commits
        .iter()
        .map(|c| (c.change, c.summary.as_str()))
        .collect();
    assert_eq!(
        changes,
        [
            (VersionChange::Same, "Add b"),
            (VersionChange::Changed, "Add c"),
            (VersionChange::Added, "Add d"),
        ]
    );

    // Another fetch is named as one, and a forgotten look leaves it.
    commit(&theirs, "e", "e\n", "Add e");
    run(&theirs, &["push", "-q", "origin", "feature"]);
    run(&mine, &["fetch", "-q"]);
    let after = bonsai_git::Oid::new(run(&mine, &["rev-parse", "origin/feature"]));
    repository.mark_looked("origin/feature", &after).unwrap();
    let found = repository.remote_branch_versions("origin/feature").unwrap();
    let labels: Vec<&str> = found.versions.iter().map(|v| v.label.as_str()).collect();
    assert_eq!(labels, ["Before the fetch", "Before the fetch"]);
    // Looked at where it is now: nothing new, earlier fetches aside.
    assert!(found.nothing_new);
    assert_eq!(found.tip, after);
    // One note per branch.
    let note = std::fs::read_to_string(mine.join(".git/bonsai/last-looked")).unwrap();
    assert_eq!(note.lines().count(), 1, "{note}");

    // A deleted branch is named, and forgotten at the next look.
    run(&theirs, &["push", "-q", "origin", "--delete", "feature"]);
    run(&mine, &["fetch", "-q", "--prune"]);
    let error = repository
        .remote_branch_versions("origin/feature")
        .unwrap_err()
        .to_string();
    assert!(error.contains("origin/feature no longer exists"), "{error}");
    let main = bonsai_git::Oid::new(run(&mine, &["rev-parse", "origin/main"]));
    repository.mark_looked("origin/main", &main).unwrap();
    let note = std::fs::read_to_string(mine.join(".git/bonsai/last-looked")).unwrap();
    assert!(!note.contains("origin/feature"), "{note}");
    assert!(!mine.join(".git/bonsai/last-looked.lock").exists());
}

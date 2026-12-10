use std::path::Path;

use bonsai_git::{Git, Repository};

fn git(root: &Path, args: &[&str]) -> String {
    let mut full = vec![
        "-c",
        "user.name=Ada",
        "-c",
        "user.email=ada@example.com",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "init.defaultBranch=main",
    ];
    full.extend_from_slice(args);
    let git = Git::locate(None).unwrap();
    git.run(&git.command(full).cwd(root))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned()
}

fn commit(root: &Path, file: &str, message: &str) {
    std::fs::write(root.join(file), format!("{message}\n")).unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", message]);
}

#[test]
fn summarizes_a_pushed_branch_for_maintainers() {
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("origin.git");
    let fork = dir.path().join("fork.git");
    git(
        dir.path(),
        &["init", "-q", "--bare", origin.to_str().unwrap()],
    );
    git(
        dir.path(),
        &["init", "-q", "--bare", fork.to_str().unwrap()],
    );
    let root = dir.path().join("work");
    std::fs::create_dir(&root).unwrap();
    let root = root.as_path();
    git(root, &["init", "-q"]);
    commit(root, "a.txt", "Start");
    git(root, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(root, &["push", "-q", "-u", "origin", "main"]);
    git(root, &["remote", "set-head", "origin", "main"]);

    let repository = Repository::open(&Git::locate(None).unwrap(), root).unwrap();
    git(root, &["switch", "-qc", "feature"]);
    commit(root, "b.txt", "Add the feature");
    // Not pushed yet.
    let error = repository.request_pull("feature", None, None).unwrap_err();
    assert!(error.to_string().contains("Push feature first"), "{error}");

    git(root, &["push", "-q", "-u", "origin", "feature"]);
    let text = repository.request_pull("feature", None, None).unwrap();
    assert!(
        text.contains("are available in the Git repository at:"),
        "{text}"
    );
    assert!(text.contains(origin.to_str().unwrap()), "{text}");
    assert!(text.contains("Add the feature"), "{text}");
    assert!(text.contains("b.txt"), "{text}");
    assert!(text.contains("Ada (1):"), "{text}");

    // A commit that isn't pushed.
    commit(root, "c.txt", "More");
    let error = repository.request_pull("feature", None, None).unwrap_err();
    assert!(error.to_string().contains("aren't pushed"), "{error}");

    // A tag named like the branch doesn't confuse it.
    git(root, &["tag", "feature", "main"]);
    git(root, &["reset", "-q", "--hard", "HEAD~1"]);
    let text = repository.request_pull("feature", None, None).unwrap();
    assert!(text.contains("Add the feature"), "{text}");

    // Nothing to pull: main is the base itself.
    let error = repository.request_pull("main", None, None).unwrap_err();
    assert!(error.to_string().contains("nothing to pull"), "{error}");

    // A fork under Git's default push settings: pushed to the fork,
    // tracking origin/main. No origin/HEAD either.
    git(root, &["remote", "set-head", "origin", "--delete"]);
    git(root, &["remote", "add", "fork", fork.to_str().unwrap()]);
    git(root, &["switch", "-qc", "topic", "main"]);
    git(root, &["branch", "-q", "--set-upstream-to=origin/main"]);
    git(root, &["config", "remote.pushDefault", "fork"]);
    commit(root, "d.txt", "Topic work");
    git(root, &["push", "-q", "fork", "topic"]);
    let text = repository.request_pull("topic", None, None).unwrap();
    assert!(text.contains(fork.to_str().unwrap()), "{text}");
    assert!(text.contains("Topic work"), "{text}");
    assert!(!text.contains("Add the feature"), "{text}");

    // A branch on origin itself, with no origin/HEAD: main is the base.
    git(root, &["config", "--unset", "remote.pushDefault"]);
    git(root, &["switch", "-qc", "solo", "main"]);
    commit(root, "e.txt", "Solo work");
    git(root, &["push", "-q", "-u", "origin", "solo"]);
    let text = repository.request_pull("solo", None, None).unwrap();
    assert!(text.contains("Solo work"), "{text}");

    // Made from a release branch and tracking it: that is the base, not
    // origin's default branch.
    git(root, &["switch", "-qc", "release-1.x", "main"]);
    commit(root, "r.txt", "Release only fix");
    git(root, &["push", "-q", "origin", "release-1.x"]);
    git(root, &["switch", "-qc", "backport", "release-1.x"]);
    git(
        root,
        &["branch", "-q", "--set-upstream-to=origin/release-1.x"],
    );
    commit(root, "f.txt", "Backport the fix");
    git(root, &["push", "-q", "origin", "backport"]);
    git(root, &["remote", "set-head", "origin", "main"]);
    let text = repository.request_pull("backport", None, None).unwrap();
    assert!(text.contains("Backport the fix"), "{text}");
    assert!(
        text.contains("since commit") && text.contains("Ada (1):"),
        "{text}"
    );

    // A pushRemote that names no remote.
    git(root, &["config", "branch.backport.pushRemote", "nowhere"]);
    let error = repository.request_pull("backport", None, None).unwrap_err();
    assert!(error.to_string().contains("isn't a remote here"), "{error}");
    git(root, &["config", "--unset", "branch.backport.pushRemote"]);

    // An address with credentials in it, rewritten by insteadOf: they
    // stay out of the summary.
    let secret = "https://ada:secret-token@example.com/press.git";
    git(
        root,
        &[
            "config",
            &format!("url.{}.insteadOf", origin.to_str().unwrap()),
            secret,
        ],
    );
    git(root, &["remote", "set-url", "origin", secret]);
    let text = repository.request_pull("solo", None, None).unwrap();
    assert!(text.contains("Solo work"), "{text}");
    assert!(!text.contains("secret-token"), "{text}");

    // A remote that can't be reached says why, not "push first".
    let gone = dir.path().join("gone.git");
    git(
        root,
        &["remote", "set-url", "origin", gone.to_str().unwrap()],
    );
    let error = repository.request_pull("solo", None, None).unwrap_err();
    assert!(error.to_string().starts_with("fatal:"), "{error}");
}

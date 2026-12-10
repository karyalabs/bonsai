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

    // Pushed to a fork under another name, upstream kept on origin: the
    // summary compares with the upstream and names the fork's branch.
    git(root, &["remote", "add", "fork", fork.to_str().unwrap()]);
    git(root, &["switch", "-qc", "topic", "main"]);
    git(root, &["branch", "-q", "--set-upstream-to=origin/main"]);
    git(root, &["config", "branch.topic.pushRemote", "fork"]);
    git(
        root,
        &[
            "config",
            "remote.fork.push",
            "refs/heads/topic:refs/heads/my-topic",
        ],
    );
    commit(root, "d.txt", "Topic work");
    git(root, &["push", "-q", "fork"]);
    git(root, &["fetch", "-q", "fork"]);
    let text = repository.request_pull("topic", None, None).unwrap();
    assert!(text.contains(fork.to_str().unwrap()), "{text}");
    assert!(text.contains("my-topic"), "{text}");
    assert!(text.contains("Topic work"), "{text}");
    assert!(!text.contains("Add the feature"), "{text}");
}

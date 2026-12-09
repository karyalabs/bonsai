//! Copying commits onto a branch without switching to it.

use std::path::Path;

use bonsai_git::{Git, PickedOnto, Repository};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(root: &Path, args: &[&str]) -> String {
    git()
        .run(&git().command(args).cwd(root))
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
fn copies_commits_onto_another_branch_and_leaves_the_work_tree_alone() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    for (key, value) in [
        ("user.name", "Test"),
        ("user.email", "test@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(root, &["config", key, value]);
    }
    commit(root, "a", "one\n", "start");
    run(root, &["branch", "release"]);
    commit(root, "b", "fix\n", "Fix the bug\n\nLonger story.");
    let fix = run(root, &["rev-parse", "HEAD"]);
    commit(root, "a", "two\n", "Change a");
    let change = run(root, &["rev-parse", "HEAD"]);
    std::fs::write(root.join("a"), "edited\n").unwrap();

    let done = repository.pick_onto("release", &[&fix]).unwrap();
    assert_eq!(
        done,
        PickedOnto::Done {
            copied: 1,
            skipped: 0
        }
    );
    assert_eq!(
        run(root, &["log", "-1", "--format=%an %s", "release"]),
        "Test Fix the bug"
    );
    assert_eq!(
        run(root, &["log", "-1", "--format=%B", "release"]),
        "Fix the bug\n\nLonger story."
    );
    assert_eq!(run(root, &["show", "release:b"]), "fix");
    // Already on the branch: left out.
    let again = repository.pick_onto("release", &[&fix]).unwrap();
    assert_eq!(
        again,
        PickedOnto::Done {
            copied: 0,
            skipped: 1
        }
    );
    // The checked-out branch and the edit are untouched.
    assert_eq!(run(root, &["rev-parse", "HEAD"]), change);
    assert_eq!(std::fs::read_to_string(root.join("a")).unwrap(), "edited\n");
    assert!(run(root, &["reflog", "-1", "release"]).contains("onto release"));

    // A conflict moves nothing.
    run(root, &["checkout", "-q", "--", "a"]);
    run(root, &["switch", "-q", "-c", "other", "release"]);
    commit(root, "a", "three\n", "Other a");
    run(root, &["switch", "-q", "main"]);
    let before = run(root, &["rev-parse", "other"]);
    let stopped = repository.pick_onto("other", &[&change]).unwrap();
    let PickedOnto::Conflicts {
        position,
        files,
        summary,
        ..
    } = stopped
    else {
        panic!("expected a conflict, got {stopped:?}");
    };
    assert_eq!(
        (position, files, summary.as_str()),
        (1, vec!["a".to_owned()], "Change a")
    );
    assert_eq!(run(root, &["rev-parse", "other"]), before);

    // A branch checked out here or elsewhere is refused.
    assert!(repository.pick_onto("main", &[&fix]).is_err());
    let elsewhere = tempfile::tempdir().unwrap();
    let place = elsewhere.path().join("wt");
    run(
        root,
        &["worktree", "add", "-q", place.to_str().unwrap(), "other"],
    );
    assert!(repository.pick_onto("other", &[&fix]).is_err());
    run(
        root,
        &["worktree", "remove", "--force", place.to_str().unwrap()],
    );
    // So is one that only points at another.
    run(
        root,
        &["symbolic-ref", "refs/heads/alias", "refs/heads/main"],
    );
    assert!(repository.pick_onto("alias", &[&fix]).is_err());
    assert!(repository.pick_onto("nope", &[&fix]).is_err());
}

#[test]
fn copies_a_latin1_commit_as_utf8() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    for (key, value) in [
        ("user.name", "Test"),
        ("user.email", "test@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(root, &["config", key, value]);
    }
    commit(root, "a", "one\n", "start");
    run(root, &["branch", "old"]);
    std::fs::write(root.join("b"), "b\n").unwrap();
    run(root, &["add", "b"]);
    std::fs::write(root.join("msg"), b"Caf\xe9\n").unwrap();
    run(
        root,
        &[
            "-c",
            "i18n.commitEncoding=ISO-8859-1",
            "commit",
            "-q",
            "-F",
            "msg",
        ],
    );
    let latin = run(root, &["rev-parse", "HEAD"]);
    let done = repository.pick_onto("old", &[&latin]).unwrap();
    assert_eq!(
        done,
        PickedOnto::Done {
            copied: 1,
            skipped: 0
        }
    );
    assert_eq!(run(root, &["log", "-1", "--format=%s", "old"]), "Café");
    assert!(!run(root, &["cat-file", "commit", "old"]).contains("encoding"));
}

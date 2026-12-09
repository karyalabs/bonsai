//! What merging one branch into another would meet.

use std::path::Path;

use bonsai_git::{Git, Repository};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(root: &Path, args: &[&str]) {
    let mut all = vec![
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "-c",
        "commit.gpgsign=false",
    ];
    all.extend_from_slice(args);
    git().run(&git().command(all).cwd(root)).unwrap();
}

fn commit(root: &Path, file: &str, text: &str) {
    std::fs::write(root.join(file), text).unwrap();
    run(root, &["add", "--all"]);
    run(root, &["commit", "-q", "-m", text]);
}

#[test]
fn finds_conflicts_and_how_far_behind_a_branch_is() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    commit(root, "a", "one\n");
    commit(root, "b", "one\n");
    run(root, &["branch", "feature"]);
    run(root, &["switch", "-q", "feature"]);
    commit(root, "c", "new\n");

    let clean = repository.merge_preview("main", "feature").unwrap();
    assert_eq!(clean.conflicts, Vec::<String>::new());
    assert_eq!(clean.behind, 0);

    run(root, &["switch", "-q", "main"]);
    commit(root, "a", "two\n");
    let behind = repository.merge_preview("main", "feature").unwrap();
    assert_eq!(behind.conflicts, Vec::<String>::new());
    assert_eq!(behind.behind, 1);

    run(root, &["switch", "-q", "feature"]);
    commit(root, "a", "three\n");
    let conflicted = repository.merge_preview("main", "feature").unwrap();
    assert_eq!(conflicted.conflicts, ["a"]);
    assert_eq!(conflicted.behind, 1);
    // The working tree and branches are as they were.
    assert_eq!(std::fs::read_to_string(root.join("a")).unwrap(), "three\n");

    assert!(repository.merge_preview("main", "missing").is_err());
    assert_eq!(conflicted.ahead, 2);

    // main is already in feature: nothing to bring in.
    let merged = repository.merge_preview("feature", "main~1").unwrap();
    assert_eq!(merged.ahead, 0);

    // A tag on a tree isn't something to merge.
    run(root, &["tag", "tree-tag", "main^{tree}"]);
    assert!(repository.merge_preview("main", "tree-tag").is_err());

    // Odd names arrive as they are, not quoted.
    run(root, &["switch", "-q", "main"]);
    commit(root, "sp ace\"q.txt", "mine\n");
    run(root, &["switch", "-q", "feature"]);
    commit(root, "sp ace\"q.txt", "theirs\n");
    let odd = repository.merge_preview("main", "feature").unwrap();
    assert_eq!(odd.conflicts, ["a", "sp ace\"q.txt"]);
}

#[test]
fn replays_a_branch_commit_by_commit_to_find_where_a_rebase_stops() {
    use bonsai_git::REBASE_PREVIEW_SINCE;
    if git().version() < REBASE_PREVIEW_SINCE {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    commit(root, "a", "one\n");
    run(root, &["switch", "-q", "-c", "feature"]);
    commit(root, "b", "new\n");
    // Changes a, then changes it back: merging the branch whole is
    // clean, but replaying its commits stops at the first change.
    commit(root, "a", "feature\n");
    commit(root, "a", "one\n");
    commit(root, "c", "more\n");
    run(root, &["switch", "-q", "main"]);
    commit(root, "a", "main\n");
    run(root, &["switch", "-q", "feature"]);

    let merged = repository.merge_preview("main", "feature").unwrap();
    assert_eq!(merged.conflicts, Vec::<String>::new());
    let preview = repository.rebase_preview("main", None).unwrap();
    assert_eq!(preview.commits, 4);
    assert!(preview.complete);
    let stop = preview.stop.unwrap();
    assert_eq!(stop.position, 2);
    assert_eq!(stop.summary, "feature");
    assert_eq!(stop.files, ["a"]);

    // A clean rebase, leaving out a commit main already has.
    run(root, &["switch", "-q", "-c", "clean", "main"]);
    commit(root, "d", "d\n");
    run(root, &["switch", "-q", "main"]);
    run(root, &["cherry-pick", "clean"]);
    commit(root, "e", "e\n");
    run(root, &["switch", "-q", "clean"]);
    commit(root, "f", "f\n");
    let clean = repository.rebase_preview("main", None).unwrap();
    assert_eq!(clean.commits, 1);
    assert_eq!(clean.stop, None);
    assert!(clean.behind > 0);

    // Already on main: nothing to replay onto.
    let on_top = repository.rebase_preview("clean^", None).unwrap();
    assert_eq!(on_top.behind, 0);
    // Nothing moved.
    assert_eq!(std::fs::read_to_string(root.join("a")).unwrap(), "main\n");
}

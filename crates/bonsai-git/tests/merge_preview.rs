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
    assert_eq!(preview.plain.commits, 4);
    assert!(preview.plain.complete);
    let stop = preview.plain.stop.unwrap();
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
    assert_eq!(clean.plain.commits, 1);
    assert_eq!(clean.plain.stop, None);
    assert_eq!(clean.with_copies, None);
    assert!(clean.behind > 0);

    // Already on main: nothing to replay onto.
    let on_top = repository.rebase_preview("clean^", None).unwrap();
    assert_eq!(on_top.behind, 0);
    // Nothing moved.
    assert_eq!(std::fs::read_to_string(root.join("a")).unwrap(), "main\n");
}

#[test]
fn finds_the_commits_a_rebase_leaves_out_and_replays_the_ones_the_target_undid() {
    use bonsai_git::{CopyCheck, REBASE_PREVIEW_SINCE};
    if git().version() < REBASE_PREVIEW_SINCE {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    commit(root, "a", "one\n");
    run(root, &["switch", "-q", "-c", "feature"]);
    commit(root, "x", "x\n");
    commit(root, "y", "y\n");
    commit(root, "v", "v\n");
    commit(root, "z", "z\n");
    // Needs y, which main undid.
    commit(root, "y", "y\nmore\n");
    run(root, &["switch", "-q", "main"]);
    commit(root, "m", "m\n");
    // main takes copies of x, y and v, undoes y and changes v's lines; it
    // also adds z along with something else, so that commit isn't a copy,
    // but leaves nothing to change.
    run(root, &["cherry-pick", "feature~4"]);
    run(root, &["cherry-pick", "feature~3"]);
    run(root, &["revert", "--no-edit", "HEAD"]);
    run(root, &["cherry-pick", "feature~2"]);
    commit(root, "v", "main's v\n");
    std::fs::write(root.join("z"), "z\n").unwrap();
    commit(root, "q", "q\n");
    run(root, &["switch", "-q", "feature"]);

    let preview = repository.rebase_preview("main", None).unwrap();
    let copies: Vec<(&str, CopyCheck)> = preview
        .copies
        .iter()
        .map(|c| (c.summary.as_str(), c.check))
        .collect();
    assert_eq!(
        copies,
        [
            ("x", CopyCheck::Same),
            ("y", CopyCheck::Changes),
            ("v", CopyCheck::Conflicts)
        ]
    );
    let names = |commits: &[bonsai_git::BranchCommit]| {
        commits
            .iter()
            .map(|c| c.summary.clone())
            .collect::<Vec<_>>()
    };
    // Left out, y is missing for the last commit.
    assert_eq!(preview.plain.commits, 2);
    // Commit messages read as one line.
    assert_eq!(preview.plain.stop.as_ref().unwrap().summary, "y more");
    // Replayed, x is dropped for being empty, y goes back in, and v stops.
    let with_copies = preview.with_copies.as_ref().unwrap();
    assert_eq!(with_copies.commits, 5);
    assert_eq!(names(&with_copies.emptied), ["x"]);
    assert_eq!(with_copies.stop.as_ref().unwrap().summary, "v");
}

#[test]
fn rebasing_with_copies_keeps_only_what_the_target_lacks() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    run(root, &["config", "user.name", "Test"]);
    run(root, &["config", "user.email", "test@example.com"]);
    run(root, &["config", "commit.gpgsign", "false"]);
    commit(root, "a", "one\n");
    run(root, &["switch", "-q", "-c", "feature"]);
    commit(root, "x", "x\n");
    commit(root, "y", "y\n");
    commit(root, "z", "z\n");
    commit(root, "w", "w\n");
    run(root, &["switch", "-q", "main"]);
    commit(root, "m", "m\n");
    run(root, &["cherry-pick", "feature~3"]);
    run(root, &["cherry-pick", "feature~2"]);
    run(root, &["revert", "--no-edit", "HEAD"]);
    std::fs::write(root.join("z"), "z\n").unwrap();
    commit(root, "q", "q\n");
    run(root, &["switch", "-q", "feature"]);
    assert!(repository.rebase_leaves_out_copies("main").unwrap());

    // A plain rebase loses y, which main undid; replaying copies keeps it,
    // and still leaves out x, whose changes main has.
    run(root, &["branch", "plain"]);
    repository.rebase_with("main", false, true).unwrap();
    assert_eq!(std::fs::read_to_string(root.join("y")).unwrap(), "y\n");
    let log = |range: &str| {
        let out = git()
            .run(&git().command(["log", "--format=%s", range]).cwd(root))
            .unwrap();
        out.stdout_lossy()
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(log("main..HEAD"), ["w", "y"]);
    run(root, &["switch", "-q", "plain"]);
    repository.rebase_with("main", false, false).unwrap();
    assert_eq!(log("main..HEAD"), ["w"]);
    assert!(!root.join("y").exists());
    assert!(!repository.rebase_leaves_out_copies("main").unwrap());
}

#[test]
fn replays_copies_in_order_where_one_alone_would_conflict() {
    use bonsai_git::{CopyCheck, REBASE_PREVIEW_SINCE};
    if git().version() < REBASE_PREVIEW_SINCE {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    commit(root, "a", "one\n");
    run(root, &["switch", "-q", "-c", "feature"]);
    commit(root, "x", "x\n");
    commit(root, "x", "x changed\n");
    run(root, &["switch", "-q", "main"]);
    commit(root, "m", "m\n");
    // main takes both, then undoes both.
    run(root, &["cherry-pick", "feature~1", "feature"]);
    run(root, &["revert", "--no-edit", "HEAD", "HEAD~1"]);
    run(root, &["switch", "-q", "feature"]);

    let preview = repository.rebase_preview("main", None).unwrap();
    let checks: Vec<CopyCheck> = preview.copies.iter().map(|c| c.check).collect();
    // Alone, the second edits a file main no longer has.
    assert_eq!(checks, [CopyCheck::Changes, CopyCheck::Conflicts]);
    let with_copies = preview.with_copies.unwrap();
    assert_eq!(with_copies.stop, None);
    assert_eq!(with_copies.kept(), 2);
}

#![allow(clippy::assert_is_empty)]

use std::path::Path;

use bonsai_git::{DuplicateFix, Git, Repository};

fn run(dir: &Path, args: &[&str]) -> String {
    let git = Git::locate(None).unwrap();
    git.run(&git.command(args).cwd(dir))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned()
}

fn commit(dir: &Path, file: &str, text: &str, message: &str) {
    std::fs::write(dir.join(file), text).unwrap();
    run(dir, &["add", "."]);
    run(dir, &["commit", "-qm", message]);
}

/// main with one commit, and a `feature` branch checked out from it.
fn repository(dir: &Path) -> Repository {
    let git = Git::locate(None).unwrap();
    let repository = Repository::init(&git, dir, Some("main")).unwrap();
    for (key, value) in [
        ("user.name", "Ada"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(dir, &["config", key, value]);
    }
    commit(dir, "start", "0", "Start");
    run(dir, &["switch", "-qc", "feature"]);
    repository
}

fn tree(dir: &Path) -> String {
    run(dir, &["rev-parse", "HEAD^{tree}"])
}

#[test]
fn pulling_after_a_rebase_is_undone_by_going_back_before_the_merge() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let repository = repository(dir);
    commit(dir, "a", "a", "Add a");
    commit(dir, "b", "b", "Add b");
    run(dir, &["branch", "old"]);
    run(dir, &["switch", "-q", "main"]);
    commit(dir, "main", "1", "Move main on");
    run(dir, &["switch", "-q", "feature"]);
    run(dir, &["rebase", "-q", "main"]);
    let rebased = run(dir, &["rev-parse", "HEAD"]);
    run(dir, &["merge", "-q", "--no-edit", "old"]);
    let before = tree(dir);

    let found = repository.duplicate_commits("main").unwrap();
    assert_eq!(found.groups.len(), 2);
    assert_eq!(found.checked, 4);
    assert!(found.similar.is_empty());
    let summaries: Vec<_> = found
        .groups
        .iter()
        .map(|group| group.copies[0].summary.as_str())
        .collect();
    assert_eq!(summaries, ["Add a", "Add b"]);
    assert_eq!(
        found.fix,
        DuplicateFix::DropMerge {
            keep: bonsai_git::Oid::new(rebased.clone())
        }
    );

    repository.remove_duplicate_commits("main", &found).unwrap();
    assert_eq!(run(dir, &["rev-parse", "HEAD"]), rebased);
    assert_eq!(tree(dir), before);
    assert!(
        repository
            .duplicate_commits("main")
            .unwrap()
            .groups
            .is_empty()
    );
}

#[test]
fn a_copy_merged_in_earlier_comes_out_with_files_unchanged() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let repository = repository(dir);
    run(dir, &["switch", "-qc", "side", "main"]);
    commit(dir, "a", "a", "Add a");
    let side = run(dir, &["rev-parse", "HEAD"]);
    run(dir, &["switch", "-q", "feature"]);
    commit(dir, "c", "c", "Add c");
    let c = run(dir, &["rev-parse", "HEAD"]);
    run(dir, &["cherry-pick", &side]);
    let own_copy = run(dir, &["rev-parse", "HEAD"]);
    run(dir, &["merge", "-q", "--no-edit", "side"]);
    commit(dir, "d", "d", "Add d");
    let before = tree(dir);
    // Files Git doesn't track stay put: the work tree isn't touched.
    std::fs::write(dir.join(".gitignore"), "build/\n").unwrap();
    std::fs::create_dir(dir.join("build")).unwrap();
    std::fs::write(dir.join("build/out"), "built").unwrap();
    std::fs::write(dir.join("scratch"), "mine").unwrap();
    std::fs::write(dir.join("c"), "edited").unwrap();

    run(dir, &["config", "notes.rewriteRef", "refs/notes/commits"]);
    run(dir, &["notes", "add", "-m", "Reviewed by Grace"]);

    let found = repository.duplicate_commits("main").unwrap();
    assert_eq!(found.groups.len(), 1);
    assert_eq!(found.groups[0].copies.len(), 2);
    // The branch's own copy stays, not the one the merge brought.
    assert_eq!(found.groups[0].copies[0].oid.as_str(), own_copy);
    assert_eq!(found.fix, DuplicateFix::Rebuild);

    repository.remove_duplicate_commits("main", &found).unwrap();
    let note = run(dir, &["log", "-1", "--format=%N"]);
    assert_eq!(note.trim(), "Reviewed by Grace");
    assert_eq!(tree(dir), before);
    assert_eq!(
        std::fs::read_to_string(dir.join("build/out")).unwrap(),
        "built"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("scratch")).unwrap(),
        "mine"
    );
    assert_eq!(std::fs::read_to_string(dir.join("c")).unwrap(), "edited");
    // Commits up to the first one that moved keep their hashes.
    assert_eq!(run(dir, &["rev-parse", "HEAD~2"]), c);
    assert_eq!(run(dir, &["rev-parse", "HEAD~1"]), own_copy);
    assert_eq!(
        run(dir, &["log", "--format=%s", "main..HEAD"]),
        "Add d\nAdd a\nAdd c"
    );
    // The rebuilt branch keeps its base.
    assert_eq!(
        run(dir, &["merge-base", "HEAD", "main"]),
        run(dir, &["rev-parse", "main"])
    );
}

#[test]
fn a_change_undone_and_made_again_is_left_as_it_was() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let repository = repository(dir);
    commit(dir, "a", "a", "Add a");
    let first = run(dir, &["rev-parse", "HEAD"]);
    run(dir, &["revert", "--no-edit", &first]);
    run(dir, &["cherry-pick", &first]);
    let head = run(dir, &["rev-parse", "HEAD"]);

    let found = repository.duplicate_commits("main").unwrap();
    assert_eq!(found.groups.len(), 1);
    assert_eq!(found.fix, DuplicateFix::Rebuild);
    let error = repository
        .remove_duplicate_commits("main", &found)
        .unwrap_err();
    assert!(error.to_string().contains("still needed"), "{error}");
    assert_eq!(run(dir, &["rev-parse", "HEAD"]), head);
    assert!(run(dir, &["status", "--porcelain"]).is_empty());
}

#[test]
fn look_alikes_that_change_different_things_block_the_fix() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let repository = repository(dir);
    let git = Git::locate(None).unwrap();
    let dated = |file: &str, text: &str| {
        std::fs::write(dir.join(file), text).unwrap();
        run(dir, &["add", "."]);
        git.run(
            &git.command(["commit", "-qm", "Tweak"])
                .cwd(dir)
                .env("GIT_AUTHOR_DATE", "1700000000 +0000"),
        )
        .unwrap();
    };
    commit(dir, "a", "a", "Add a");
    let a = run(dir, &["rev-parse", "HEAD"]);
    dated("x", "one");
    run(dir, &["switch", "-qc", "old", "main"]);
    commit(dir, "o", "o", "Begin");
    run(dir, &["cherry-pick", &a]);
    dated("x", "two");
    run(dir, &["switch", "-q", "feature"]);
    run(dir, &["merge", "-q", "--no-edit", "-X", "ours", "old"]);

    let found = repository.duplicate_commits("main").unwrap();
    assert_eq!(found.groups.len(), 1);
    assert_eq!(found.similar.len(), 1);
    assert!(matches!(found.fix, DuplicateFix::None(_)));
    assert!(repository.remove_duplicate_commits("main", &found).is_err());
}

#[test]
fn nothing_twice_and_a_moved_branch() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let repository = repository(dir);
    commit(dir, "a", "a", "Add a");
    // A commit that changes nothing on purpose isn't a copy of anything.
    run(dir, &["commit", "-q", "--allow-empty", "-m", "Mark"]);
    run(dir, &["commit", "-q", "--allow-empty", "-m", "Mark"]);
    let found = repository.duplicate_commits("main").unwrap();
    assert!(found.groups.is_empty());
    assert_eq!(found.checked, 3);

    run(dir, &["switch", "-qc", "side", "main"]);
    commit(dir, "b", "b", "Add b");
    let side = run(dir, &["rev-parse", "HEAD"]);
    run(dir, &["switch", "-q", "feature"]);
    run(dir, &["cherry-pick", &side]);
    run(dir, &["merge", "-q", "--no-edit", "side"]);
    let found = repository.duplicate_commits("main").unwrap();
    assert_eq!(found.groups.len(), 1);
    commit(dir, "c", "c", "Add c");
    let error = repository
        .remove_duplicate_commits("main", &found)
        .unwrap_err();
    assert!(error.to_string().contains("changed since"), "{error}");
}

#[test]
fn merging_the_rebased_branch_into_the_old_one_keeps_the_rebased_copies() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let repository = repository(dir);
    commit(dir, "a", "a", "Add a");
    run(dir, &["branch", "old"]);
    run(dir, &["switch", "-q", "main"]);
    commit(dir, "main", "1", "Move main on");
    run(dir, &["switch", "-q", "feature"]);
    run(dir, &["rebase", "-q", "main"]);
    let rebased = run(dir, &["rev-parse", "HEAD"]);
    run(dir, &["switch", "-q", "old"]);
    run(dir, &["merge", "-q", "--no-edit", "feature"]);

    let found = repository.duplicate_commits("main").unwrap();
    assert_eq!(
        found.fix,
        DuplicateFix::DropMerge {
            keep: bonsai_git::Oid::new(rebased.clone())
        }
    );
    assert_eq!(found.groups[0].copies[0].oid.as_str(), rebased);
}

#[test]
fn work_after_the_merge_that_builds_on_what_it_brought_is_kept() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let repository = repository(dir);
    commit(dir, "a", "a", "Add a");
    run(dir, &["branch", "old"]);
    run(dir, &["switch", "-q", "main"]);
    commit(dir, "main", "1", "Move main on");
    run(dir, &["switch", "-q", "feature"]);
    run(dir, &["rebase", "-q", "main"]);
    // A teammate added to the old version before it was rebased.
    run(dir, &["switch", "-q", "old"]);
    commit(dir, "y", "one\ntwo\n", "Add y");
    run(dir, &["switch", "-q", "feature"]);
    run(dir, &["merge", "-q", "--no-edit", "old"]);
    commit(dir, "y", "one\nthree\n", "Change y");
    let before = tree(dir);

    let found = repository.duplicate_commits("main").unwrap();
    assert_eq!(found.groups.len(), 1);
    assert_eq!(found.fix, DuplicateFix::Rebuild);
    repository.remove_duplicate_commits("main", &found).unwrap();
    assert_eq!(tree(dir), before);
    assert_eq!(
        run(dir, &["log", "--format=%s", "main..HEAD"]),
        "Change y\nAdd y\nAdd a"
    );
}

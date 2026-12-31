use std::path::{Path, PathBuf};

use bonsai_git::{DiffOptions, DiffOutput, Git, Integration, Repository, stash_diff};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str]) -> String {
    git()
        .run(&git().command(args.iter().copied()).cwd(path))
        .unwrap()
        .stdout_lossy()
}

fn commit(root: &Path, file: &str, contents: &str, message: &str) {
    std::fs::write(root.join(file), contents).unwrap();
    run(root, &["add", "--all"]);
    run(root, &["commit", "-qm", message]);
}

fn repo() -> (tempfile::TempDir, Repository) {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    for (key, value) in [
        ("user.name", "Ada"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(dir.path(), &["config", key, value]);
    }
    commit(dir.path(), "a.txt", "base\n", "base");
    (dir, repository)
}

fn status(root: &Path) -> String {
    run(root, &["status", "--porcelain"])
}

#[test]
fn saves_with_a_message_and_untracked_files_then_pops() {
    let (dir, repository) = repo();
    let root = dir.path();
    std::fs::write(root.join("a.txt"), "edited\n").unwrap();
    std::fs::write(root.join("new.txt"), "new\n").unwrap();

    repository.stash_save("work in progress", true).unwrap();
    assert_eq!(status(root), "");
    let stashes = repository.snapshot().unwrap().stashes;
    assert_eq!(stashes.len(), 1);
    assert!(stashes[0].message.contains("work in progress"));

    let contents = repository.stash_contents(&stashes[0].oid).unwrap();
    assert_eq!(contents.tracked, [PathBuf::from("a.txt")]);
    assert_eq!(contents.untracked, [PathBuf::from("new.txt")]);
    let DiffOutput::Patch(patch) = repository
        .diff(&stash_diff(&stashes[0].oid), DiffOptions::default())
        .unwrap()
    else {
        panic!("a small patch");
    };
    assert!(patch.contains("+edited"));

    let outcome = repository.stash_apply(0, &stashes[0].oid, true).unwrap();
    assert_eq!(outcome, Integration::Completed);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "edited\n"
    );
    assert!(root.join("new.txt").exists());
    assert_eq!(
        repository.snapshot().unwrap().stashes,
        [] as [bonsai_git::Stash; 0]
    );
}

#[test]
fn leaves_untracked_files_alone_unless_asked() {
    let (dir, repository) = repo();
    let root = dir.path();
    std::fs::write(root.join("a.txt"), "edited\n").unwrap();
    std::fs::write(root.join("new.txt"), "new\n").unwrap();
    repository.stash_save("", false).unwrap();
    assert_eq!(status(root), "?? new.txt\n");
    let stash = &repository.snapshot().unwrap().stashes[0];
    assert_eq!(
        repository.stash_contents(&stash.oid).unwrap().untracked,
        [] as [std::path::PathBuf; 0]
    );
}

#[test]
fn applying_over_a_conflicting_change_keeps_the_stash() {
    let (dir, repository) = repo();
    let root = dir.path();
    std::fs::write(root.join("a.txt"), "stashed\n").unwrap();
    repository.stash_save("mine", false).unwrap();
    commit(root, "a.txt", "committed\n", "conflicting edit");

    let stash = repository.snapshot().unwrap().stashes[0].clone();
    let outcome = repository.stash_apply(0, &stash.oid, true).unwrap();
    assert_eq!(outcome, Integration::Conflicts);
    assert!(
        std::fs::read_to_string(root.join("a.txt"))
            .unwrap()
            .contains("<<<<<<<")
    );
    // A pop that conflicts keeps the stash so nothing is lost.
    assert_eq!(repository.snapshot().unwrap().stashes.len(), 1);
}

#[test]
fn drop_checks_the_stash_has_not_moved() {
    let (dir, repository) = repo();
    let root = dir.path();
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    repository.stash_save("one", false).unwrap();
    let first = repository.snapshot().unwrap().stashes[0].clone();
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    repository.stash_save("two", false).unwrap();

    // Index 0 is now "two", so dropping "one" by its old index is refused.
    assert!(repository.stash_drop(0, &first.oid).is_err());
    repository.stash_drop(1, &first.oid).unwrap();
    let left = repository.snapshot().unwrap().stashes;
    assert_eq!(left.len(), 1);
    assert!(left[0].message.contains("two"));
}

#[test]
fn stashes_only_the_chosen_files() {
    let (dir, repository) = repo();
    let root = dir.path();
    commit(root, "b.txt", "base\n", "add b");
    std::fs::write(root.join("a.txt"), "edited\n").unwrap();
    std::fs::write(root.join("b.txt"), "edited\n").unwrap();
    std::fs::write(root.join("new.txt"), "new\n").unwrap();
    repository
        .stash_paths(
            "just a",
            true,
            &[PathBuf::from("a.txt"), PathBuf::from("new.txt")],
        )
        .unwrap();
    assert_eq!(status(root), " M b.txt\n");
    let stash = &repository.snapshot().unwrap().stashes[0];
    let contents = repository.stash_contents(&stash.oid).unwrap();
    assert_eq!(contents.tracked, [PathBuf::from("a.txt")]);
    assert_eq!(contents.untracked, [PathBuf::from("new.txt")]);
}

#[test]
fn keeps_staged_changes_in_place_when_asked() {
    let (dir, repository) = repo();
    let root = dir.path();
    commit(root, "b.txt", "base\n", "add b");
    std::fs::write(root.join("a.txt"), "staged\n").unwrap();
    run(root, &["add", "a.txt"]);
    std::fs::write(root.join("b.txt"), "unstaged\n").unwrap();
    repository
        .stash_with(
            "try the staged part",
            bonsai_git::StashOptions {
                keep_staged: true,
                ..bonsai_git::StashOptions::default()
            },
            &[],
        )
        .unwrap();
    // Only what is staged is left, and still staged.
    assert_eq!(status(root), "M  a.txt\n");
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "staged\n"
    );
    // The stash has both, so applying it later brings back the rest.
    run(root, &["reset", "-q", "--hard"]);
    let stash = &repository.snapshot().unwrap().stashes[0];
    let contents = repository.stash_contents(&stash.oid).unwrap();
    assert_eq!(
        contents.tracked,
        [PathBuf::from("a.txt"), PathBuf::from("b.txt")]
    );
}

#[test]
fn renaming_a_stash_keeps_its_changes_and_branch_prefix() {
    let (dir, repository) = repo();
    let root = dir.path();
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    repository.stash_save("one", false).unwrap();
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    repository.stash_save("two", false).unwrap();
    let one = repository.snapshot().unwrap().stashes[1].clone();
    assert_eq!(one.message, "On main: one");

    repository
        .stash_rename(one.index, &one.oid, &one.message, " first try ")
        .unwrap();
    let stashes = repository.snapshot().unwrap().stashes;
    let messages: Vec<&str> = stashes.iter().map(|s| s.message.as_str()).collect();
    assert_eq!(messages, ["On main: first try", "On main: two"]);
    assert_eq!(stashes[0].oid, one.oid);
    // A list that moved on is refused rather than renaming the wrong one.
    assert!(
        repository
            .stash_rename(1, &one.oid, &one.message, "again")
            .is_err()
    );
}

#[test]
fn stashes_only_the_staged_changes() {
    let (dir, repository) = repo();
    let root = dir.path();
    commit(root, "c.txt", "base\n", "add c");
    commit(root, "d.txt", "base\n", "add d");
    std::fs::write(root.join("c.txt"), "staged\n").unwrap();
    run(root, &["add", "c.txt"]);
    std::fs::write(root.join("d.txt"), "unstaged\n").unwrap();
    std::fs::write(root.join("new.txt"), "untracked\n").unwrap();
    repository
        .stash_with(
            "just the staged part",
            bonsai_git::StashOptions {
                only_staged: true,
                // Ignored alongside only_staged.
                include_untracked: true,
                keep_staged: true,
            },
            &[],
        )
        .unwrap();
    // The unstaged change and the untracked file stay; the staged one went.
    assert_eq!(status(root), " M d.txt\n?? new.txt\n");
    assert_eq!(
        std::fs::read_to_string(root.join("c.txt")).unwrap(),
        "base\n"
    );
    let stash = &repository.snapshot().unwrap().stashes[0];
    let contents = repository.stash_contents(&stash.oid).unwrap();
    assert_eq!(contents.tracked, [PathBuf::from("c.txt")]);
}

#[test]
fn a_failed_staged_only_stash_leaves_nothing_behind() {
    let (dir, repository) = repo();
    let root = dir.path();
    commit(root, "c.txt", "one\ntwo\nthree\n", "add c");
    std::fs::write(root.join("c.txt"), "one\nTWO\nthree\n").unwrap();
    run(root, &["add", "c.txt"]);
    // An unstaged edit on the very next line.
    std::fs::write(root.join("c.txt"), "one\nTWO\nTHREE\n").unwrap();
    let only_staged = bonsai_git::StashOptions {
        only_staged: true,
        ..bonsai_git::StashOptions::default()
    };
    let error = repository
        .stash_with("", only_staged, &[])
        .unwrap_err()
        .to_string();
    assert!(error.contains("Nothing was stashed"), "{error}");
    assert_eq!(repository.snapshot().unwrap().stashes.len(), 0);
    assert_eq!(status(root), "MM c.txt\n");

    // Nor can it be limited to some files.
    assert!(
        repository
            .stash_with("", only_staged, &[PathBuf::from("c.txt")])
            .is_err()
    );
}

#[test]
fn stashes_chosen_lines_and_brings_back_only_them() {
    let (dir, repository) = repo();
    let root = dir.path();
    let lines = |changed: &[usize]| -> String {
        (1..=12)
            .map(|n| {
                if changed.contains(&n) {
                    format!("L{n}\n")
                } else {
                    format!("l{n}\n")
                }
            })
            .collect()
    };
    commit(root, "long.txt", &lines(&[]), "long");
    // Line 11 staged, lines 2 and 11 in the work tree.
    std::fs::write(root.join("long.txt"), lines(&[11])).unwrap();
    run(root, &["add", "long.txt"]);
    std::fs::write(root.join("long.txt"), lines(&[2, 11])).unwrap();
    let unstaged = run(root, &["diff", "--", "long.txt"]);
    assert!(
        !unstaged.contains("@@ -8"),
        "only line 2 is unstaged: {unstaged}"
    );

    repository
        .stash_lines("just line 2", &unstaged, &unstaged)
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(root.join("long.txt")).unwrap(),
        lines(&[11])
    );
    assert_eq!(
        status(root),
        "M  long.txt\n",
        "the staged line stays staged"
    );
    assert_eq!(
        run(root, &["stash", "list", "--format=%gs"]),
        "On main: just line 2\n"
    );
    let stashed = run(root, &["stash", "show", "-p", "stash@{0}"]);
    assert!(
        stashed.contains("+L2") && !stashed.contains("L11"),
        "{stashed}"
    );

    run(root, &["commit", "-qm", "line 11"]);
    run(root, &["stash", "pop", "-q"]);
    assert_eq!(
        std::fs::read_to_string(root.join("long.txt")).unwrap(),
        lines(&[2, 11])
    );
}

#[test]
fn stashes_lines_next_to_a_staged_change_on_the_staged_version() {
    let (dir, repository) = repo();
    let root = dir.path();
    commit(root, "f.txt", "a\nb\nc\nd\n", "f");
    std::fs::write(root.join("f.txt"), "a\nB\nc\nd\n").unwrap();
    run(root, &["add", "f.txt"]);
    std::fs::write(root.join("f.txt"), "a\nB\nC\nd\n").unwrap();
    let unstaged = run(root, &["diff", "--", "f.txt"]);

    repository.stash_lines("c", &unstaged, &unstaged).unwrap();

    assert_eq!(
        std::fs::read_to_string(root.join("f.txt")).unwrap(),
        "a\nB\nc\nd\n"
    );
    let stashed = run(root, &["stash", "show", "-p", "stash@{0}"]);
    assert!(
        stashed.contains("+C") && !stashed.contains("+B"),
        "{stashed}"
    );
    // Popping right away puts back exactly what was there.
    run(root, &["stash", "pop", "-q", "--index"]);
    assert_eq!(
        std::fs::read_to_string(root.join("f.txt")).unwrap(),
        "a\nB\nC\nd\n"
    );
    assert_eq!(status(root), "MM f.txt\n");
}

#[test]
fn refuses_lines_of_a_new_file() {
    let (dir, repository) = repo();
    let root = dir.path();
    std::fs::write(root.join("n.txt"), "x\ny\n").unwrap();
    run(root, &["add", "-N", "n.txt"]);
    let unstaged = run(root, &["diff", "--", "n.txt"]);
    assert!(repository.stash_lines("", &unstaged, &unstaged).is_err());
    assert_eq!(run(root, &["stash", "list"]), "");
    assert_eq!(
        std::fs::read_to_string(root.join("n.txt")).unwrap(),
        "x\ny\n"
    );
}

#[test]
fn applies_a_stash_with_what_was_staged_staged_again() {
    let (dir, repository) = repo();
    let root = dir.path();
    std::fs::write(root.join("a.txt"), "staged\n").unwrap();
    repository.stage(&[PathBuf::from("a.txt")]).unwrap();
    std::fs::write(root.join("b.txt"), "unstaged\n").unwrap();
    repository.stage(&[PathBuf::from("b.txt")]).unwrap();
    std::fs::write(root.join("b.txt"), "unstaged, edited\n").unwrap();
    repository.stash_save("mixed", false).unwrap();
    assert_eq!(status(root), "");

    let stash = repository.snapshot().unwrap().stashes[0].clone();
    // Plain apply leaves everything unstaged.
    assert_eq!(
        repository.stash_apply(0, &stash.oid, false).unwrap(),
        Integration::Completed
    );
    let plain = status(root);
    run(root, &["reset", "-q", "--hard"]);
    run(root, &["clean", "-qfd"]);

    assert_eq!(
        repository
            .stash_apply_with(0, &stash.oid, false, true)
            .unwrap(),
        Integration::Completed
    );
    let kept = status(root);
    assert_eq!(kept, "M  a.txt\nAM b.txt\n", "plain apply gave {plain:?}");
    assert_ne!(plain, kept);
    assert_eq!(
        std::fs::read_to_string(root.join("b.txt")).unwrap(),
        "unstaged, edited\n"
    );
    run(root, &["reset", "-q", "--hard"]);
    run(root, &["clean", "-qfd"]);

    // When the staged part no longer applies, nothing changes.
    commit(root, "a.txt", "committed meanwhile\n", "Change a");
    let error = repository
        .stash_apply_with(0, &stash.oid, false, true)
        .unwrap_err();
    assert!(error.to_string().contains("no longer applies"), "{error}");
    assert_eq!(status(root), "");
    assert_eq!(repository.snapshot().unwrap().stashes.len(), 1);

    // Something staged now would be reset, so that's refused up front.
    std::fs::write(root.join("c.txt"), "new\n").unwrap();
    repository.stage(&[PathBuf::from("c.txt")]).unwrap();
    let error = repository
        .stash_apply_with(0, &stash.oid, false, true)
        .unwrap_err();
    assert!(error.to_string().contains("staged already"), "{error}");
    assert_eq!(status(root), "A  c.txt\n");
}

/// Bug hunt: the newest stash is the one most often renamed.
#[test]
fn renames_the_newest_stash() {
    let (dir, repository) = repo();
    let root = dir.path();
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    repository.stash_save("one", false).unwrap();
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    repository.stash_save("two", false).unwrap();
    let two = repository.snapshot().unwrap().stashes[0].clone();
    assert_eq!(two.message, "On main: two");

    let renamed = repository.stash_rename(two.index, &two.oid, &two.message, "second try");
    let stashes = repository.snapshot().unwrap().stashes;
    let messages: Vec<&str> = stashes.iter().map(|s| s.message.as_str()).collect();
    assert_eq!(
        (renamed.map_err(|e| e.to_string()), messages),
        (Ok(()), vec!["On main: second try", "On main: one"])
    );
    assert_eq!(stashes[0].oid, two.oid);

    // And the only stash there is.
    repository.stash_drop(1, &stashes[1].oid).unwrap();
    repository
        .stash_rename(0, &two.oid, &stashes[0].message, "third try")
        .unwrap();
    let stashes = repository.snapshot().unwrap().stashes;
    assert_eq!(stashes.len(), 1);
    assert_eq!(stashes[0].message, "On main: third try");
    assert_eq!(stashes[0].oid, two.oid);
}

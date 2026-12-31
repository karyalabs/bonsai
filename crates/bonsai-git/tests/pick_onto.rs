//! Copying commits onto a branch without switching to it.

use std::path::Path;

use bonsai_git::{Git, PickedOnto, RebasedElsewhere, Repository};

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

#[test]
fn rebases_a_branch_that_isnt_checked_out() {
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
    run(root, &["checkout", "-q", "-b", "feature"]);
    commit(root, "f", "feature\n", "Add f");
    commit(root, "shared", "same\n", "Add shared");
    commit(root, "merge-me", "x\n", "Side");
    run(root, &["checkout", "-q", "main"]);
    commit(root, "shared", "same\n", "Add shared on main");
    commit(root, "m", "main\n", "Add m");
    std::fs::write(root.join("a"), "dirty\n").unwrap();

    // Already on main's tip: nothing moves.
    run(root, &["branch", "fresh", "main"]);
    assert_eq!(
        repository.rebase_elsewhere("fresh", "main").unwrap(),
        RebasedElsewhere::UpToDate
    );
    assert!(
        repository.rebase_elsewhere("main", "feature").is_err(),
        "checked out"
    );

    let done = repository.rebase_elsewhere("feature", "main").unwrap();
    // "Add shared" is already on main.
    assert_eq!(
        done,
        RebasedElsewhere::Done {
            copied: 2,
            skipped: 1
        }
    );
    assert_eq!(
        run(root, &["log", "--format=%s", "main..feature"]),
        "Side\nAdd f"
    );
    assert_eq!(
        run(root, &["merge-base", "main", "feature"]),
        run(root, &["rev-parse", "main"])
    );
    assert_eq!(run(root, &["rev-parse", "--abbrev-ref", "HEAD"]), "main");
    assert_eq!(std::fs::read_to_string(root.join("a")).unwrap(), "dirty\n");
    assert!(run(root, &["reflog", "-1", "feature"]).contains("rebase"));

    // A conflicting rebase leaves the branch where it was.
    run(root, &["branch", "clash", "main~2"]);
    run(root, &["checkout", "-q", "clash"]);
    commit(root, "m", "other\n", "Other m");
    run(root, &["checkout", "-q", "main"]);
    let before = run(root, &["rev-parse", "clash"]);
    match repository.rebase_elsewhere("clash", "main").unwrap() {
        RebasedElsewhere::Conflicts { files, summary, .. } => {
            assert_eq!(files, ["m"]);
            assert_eq!(summary, "Other m");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(run(root, &["rev-parse", "clash"]), before);

    // A commit that was empty to begin with stays, as in git rebase.
    run(root, &["branch", "notes", "main~1"]);
    run(root, &["checkout", "-q", "notes"]);
    run(
        root,
        &["commit", "-q", "--allow-empty", "-m", "Empty marker"],
    );
    run(root, &["checkout", "-q", "main"]);
    assert_eq!(
        repository.rebase_elsewhere("notes", "main").unwrap(),
        RebasedElsewhere::Done {
            copied: 1,
            skipped: 0
        }
    );
    assert_eq!(
        run(root, &["log", "--format=%s", "main..notes"]),
        "Empty marker"
    );

    // Merges would be flattened, so those branches are refused.
    run(root, &["checkout", "-q", "-b", "merged", "main~2"]);
    run(root, &["merge", "-q", "--no-ff", "--no-edit", "clash"]);
    run(root, &["checkout", "-q", "main"]);
    let error = repository.rebase_elsewhere("merged", "main").unwrap_err();
    assert!(error.to_string().contains("merge commits"), "{error}");
}

#[test]
fn keeps_a_commit_made_empty_on_purpose() {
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
    run(root, &["commit", "-q", "--allow-empty", "-m", "Run CI"]);
    let empty = run(root, &["rev-parse", "HEAD"]);

    let done = repository.pick_onto("release", &[&empty]).unwrap();
    assert_eq!(
        done,
        PickedOnto::Done {
            copied: 1,
            skipped: 0
        }
    );
    assert_eq!(
        run(root, &["log", "-1", "--format=%s", "release"]),
        "Run CI"
    );
}

#[test]
fn rebasing_elsewhere_refuses_to_drop_a_commit_the_target_undid() {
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
    // The branch's only work.
    run(root, &["switch", "-q", "-c", "feature"]);
    commit(root, "feature.txt", "the feature\n", "Add the feature");
    let feature = run(root, &["rev-parse", "HEAD"]);
    // main took a copy of it early, then backed it out to wait for a release.
    run(root, &["switch", "-q", "main"]);
    commit(root, "b", "more\n", "Other work");
    run(root, &["cherry-pick", &feature]);
    run(root, &["revert", "--no-edit", "HEAD"]);
    assert!(!root.join("feature.txt").exists());

    // What a rebase here says it would lose: the preview marks the copy
    // as one main undid.
    run(root, &["switch", "-q", "feature"]);
    let preview = repository.rebase_preview("main", None).unwrap();
    assert_eq!(preview.changed_copies().count(), 1, "{preview:#?}");
    run(root, &["switch", "-q", "main"]);

    // Rebasing the branch from main, without switching to it, offers no
    // such choice.
    let refused = repository.rebase_elsewhere("feature", "main").unwrap_err();
    assert!(refused.to_string().contains("Add the feature"), "{refused}");
    assert_eq!(run(root, &["rev-parse", "feature"]), feature);
}

fn repo(root: &Path) -> Repository {
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    for (key, value) in [
        ("user.name", "Test"),
        ("user.email", "test@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(root, &["config", key, value]);
    }
    repository
}

/// main took both of the branch's commits, which build on each other, and
/// changed nothing since (as "Rebase and merge" on a server does).
#[test]
fn two_commits_the_target_has_unchanged_are_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = repo(root);
    commit(root, "a", "one\n", "start");
    run(root, &["switch", "-q", "-c", "feature"]);
    commit(root, "a", "two\n", "Second");
    commit(root, "a", "three\n", "Third");
    run(root, &["switch", "-q", "main"]);
    commit(root, "b", "more\n", "Other work");
    run(root, &["cherry-pick", "feature~1", "feature"]);
    run(root, &["switch", "-q", "feature"]);
    commit(root, "c", "new\n", "New work");
    run(root, &["switch", "-q", "main"]);
    assert_eq!(
        repository.rebase_elsewhere("feature", "main").unwrap(),
        RebasedElsewhere::Done {
            copied: 1,
            skipped: 2
        }
    );
}

/// main took the commit, then changed those lines again.
#[test]
fn a_copy_the_target_built_on_is_the_persons_choice() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = repo(root);
    commit(root, "a", "one\n", "start");
    run(root, &["switch", "-q", "-c", "feature"]);
    commit(root, "a", "two\n", "Second");
    commit(root, "c", "new\n", "New work");
    run(root, &["switch", "-q", "main"]);
    commit(root, "b", "more\n", "Other work");
    run(root, &["cherry-pick", "feature~1"]);
    commit(root, "a", "two and a half\n", "Polish");
    let before = run(root, &["rev-parse", "feature"]);
    assert!(repository.rebase_elsewhere("feature", "main").is_err());
    assert_eq!(run(root, &["rev-parse", "feature"]), before);
}

/// main took the commit, then moved the line it added.
#[test]
fn a_line_the_target_moved_isnt_added_twice() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = repo(root);
    commit(root, "a", "1\n2\n3\n4\n5\n6\n7\n8\n9\n", "start");
    run(root, &["switch", "-q", "-c", "feature"]);
    commit(
        root,
        "a",
        "1\n2\nadded\n3\n4\n5\n6\n7\n8\n9\n",
        "Add a line",
    );
    commit(root, "c", "new\n", "New work");
    run(root, &["switch", "-q", "main"]);
    commit(root, "b", "more\n", "Other work");
    run(root, &["cherry-pick", "feature~1"]);
    commit(root, "a", "1\n2\n3\n4\n5\n6\n7\nadded\n8\n9\n", "Move it");
    assert!(repository.rebase_elsewhere("feature", "main").is_err());
    let text = run(root, &["show", "feature:a"]);
    assert_eq!(text.matches("added").count(), 1, "{text}");
}

/// main took "Add f", which the branch then undid and did again.
#[test]
fn a_change_put_back_after_its_revert_stays() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = repo(root);
    commit(root, "a", "one\n", "start");
    run(root, &["switch", "-q", "-c", "feature"]);
    commit(root, "f", "work\n", "Add f");
    run(root, &["revert", "--no-edit", "HEAD"]);
    commit(root, "f", "work\n", "Add f again");
    run(root, &["switch", "-q", "main"]);
    commit(root, "b", "more\n", "Other work");
    run(root, &["cherry-pick", "feature~2"]);
    repository.rebase_elsewhere("feature", "main").unwrap();
    assert_eq!(run(root, &["show", "feature:f"]).trim(), "work");
}

#[test]
fn an_empty_commit_isnt_a_copy_of_another() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = repo(root);
    commit(root, "a", "one\n", "start");
    run(root, &["switch", "-q", "-c", "feature"]);
    commit(root, "f", "work\n", "Add f");
    run(
        root,
        &["commit", "-q", "--allow-empty", "-m", "Release notes"],
    );
    run(root, &["switch", "-q", "main"]);
    run(
        root,
        &["commit", "-q", "--allow-empty", "-m", "Run CI again"],
    );
    assert_eq!(
        repository.rebase_elsewhere("feature", "main").unwrap(),
        RebasedElsewhere::Done {
            copied: 2,
            skipped: 0
        }
    );
}

#[test]
fn says_when_a_branch_shares_no_history() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = repo(root);
    commit(root, "a", "one\n", "start");
    run(root, &["switch", "-q", "--orphan", "feature"]);
    commit(root, "a", "one\n", "start again");
    run(root, &["switch", "-q", "main"]);
    let refused = repository
        .rebase_elsewhere("feature", "main")
        .unwrap_err()
        .to_string();
    assert!(refused.contains("shares no history"), "{refused}");
}

/// main has both copies, and the branch a commit of its own before them.
#[test]
fn copies_after_an_unrelated_commit_are_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = repo(root);
    commit(root, "a", "one\n", "start");
    run(root, &["switch", "-q", "-c", "feature"]);
    commit(root, "mine", "new\n", "Mine");
    commit(root, "a", "two\n", "Second");
    commit(root, "a", "three\n", "Third");
    run(root, &["switch", "-q", "main"]);
    commit(root, "b", "more\n", "Other work");
    run(root, &["cherry-pick", "feature~1", "feature"]);
    assert_eq!(
        repository.rebase_elsewhere("feature", "main").unwrap(),
        RebasedElsewhere::Done {
            copied: 1,
            skipped: 2
        }
    );
}

/// As a rebase does with the branch checked out.
#[test]
fn rebasing_elsewhere_carries_notes_that_follow_rewrites() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = repo(root);
    run(root, &["config", "notes.rewriteRef", "refs/notes/commits"]);
    commit(root, "a", "one\n", "start");
    run(root, &["switch", "-q", "-c", "feature"]);
    commit(root, "mine", "new\n", "Mine");
    run(root, &["notes", "add", "-m", "Reviewed by Grace"]);
    run(root, &["switch", "-q", "main"]);
    commit(root, "b", "more\n", "Other work");
    repository.rebase_elsewhere("feature", "main").unwrap();
    let note = run(root, &["log", "-1", "--format=%N", "feature"]);
    assert_eq!(note.trim(), "Reviewed by Grace");
}

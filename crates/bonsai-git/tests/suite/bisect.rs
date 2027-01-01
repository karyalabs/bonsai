use std::path::Path;

use bonsai_git::{BisectGoal, BisectScope, BisectVerdict, Git, Repository};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str]) -> String {
    git()
        .run(&git().command(args.iter().copied()).cwd(path))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned()
}

/// Sixteen commits writing `value.txt`; commit 11 breaks it.
fn fixture() -> (tempfile::TempDir, Repository, Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    run(root, &["config", "user.name", "Ada Lovelace"]);
    run(root, &["config", "user.email", "ada@example.com"]);
    run(root, &["config", "commit.gpgsign", "false"]);
    let mut commits = Vec::new();
    for i in 1..=16 {
        let value = if i >= 11 { "broken" } else { "fine" };
        std::fs::write(root.join("value.txt"), format!("{value} {i}\n")).unwrap();
        run(root, &["add", "value.txt"]);
        run(root, &["commit", "-qm", &format!("Commit {i}")]);
        commits.push(run(root, &["rev-parse", "HEAD"]));
    }
    (dir, repository, commits)
}

fn is_broken(root: &Path) -> bool {
    std::fs::read_to_string(root.join("value.txt"))
        .unwrap()
        .starts_with("broken")
}

#[test]
fn finds_the_first_bad_commit_by_hand() {
    let (dir, repository, commits) = fixture();
    let root = dir.path();
    assert_eq!(repository.bisect_state().unwrap(), None);

    let mut state = repository.bisect_start("main", &[&commits[0]]).unwrap();
    assert_eq!(state.candidates, 15);
    assert_eq!(state.steps_left(), 4);
    let mut tests = 0;
    while state.found.is_none() {
        let verdict = if is_broken(root) {
            BisectVerdict::Bad
        } else {
            BisectVerdict::Good
        };
        state = repository.bisect_mark(verdict).unwrap();
        tests += 1;
        assert!(tests <= 5, "a bisect of 15 commits takes about 4 tests");
    }
    let found = state.found.unwrap();
    assert_eq!(found.oid.as_str(), commits[10]);
    assert_eq!(found.summary, "Commit 11");

    repository.bisect_reset().unwrap();
    assert_eq!(repository.bisect_state().unwrap(), None);
    assert_eq!(run(root, &["branch", "--show-current"]), "main");
}

#[test]
fn runs_a_command_at_each_step_and_skips() {
    let (dir, repository, commits) = fixture();
    let root = dir.path();
    repository
        .bisect_start(&commits[15], &[&commits[0]])
        .unwrap();
    let state = repository
        .bisect_mark_commit(&commits[12], BisectVerdict::Bad, BisectGoal::Bug)
        .unwrap();
    assert_eq!(
        state.bad.as_ref().map(|o| o.as_str().to_owned()),
        Some(commits[12].clone())
    );
    assert_eq!(state.candidates, 12);
    let state = repository.bisect_mark(BisectVerdict::Skip).unwrap();
    assert_eq!(state.skipped.len(), 1);

    let state = repository.bisect_run("! grep -q broken value.txt").unwrap();
    assert_eq!(state.found.unwrap().oid.as_str(), commits[10]);
    repository.bisect_reset().unwrap();
    assert!(!is_broken(root) || run(root, &["rev-parse", "HEAD"]) == commits[15]);
}

#[test]
fn refuses_to_start_during_another_bisect() {
    let (_dir, repository, commits) = fixture();
    repository.bisect_start("main", &[&commits[0]]).unwrap();
    let error = repository.bisect_start("main", &[&commits[0]]).unwrap_err();
    assert!(error.to_string().contains("bisect in progress"), "{error}");
}

#[test]
fn marking_commits_in_history_starts_a_bisect() {
    let (_dir, repository, commits) = fixture();
    let state = repository
        .bisect_mark_commit(&commits[15], BisectVerdict::Bad, BisectGoal::Bug)
        .unwrap();
    assert!(state.needs_more_marks());
    let state = repository
        .bisect_mark_commit(&commits[3], BisectVerdict::Good, BisectGoal::Bug)
        .unwrap();
    assert!(!state.needs_more_marks());
    assert_eq!(state.candidates, 12);
    let current = state.current.unwrap();
    assert!(commits[4..15].contains(&current.oid.as_str().to_owned()));
}

/// Here "fixed" means value.txt says broken, which commit 11 brings in: the
/// same history, searched the other way round.
#[test]
fn finds_the_commit_that_fixed_it() {
    let (dir, repository, commits) = fixture();
    let root = dir.path();
    repository
        .bisect_mark_commit(&commits[15], BisectVerdict::Bad, BisectGoal::Fix)
        .unwrap();
    let state = repository
        .bisect_mark_commit(&commits[0], BisectVerdict::Good, BisectGoal::Fix)
        .unwrap();
    assert_eq!(state.goal, BisectGoal::Fix);
    assert_eq!(state.candidates, 15);
    assert_eq!(state.good.len(), 1);

    // Marking by hand uses the same terms.
    let verdict = if is_broken(root) {
        BisectVerdict::Bad
    } else {
        BisectVerdict::Good
    };
    repository.bisect_mark(verdict).unwrap();

    // The command passes on fixed commits.
    let state = repository.bisect_run("grep -q broken value.txt").unwrap();
    let found = state.found.unwrap();
    assert_eq!(found.oid.as_str(), commits[10]);

    // A search for a bad commit can't mix in.
    let error = repository
        .bisect_mark_commit(&commits[3], BisectVerdict::Good, BisectGoal::Bug)
        .unwrap_err();
    assert!(error.to_string().contains("fixed it"), "{error}");
}

#[test]
fn a_fix_search_stops_when_its_command_cant_run() {
    let (_dir, repository, commits) = fixture();
    repository
        .bisect_mark_commit(&commits[15], BisectVerdict::Bad, BisectGoal::Fix)
        .unwrap();
    repository
        .bisect_mark_commit(&commits[0], BisectVerdict::Good, BisectGoal::Fix)
        .unwrap();
    assert!(repository.bisect_run("no-such-command-here").is_err());
    // A command that breaks out of a wrapper doesn't skip the check either.
    let state = repository
        .bisect_run("true ); exit 0; ( grep -q broken value.txt")
        .unwrap_or_default();
    assert_ne!(
        state.found.map(|f| f.oid.as_str().to_owned()),
        Some(commits[1].clone())
    );
}

#[test]
fn marks_a_bisect_started_elsewhere_with_its_own_terms() {
    let (dir, repository, commits) = fixture();
    run(
        dir.path(),
        &["bisect", "start", "--term-old=fast", "--term-new=slow"],
    );
    repository
        .bisect_mark_commit(&commits[15], BisectVerdict::Bad, BisectGoal::Bug)
        .unwrap();
    let state = repository
        .bisect_mark_commit(&commits[0], BisectVerdict::Good, BisectGoal::Bug)
        .unwrap();
    assert_eq!(state.good.len(), 1);
    assert_eq!(state.candidates, 15);
    assert!(!state.needs_more_marks());
}

#[test]
fn bisects_along_first_parents_and_only_commits_touching_paths() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    run(root, &["config", "user.name", "Ada Lovelace"]);
    run(root, &["config", "user.email", "ada@example.com"]);
    run(root, &["config", "commit.gpgsign", "false"]);
    let commit = |file: &str, text: &str, message: &str| {
        std::fs::write(root.join(file), text).unwrap();
        run(root, &["add", file]);
        run(root, &["commit", "-qm", message]);
        run(root, &["rev-parse", "HEAD"])
    };
    let base = commit("value.txt", "fine\n", "base");
    commit("notes.txt", "1\n", "notes 1");
    // A side branch of three commits, merged back: the merge is what a
    // first-parent bisect can blame.
    run(root, &["switch", "-qc", "side"]);
    commit("value.txt", "fine still\n", "side 1");
    commit("value.txt", "broken\n", "side 2");
    commit("notes.txt", "side\n", "side 3");
    run(root, &["switch", "-q", "main"]);
    run(
        root,
        &["merge", "-q", "--no-ff", "-m", "Merge side", "side"],
    );
    let merge = run(root, &["rev-parse", "HEAD"]);
    commit("notes.txt", "2\n", "notes 2");

    let scope = BisectScope {
        first_parent: true,
        paths: Vec::new(),
    };
    repository
        .bisect_mark_commit_in("main", BisectVerdict::Bad, BisectGoal::Bug, &scope)
        .unwrap();
    let mut state = repository
        .bisect_mark_commit_in(&base, BisectVerdict::Good, BisectGoal::Bug, &scope)
        .unwrap();
    assert!(state.scope.first_parent);
    // notes 1, the merge and notes 2: the side commits aren't candidates.
    assert_eq!(state.candidates, 3);
    while state.found.is_none() {
        let broken = std::fs::read_to_string(root.join("value.txt"))
            .unwrap()
            .starts_with("broken");
        state = repository
            .bisect_mark(if broken {
                BisectVerdict::Bad
            } else {
                BisectVerdict::Good
            })
            .unwrap();
    }
    assert_eq!(state.found.unwrap().oid.as_str(), merge);
    repository.bisect_reset().unwrap();

    let scope = BisectScope {
        first_parent: false,
        paths: vec!["value.txt".into()],
    };
    repository
        .bisect_mark_commit_in("main", BisectVerdict::Bad, BisectGoal::Bug, &scope)
        .unwrap();
    let state = repository
        .bisect_mark_commit_in(&base, BisectVerdict::Good, BisectGoal::Bug, &scope)
        .unwrap();
    assert_eq!(state.scope.paths, [std::path::PathBuf::from("value.txt")]);
    // Only side 1 and side 2 touch value.txt.
    assert_eq!(state.candidates, 2);
    repository.bisect_reset().unwrap();
}

#[test]
fn a_path_bisect_follows_the_file_back_through_renames() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    run(root, &["config", "user.name", "Ada Lovelace"]);
    run(root, &["config", "user.email", "ada@example.com"]);
    run(root, &["config", "commit.gpgsign", "false"]);
    let write = |file: &str, text: &str, message: &str| {
        std::fs::write(root.join(file), text).unwrap();
        run(root, &["add", "-A"]);
        run(root, &["commit", "-qm", message]);
        run(root, &["rev-parse", "HEAD"])
    };
    let body = |n: u32| format!("{}value {n}\n", "a line long enough to track\n".repeat(8));
    let base = write("old.txt", &body(1), "base");
    let broke = write("old.txt", &body(2).replace("value 2", "broken"), "break it");
    run(root, &["mv", "old.txt", "new.txt"]);
    run(root, &["commit", "-qm", "rename"]);
    write(
        "new.txt",
        &body(3).replace("value 3", "broken still"),
        "later",
    );

    let scope = BisectScope {
        first_parent: false,
        paths: vec!["new.txt".into()],
    };
    repository
        .bisect_mark_commit_in("main", BisectVerdict::Bad, BisectGoal::Bug, &scope)
        .unwrap();
    let mut state = repository
        .bisect_mark_commit_in(&base, BisectVerdict::Good, BisectGoal::Bug, &scope)
        .unwrap();
    assert_eq!(
        state.scope.paths,
        [std::path::PathBuf::from("new.txt"), "old.txt".into()]
    );
    while state.found.is_none() {
        let broken = ["new.txt", "old.txt"]
            .iter()
            .any(|f| std::fs::read_to_string(root.join(f)).is_ok_and(|t| t.contains("broken")));
        state = repository
            .bisect_mark(if broken {
                BisectVerdict::Bad
            } else {
                BisectVerdict::Good
            })
            .unwrap();
    }
    assert_eq!(state.found.unwrap().oid.as_str(), broke);
    repository.bisect_reset().unwrap();
}

#[test]
fn takes_back_a_wrong_mark() {
    let (dir, repository, commits) = fixture();
    let root = dir.path();
    let state = repository.bisect_start("main", &[&commits[0]]).unwrap();
    assert_eq!(state.last_mark, None, "marks given at the start stay");
    let first = state.current.clone().unwrap();
    // The wrong answer for the commit being tested.
    let wrong = if is_broken(root) {
        BisectVerdict::Good
    } else {
        BisectVerdict::Bad
    };
    let state = repository.bisect_mark(wrong).unwrap();
    let mark = state.last_mark.clone().unwrap();
    assert_eq!(mark.oid, first.oid);
    assert_eq!(
        mark.term,
        if wrong == BisectVerdict::Good {
            "good"
        } else {
            "bad"
        }
    );

    let state = repository.bisect_undo_mark().unwrap();

    assert_eq!(state.last_mark, None);
    assert_eq!(
        state.current,
        Some(first),
        "Git picks the same commit again"
    );
    assert_eq!(state.candidates, 15);
    assert!(repository.bisect_undo_mark().is_err());

    // The search then finds the right commit.
    let mut state = state;
    while state.found.is_none() {
        let verdict = if is_broken(root) {
            BisectVerdict::Bad
        } else {
            BisectVerdict::Good
        };
        state = repository.bisect_mark(verdict).unwrap();
    }
    assert_eq!(state.found.unwrap().oid.as_str(), commits[10]);
    // Even once found, the last mark can be taken back.
    assert!(
        repository
            .bisect_state()
            .unwrap()
            .unwrap()
            .last_mark
            .is_some()
    );
}

#[test]
fn taking_back_a_mark_keeps_the_terms_and_scope() {
    let (_dir, repository, commits) = fixture();
    repository
        .bisect_mark_commit_in(
            &commits[15],
            BisectVerdict::Bad,
            BisectGoal::Fix,
            &BisectScope {
                first_parent: true,
                paths: vec!["value.txt".into()],
            },
        )
        .unwrap();
    repository
        .bisect_mark_commit(&commits[0], BisectVerdict::Good, BisectGoal::Fix)
        .unwrap();
    let state = repository.bisect_undo_mark().unwrap();
    assert_eq!(state.goal, BisectGoal::Fix);
    assert!(state.scope.first_parent);
    assert_eq!(state.good.len(), 0);
    assert!(state.bad.is_some());
}

#[test]
fn taking_back_a_mark_keeps_the_range_when_the_branch_moves() {
    let (dir, repository, commits) = fixture();
    let root = dir.path();
    repository.bisect_start("main", &[&commits[0]]).unwrap();
    let verdict = if is_broken(root) {
        BisectVerdict::Bad
    } else {
        BisectVerdict::Good
    };
    repository.bisect_mark(verdict).unwrap();
    // main moves back while bisecting.
    run(root, &["update-ref", "refs/heads/main", &commits[3]]);

    let state = repository.bisect_undo_mark().unwrap();

    assert_eq!(state.bad.unwrap().as_str(), commits[15]);
    assert_eq!(state.candidates, 15);
}

#[test]
fn a_failed_take_back_keeps_the_bisect() {
    let (dir, repository, commits) = fixture();
    let root = dir.path();
    repository.bisect_start("main", &[&commits[0]]).unwrap();
    let verdict = if is_broken(root) {
        BisectVerdict::Bad
    } else {
        BisectVerdict::Good
    };
    let before = repository.bisect_mark(verdict).unwrap();
    // An edit Git won't carry back to main.
    std::fs::write(root.join("value.txt"), "edited\n").unwrap();

    assert!(repository.bisect_undo_mark().is_err());

    assert_eq!(repository.bisect_state().unwrap().unwrap(), before);
}

#[test]
fn moves_a_bisect_to_its_own_worktree_leaving_changes_alone() {
    let (dir, repository, commits) = fixture();
    let root = dir.path();
    let elsewhere = tempfile::tempdir().unwrap();
    let path = elsewhere.path().join("bisect");
    // Work in progress that a bisect's checkouts would get in the way of.
    std::fs::write(root.join("value.txt"), "half-done\n").unwrap();
    repository
        .bisect_mark_commit(&commits[15], BisectVerdict::Bad, BisectGoal::Bug)
        .unwrap();

    repository.move_bisect_to_worktree(&path).unwrap();
    assert_eq!(repository.bisect_state().unwrap(), None);
    assert_eq!(run(root, &["symbolic-ref", "--short", "HEAD"]), "main");
    assert_eq!(
        std::fs::read_to_string(root.join("value.txt")).unwrap(),
        "half-done\n"
    );

    let worktree = Repository::discover(&git(), &path).unwrap();
    assert_eq!(
        worktree.bisect_worktree_home().as_deref(),
        Some(repository.root())
    );
    assert_eq!(repository.bisect_worktree_home(), None);
    let state = worktree
        .bisect_mark_commit(&commits[0], BisectVerdict::Good, BisectGoal::Bug)
        .unwrap();
    assert_eq!(state.candidates, 15);
    // The checkouts happen there.
    assert_ne!(run(&path, &["rev-parse", "HEAD"]), commits[15]);
    assert_eq!(run(root, &["rev-parse", "HEAD"]), commits[15]);

    // Work of its own keeps it.
    std::fs::write(path.join("log.txt"), "test output\n").unwrap();
    let refused = repository.remove_bisect_worktree(&path).unwrap_err();
    assert!(refused.to_string().contains("log.txt"), "{refused}");
    std::fs::remove_file(path.join("log.txt")).unwrap();
    run(&path, &["commit", "-q", "--allow-empty", "-m", "A note"]);
    let refused = repository.remove_bisect_worktree(&path).unwrap_err();
    assert!(refused.to_string().contains("no branch has"), "{refused}");
    run(&path, &["switch", "-q", "-c", "note"]);

    // Done, it goes through the worktree it came from, bisect and all.
    repository.remove_bisect_worktree(&path).unwrap();
    assert!(!path.exists());

    // A folder that's taken gets a number.
    let free = repository.bisect_worktree_path();
    assert!(!free.exists());
    assert!(free.to_string_lossy().ends_with("-bisect"));
    std::fs::create_dir(&free).unwrap();
    let next = repository.bisect_worktree_path();
    std::fs::remove_dir(&free).unwrap();
    assert!(next.to_string_lossy().ends_with("-bisect-2"));
}

#[test]
fn leaves_a_bisect_where_it_was_when_it_cant_go_back() {
    let (dir, repository, commits) = fixture();
    let root = dir.path();
    let elsewhere = tempfile::tempdir().unwrap();
    let path = elsewhere.path().join("bisect");
    repository.bisect_start("main", &[&commits[0]]).unwrap();
    let testing = run(root, &["rev-parse", "HEAD"]);
    // A change to a file that differs where the bisect started: going
    // back would overwrite it.
    std::fs::write(root.join("value.txt"), "debugging\n").unwrap();

    assert!(repository.move_bisect_to_worktree(&path).is_err());
    assert!(!path.exists());
    assert!(repository.bisect_state().unwrap().is_some());
    assert_eq!(run(root, &["rev-parse", "HEAD"]), testing);
    assert_eq!(
        std::fs::read_to_string(root.join("value.txt")).unwrap(),
        "debugging\n"
    );
    assert_eq!(repository.worktrees().unwrap().len(), 1);
}

#[test]
fn removes_a_bisect_worktree_over_commits_no_branch_has() {
    let (dir, repository, commits) = fixture();
    let root = dir.path();
    let elsewhere = tempfile::tempdir().unwrap();
    let path = elsewhere.path().join("bisect");
    run(root, &["checkout", "-q", "--detach"]);
    run(root, &["branch", "-q", "-D", "main"]);
    repository.bisect_start("HEAD", &[&commits[0]]).unwrap();
    repository.move_bisect_to_worktree(&path).unwrap();
    // A file renamed while testing is listed by its new name.
    run(&path, &["mv", "value.txt", "renamed.txt"]);
    let refused = repository.remove_bisect_worktree(&path).unwrap_err();
    assert!(refused.to_string().contains("renamed.txt"), "{refused}");
    assert!(!refused.to_string().contains("and 1 more"), "{refused}");
    run(&path, &["mv", "renamed.txt", "value.txt"]);
    repository.remove_bisect_worktree(&path).unwrap();
    assert!(!path.exists());
}

/// A commit made in the bisect worktree (say, a fix to make a commit
/// testable) and then marked is held only by that worktree's own
/// `refs/bisect/*` and reflog, which go with the worktree.
#[test]
fn keeps_a_bisect_worktree_whose_marked_commit_no_branch_has() {
    let (dir, repository, commits) = fixture();
    let root = dir.path();
    let elsewhere = tempfile::tempdir().unwrap();
    let path = elsewhere.path().join("bisect");
    repository.bisect_start("main", &[&commits[0]]).unwrap();
    repository.move_bisect_to_worktree(&path).unwrap();
    let worktree = Repository::discover(&git(), &path).unwrap();

    std::fs::write(path.join("fix.txt"), "work done while testing\n").unwrap();
    run(&path, &["add", "fix.txt"]);
    run(&path, &["commit", "-qm", "Work done while testing"]);
    let work = run(&path, &["rev-parse", "HEAD"]);
    // Tested, marked: the bisect goes on to the next commit.
    worktree.bisect_mark(BisectVerdict::Bad).unwrap();
    assert_ne!(run(&path, &["rev-parse", "HEAD"]), work);
    assert_eq!(run(&path, &["status", "--porcelain"]), "");

    let removed = repository.remove_bisect_worktree(&path);
    let kept = run(root, &["rev-list", "--all", "--reflog"])
        .lines()
        .any(|oid| oid == work);
    assert!(
        removed.is_err() || kept,
        "the worktree was removed and nothing names commit {work} any more"
    );
    let refused = removed.unwrap_err().to_string();
    assert!(refused.contains("Work done while testing"), "{refused}");
    run(&path, &["branch", "kept", &work]);
    repository.remove_bisect_worktree(&path).unwrap();
    assert!(!path.exists());
}

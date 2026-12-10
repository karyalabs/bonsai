use std::path::{Path, PathBuf};

use bonsai_git::{
    ChangeKind, CherryPick, Git, InProgress, Integration, MergeMode, MergeOptions, OperationAction,
    Repository, ResetMode, Side,
};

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

fn subjects(root: &Path) -> Vec<String> {
    run(root, &["log", "--format=%s"])
        .lines()
        .map(str::to_owned)
        .collect()
}

/// main and topic both change a.txt.
fn diverged() -> (tempfile::TempDir, Repository) {
    let (dir, repository) = repo();
    let root = dir.path();
    run(root, &["switch", "-qc", "topic"]);
    commit(root, "a.txt", "topic\n", "topic edit");
    run(root, &["switch", "-q", "main"]);
    commit(root, "a.txt", "main\n", "main edit");
    (dir, repository)
}

fn conflicted(repository: &Repository) -> Vec<PathBuf> {
    repository
        .snapshot()
        .unwrap()
        .changes
        .into_iter()
        .filter(|c| matches!(c.kind, ChangeKind::Conflicted(_)))
        .map(|c| c.path)
        .collect()
}

#[test]
fn merges_fast_forward_and_with_a_merge_commit() {
    let (dir, repository) = repo();
    let root = dir.path();
    run(root, &["switch", "-qc", "topic"]);
    commit(root, "b.txt", "b\n", "topic work");
    run(root, &["switch", "-q", "main"]);

    assert_eq!(
        repository.merge("topic", MergeMode::NoFastForward).unwrap(),
        Integration::Completed
    );
    assert_eq!(subjects(root)[0], "Merge branch 'topic'");
    run(root, &["reset", "-q", "--hard", "HEAD~1"]);
    assert_eq!(
        repository
            .merge("topic", MergeMode::FastForwardOnly)
            .unwrap(),
        Integration::Completed
    );
    assert_eq!(subjects(root)[0], "topic work");

    let (dir, repository) = diverged();
    assert!(
        repository
            .merge("topic", MergeMode::FastForwardOnly)
            .is_err()
    );
    assert_eq!(repository.in_progress(), None);
    let _ = dir;
}

#[test]
fn squash_merges_stage_the_changes_with_a_prepared_message() {
    let (dir, repository) = repo();
    let root = dir.path();
    run(root, &["switch", "-qc", "topic"]);
    commit(root, "b.txt", "b\n", "topic work");
    commit(root, "c.txt", "c\n", "more topic work");
    run(root, &["switch", "-q", "main"]);
    assert_eq!(repository.prepared_message(), None);

    assert_eq!(
        repository.merge("topic", MergeMode::Squash).unwrap(),
        Integration::Completed
    );
    // Nothing is committed or recorded as a merge; the changes are staged.
    assert_eq!(subjects(root), ["base"]);
    assert_eq!(repository.in_progress(), None);
    assert_eq!(
        run(root, &["diff", "--cached", "--name-only"]),
        "b.txt\nc.txt\n"
    );
    let message = repository.prepared_message().unwrap();
    assert!(message.contains("topic work") && message.contains("more topic work"));
    repository.commit("Add the topic", false).unwrap();
    assert_eq!(subjects(root), ["Add the topic", "base"]);
    assert_eq!(repository.prepared_message(), None);

    // A conflict leaves markers to resolve, though no merge is in progress.
    let (dir, repository) = diverged();
    assert_eq!(
        repository.merge("topic", MergeMode::Squash).unwrap(),
        Integration::Conflicts
    );
    assert_eq!(conflicted(&repository), [PathBuf::from("a.txt")]);
    assert!(
        repository
            .prepared_message()
            .is_some_and(|m| m.contains("topic edit"))
    );
    let _ = dir;
}

#[test]
fn a_conflicted_merge_resolves_with_a_side_and_continues() {
    let (dir, repository) = diverged();
    let root = dir.path();
    assert_eq!(
        repository.merge("topic", MergeMode::Default).unwrap(),
        Integration::Conflicts
    );
    assert_eq!(repository.in_progress(), Some(InProgress::Merge));
    assert_eq!(conflicted(&repository), [PathBuf::from("a.txt")]);

    repository
        .resolve_with(&[PathBuf::from("a.txt")], Side::Theirs)
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "topic\n"
    );
    assert_eq!(conflicted(&repository), [] as [std::path::PathBuf; 0]);
    assert_eq!(
        repository
            .resolve_operation(OperationAction::Continue)
            .unwrap(),
        Integration::Completed
    );
    assert_eq!(repository.in_progress(), None);
    assert_eq!(subjects(root)[0], "Merge branch 'topic'");
}

#[test]
fn a_conflicted_rebase_aborts_or_continues() {
    let (dir, repository) = diverged();
    let root = dir.path();
    run(root, &["switch", "-q", "topic"]);
    let before = run(root, &["rev-parse", "HEAD"]);
    assert_eq!(repository.rebase("main").unwrap(), Integration::Conflicts);
    assert_eq!(repository.in_progress(), Some(InProgress::Rebase));
    repository
        .resolve_operation(OperationAction::Abort)
        .unwrap();
    assert_eq!(repository.in_progress(), None);
    assert_eq!(run(root, &["rev-parse", "HEAD"]), before);

    assert_eq!(repository.rebase("main").unwrap(), Integration::Conflicts);
    std::fs::write(root.join("a.txt"), "both\n").unwrap();
    repository.mark_resolved(&[PathBuf::from("a.txt")]).unwrap();
    assert_eq!(
        repository
            .resolve_operation(OperationAction::Continue)
            .unwrap(),
        Integration::Completed
    );
    assert_eq!(subjects(root), ["topic edit", "main edit", "base"]);
    assert_eq!(
        Side::Ours.label(Some(InProgress::Rebase)),
        "Keep Upstream Version"
    );
}

#[test]
fn cherry_picks_reverts_and_resets() {
    let (dir, repository) = repo();
    let root = dir.path();
    run(root, &["switch", "-qc", "topic"]);
    commit(root, "b.txt", "b\n", "add b");
    let picked = run(root, &["rev-parse", "HEAD"]);
    run(root, &["switch", "-q", "main"]);
    assert_eq!(
        repository.cherry_pick(&[picked.trim()]).unwrap(),
        Integration::Completed
    );
    assert!(root.join("b.txt").exists());
    let head = run(root, &["rev-parse", "HEAD"]);
    assert_eq!(
        repository.revert(head.trim()).unwrap(),
        Integration::Completed
    );
    assert!(!root.join("b.txt").exists());
    assert!(subjects(root)[0].starts_with("Revert \"add b\""));

    repository.reset("HEAD~1", ResetMode::Soft).unwrap();
    assert_eq!(subjects(root)[0], "add b");
    assert!(
        !root.join("b.txt").exists(),
        "soft reset keeps the work tree"
    );
    repository.reset("HEAD", ResetMode::Hard).unwrap();
    assert!(root.join("b.txt").exists());
    repository.reset("HEAD~1", ResetMode::Mixed).unwrap();
    assert_eq!(subjects(root), ["base"]);
    assert!(root.join("b.txt").exists());

    // A conflicting cherry-pick can be skipped.
    run(root, &["switch", "-qc", "other", "main"]);
    std::fs::remove_file(root.join("b.txt")).unwrap();
    commit(root, "a.txt", "other\n", "other edit");
    let other = run(root, &["rev-parse", "HEAD"]);
    run(root, &["switch", "-q", "main"]);
    commit(root, "a.txt", "main again\n", "main again");
    assert_eq!(
        repository.cherry_pick(&[other.trim()]).unwrap(),
        Integration::Conflicts
    );
    assert_eq!(repository.in_progress(), Some(InProgress::CherryPick));
    repository.resolve_operation(OperationAction::Skip).unwrap();
    assert_eq!(repository.in_progress(), None);
    assert_eq!(subjects(root)[0], "main again");
}

#[test]
fn reverts_and_cherry_picks_merge_commits() {
    let (dir, repository) = repo();
    let root = dir.path();
    run(root, &["switch", "-qc", "topic"]);
    commit(root, "b.txt", "b\n", "add b");
    commit(root, "c.txt", "c\n", "add c");
    run(root, &["switch", "-q", "main"]);
    commit(root, "d.txt", "d\n", "add d");
    run(
        root,
        &["merge", "-q", "--no-ff", "-m", "Merge topic", "topic"],
    );
    let merge = run(root, &["rev-parse", "HEAD"]).trim().to_owned();
    assert_eq!(
        repository.revert_merge(&merge).unwrap(),
        Integration::Completed
    );
    assert!(!root.join("b.txt").exists());
    assert!(!root.join("c.txt").exists());
    assert!(root.join("d.txt").exists(), "main's own change stays");

    // The merge's changes land on another branch as one commit.
    run(root, &["switch", "-qc", "other", "HEAD~2"]);
    assert!(!root.join("b.txt").exists());
    assert_eq!(
        repository.cherry_pick_merge(&merge).unwrap(),
        Integration::Completed
    );
    assert!(root.join("b.txt").exists());
    assert!(root.join("c.txt").exists());
    assert_eq!(subjects(root)[0], "Merge topic");
}

#[test]
fn cherry_picks_and_reverts_several_commits() {
    let (dir, repository) = repo();
    let root = dir.path();
    run(root, &["switch", "-qc", "topic"]);
    commit(root, "b.txt", "b\n", "add b");
    commit(root, "b.txt", "b2\n", "edit b");
    let picks: Vec<String> = run(root, &["rev-list", "--reverse", "main..topic"])
        .lines()
        .map(str::to_owned)
        .collect();
    run(root, &["switch", "-q", "main"]);
    let oldest_first: Vec<&str> = picks.iter().map(String::as_str).collect();
    assert_eq!(
        repository.cherry_pick(&oldest_first).unwrap(),
        Integration::Completed
    );
    assert_eq!(subjects(root), ["edit b", "add b", "base"]);

    // Newest first, so the second revert applies on top of the first.
    let newest_first: Vec<String> = run(root, &["rev-list", "-2", "HEAD"])
        .lines()
        .map(str::to_owned)
        .collect();
    let newest_first: Vec<&str> = newest_first.iter().map(String::as_str).collect();
    assert_eq!(
        repository.revert_commits(&newest_first).unwrap(),
        Integration::Completed
    );
    assert!(!root.join("b.txt").exists());
    assert_eq!(subjects(root).len(), 5);
}

#[test]
fn moves_a_branchs_own_commits_onto_another_branch() {
    let (dir, repository) = repo();
    let root = dir.path();
    // feature was started from topic by mistake; only its last two commits
    // are its own.
    run(root, &["switch", "-qc", "topic"]);
    commit(root, "t.txt", "topic\n", "topic work");
    run(root, &["switch", "-qc", "feature"]);
    commit(root, "f.txt", "one\n", "feature one");
    commit(root, "f.txt", "two\n", "feature two");
    // A tag named like the target must not win over the branch.
    run(root, &["tag", "main", "topic"]);
    std::fs::write(root.join("f.txt"), "dirty\n").unwrap();
    let first = run(root, &["rev-parse", "HEAD~1"]).trim().to_owned();

    let result = repository
        .move_commits_onto(&first, "refs/heads/main")
        .unwrap();

    assert_eq!(result, Integration::Completed);
    assert_eq!(subjects(root), ["feature two", "feature one", "base"]);
    assert!(!root.join("t.txt").exists());
    assert_eq!(
        std::fs::read_to_string(root.join("f.txt")).unwrap(),
        "dirty\n",
        "uncommitted changes come back"
    );
    assert_eq!(run(root, &["branch", "--show-current"]).trim(), "feature");
}

#[test]
fn refuses_to_move_commits_off_the_branch_or_across_a_merge() {
    let (dir, repository) = repo();
    let root = dir.path();
    run(root, &["switch", "-qc", "side"]);
    commit(root, "s.txt", "side\n", "side work");
    let side = run(root, &["rev-parse", "HEAD"]).trim().to_owned();
    run(root, &["switch", "-qc", "other", "main"]);
    run(root, &["switch", "-q", "main"]);
    commit(root, "m.txt", "m\n", "main work");
    let main_work = run(root, &["rev-parse", "HEAD"]).trim().to_owned();
    run(
        root,
        &["merge", "-q", "--no-ff", "-m", "merge side", "side"],
    );
    let base = run(root, &["rev-parse", "main~2"]).trim().to_owned();
    let before = run(root, &["rev-parse", "HEAD"]);

    for first in [&main_work, &side] {
        assert!(matches!(
            repository.move_commits_onto(first, "refs/heads/other"),
            Err(bonsai_git::Error::Refused(_))
        ));
    }
    run(root, &["switch", "-q", "other"]);
    assert!(matches!(
        repository.move_commits_onto(&side, "refs/heads/main"),
        Err(bonsai_git::Error::Refused(_))
    ));
    assert!(matches!(
        repository.move_commits_onto(&base, "refs/heads/main"),
        Err(bonsai_git::Error::Refused(_))
    ));
    run(root, &["switch", "-q", "main"]);
    assert_eq!(run(root, &["rev-parse", "HEAD"]), before);
}

#[test]
fn signs_commits_from_one_on() {
    let (dir, repository) = repo();
    let root = dir.path();
    commit(root, "a.txt", "one\n", "one");
    commit(root, "a.txt", "two\n", "two");
    commit(root, "a.txt", "three\n", "three");
    let key = root.join(".git").join("test-key");
    let made = std::process::Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "test", "-f"])
        .arg(&key)
        .status();
    if !made.is_ok_and(|s| s.success()) {
        eprintln!("ssh-keygen isn't available; skipping");
        return;
    }
    run(root, &["config", "gpg.format", "ssh"]);
    run(root, &["config", "user.signingkey", key.to_str().unwrap()]);
    std::fs::write(root.join("a.txt"), "dirty\n").unwrap();
    let first = run(root, &["rev-parse", "HEAD~1"]).trim().to_owned();

    let result = repository.sign_commits_from(&first).unwrap();

    assert_eq!(result, Integration::Completed);
    assert_eq!(subjects(root), ["three", "two", "one", "base"]);
    let signed = |rev: &str| run(root, &["cat-file", "commit", rev]).contains("\ngpgsig ");
    assert!(signed("HEAD") && signed("HEAD~1"));
    assert!(!signed("HEAD~2"), "earlier commits stay as they were");
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "dirty\n"
    );
}

#[test]
fn a_signing_failure_changes_nothing() {
    let (dir, repository) = repo();
    let root = dir.path();
    commit(root, "a.txt", "one\n", "one");
    commit(root, "a.txt", "two\n", "two");
    for (key, value) in [
        ("gpg.format", "openpgp"),
        ("gpg.program", "false"),
        ("gpg.ssh.program", "false"),
    ] {
        run(root, &["config", key, value]);
    }
    std::fs::write(root.join("a.txt"), "dirty\n").unwrap();
    let before = run(root, &["rev-parse", "HEAD"]);
    let first = run(root, &["rev-parse", "HEAD~1"]).trim().to_owned();

    let result = repository.sign_commits_from(&first);

    assert!(matches!(result, Err(bonsai_git::Error::Refused(_))));
    assert_eq!(run(root, &["rev-parse", "HEAD"]), before);
    assert_eq!(repository.in_progress(), None);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "dirty\n"
    );
}

#[test]
fn cherry_picks_with_a_note_or_without_committing() {
    let (dir, repository) = repo();
    let root = dir.path();
    run(root, &["switch", "-qc", "topic"]);
    commit(root, "b.txt", "b\n", "add b");
    commit(root, "c.txt", "c\n", "add c");
    let b = run(root, &["rev-parse", "HEAD~1"]).trim().to_owned();
    let c = run(root, &["rev-parse", "HEAD"]).trim().to_owned();
    run(root, &["switch", "-q", "main"]);

    let noted = CherryPick {
        record_origin: true,
        ..CherryPick::default()
    };
    assert_eq!(
        repository.cherry_pick_with(&[&b], noted).unwrap(),
        Integration::Completed
    );
    let message = run(root, &["log", "-1", "--format=%B"]);
    assert!(
        message.contains(&format!("(cherry picked from commit {b})")),
        "{message}"
    );

    let staged = CherryPick {
        no_commit: true,
        ..CherryPick::default()
    };
    let head = run(root, &["rev-parse", "HEAD"]);
    assert_eq!(
        repository.cherry_pick_with(&[&c], staged).unwrap(),
        Integration::Completed
    );
    assert_eq!(run(root, &["rev-parse", "HEAD"]), head, "no commit is made");
    assert_eq!(run(root, &["diff", "--cached", "--name-only"]), "c.txt\n");
    assert_eq!(repository.in_progress(), None);

    // Applying again finds nothing new, and staged work is kept apart.
    assert!(repository.cherry_pick_with(&[&c], staged).is_err());
    run(root, &["reset", "-q", "--hard"]);
    assert!(repository.cherry_pick_with(&[&c], staged).is_ok());
    assert!(
        repository.cherry_pick_with(&[&b], staged).is_err(),
        "c is staged"
    );
    // A conflict leaves the conflicted file to resolve, not an error.
    run(root, &["reset", "-q", "--hard"]);
    run(root, &["switch", "-q", "topic"]);
    commit(root, "a.txt", "topic\n", "topic a");
    let a = run(root, &["rev-parse", "HEAD"]).trim().to_owned();
    run(root, &["switch", "-q", "main"]);
    commit(root, "a.txt", "main\n", "main a");
    assert_eq!(
        repository.cherry_pick_with(&[&a], staged).unwrap(),
        Integration::Conflicts
    );
    assert_eq!(
        run(root, &["diff", "--name-only", "--diff-filter=U"]),
        "a.txt\n"
    );
    assert!(
        repository.cherry_pick_with(&[&c], staged).is_err(),
        "refused while conflicts remain"
    );

    // Several commits stop at the first conflict with nothing in progress.
    run(root, &["reset", "-q", "--hard"]);
    let error = repository
        .cherry_pick_with(&[&a, &c], staged)
        .unwrap_err()
        .to_string();
    assert!(error.contains("1 commit after it"), "{error}");
    assert!(!root.join(".git/sequencer").exists());
    assert_eq!(repository.in_progress(), None);
}

#[test]
fn rebase_keeps_merged_branches_but_drops_catching_up() {
    let (dir, repository) = repo();
    let root = dir.path();
    // topic has a sub-branch merged into it.
    run(root, &["switch", "-qc", "topic"]);
    commit(root, "t.txt", "t\n", "topic one");
    run(root, &["switch", "-qc", "sub"]);
    commit(root, "s.txt", "s\n", "sub work");
    run(root, &["switch", "-q", "topic"]);
    run(root, &["merge", "-q", "--no-ff", "--no-edit", "sub"]);
    commit(root, "t.txt", "t2\n", "topic two");
    run(root, &["switch", "-q", "main"]);
    commit(root, "m.txt", "m\n", "main moves");
    run(root, &["switch", "-q", "topic"]);

    let merges = repository.branch_merges("main").unwrap();
    assert_eq!(
        merges,
        bonsai_git::BranchMerges {
            branches: 1,
            catching_up: 0,
            from_fork_point: true,
        }
    );
    assert!(merges.keep_by_default());
    assert_eq!(repository.rebase("main").unwrap(), Integration::Completed);
    assert_eq!(
        run(root, &["rev-list", "--merges", "--count", "main..HEAD"]).trim(),
        "1"
    );
    assert_eq!(
        run(root, &["merge-base", "HEAD", "main"]),
        run(root, &["rev-parse", "main"])
    );

    // Merging main in only catches up, so a rebase flattens as Git does.
    run(root, &["switch", "-q", "main"]);
    commit(root, "m.txt", "m2\n", "main again");
    run(root, &["switch", "-q", "topic"]);
    run(root, &["merge", "-q", "--no-edit", "main"]);
    run(root, &["switch", "-q", "main"]);
    commit(root, "m.txt", "m3\n", "main third");
    run(root, &["switch", "-q", "topic"]);
    let merges = repository.branch_merges("main").unwrap();
    assert_eq!(
        merges,
        bonsai_git::BranchMerges {
            branches: 1,
            catching_up: 1,
            from_fork_point: false,
        }
    );
    assert!(!merges.keep_by_default());
    // Flattening means flattening, whatever the config says.
    run(root, &["config", "rebase.rebaseMerges", "true"]);
    assert_eq!(
        repository.rebase_keeping_merges("main", false).unwrap(),
        Integration::Completed
    );
    assert_eq!(
        run(root, &["rev-list", "--merges", "--count", "main..HEAD"]).trim(),
        "0"
    );
    assert!(subjects(root).contains(&"sub work".to_owned()));
}

#[test]
fn rebase_keeps_no_merges_that_would_strand_the_branch() {
    let (dir, repository) = repo();
    let root = dir.path();
    // topic forks at base; sub forks from a newer main and is merged in.
    run(root, &["switch", "-qc", "topic"]);
    commit(root, "t.txt", "t\n", "topic one");
    run(root, &["switch", "-q", "main"]);
    commit(root, "m.txt", "m\n", "main moves");
    run(root, &["switch", "-qc", "sub"]);
    commit(root, "s.txt", "s\n", "sub work");
    run(root, &["switch", "-q", "topic"]);
    run(root, &["merge", "-q", "--no-ff", "--no-edit", "sub"]);
    run(root, &["switch", "-q", "main"]);
    commit(root, "m.txt", "m2\n", "main again");
    run(root, &["switch", "-q", "topic"]);

    let merges = repository.branch_merges("main").unwrap();
    assert_eq!(merges.branches, 1);
    assert!(!merges.from_fork_point);
    assert!(!merges.keep_by_default());
    assert_eq!(repository.rebase("main").unwrap(), Integration::Completed);
    assert_eq!(
        run(root, &["merge-base", "HEAD", "main"]),
        run(root, &["rev-parse", "main"])
    );
}

#[test]
fn knows_when_a_rebase_stopped_at_a_merge() {
    let (dir, repository) = repo();
    let root = dir.path();
    // sub forks from base, so it stays put; its merge needed a resolution.
    run(root, &["switch", "-qc", "sub"]);
    commit(root, "x.txt", "sub\n", "sub edit");
    run(root, &["switch", "-qc", "topic", "main"]);
    commit(root, "x.txt", "topic\n", "topic edit");
    let _ = git().run(
        &git()
            .command(["merge", "-q", "--no-ff", "--no-edit", "sub"])
            .cwd(root),
    );
    commit(root, "x.txt", "both\n", "Merge sub");
    run(root, &["switch", "-q", "main"]);
    commit(root, "m.txt", "m\n", "main moves");
    run(root, &["switch", "-q", "topic"]);
    assert!(!repository.rebase_stopped_at_merge());
    assert_eq!(
        repository.rebase_keeping_merges("main", true).unwrap(),
        Integration::Conflicts
    );
    assert!(repository.rebase_stopped_at_merge());
    run(root, &["rebase", "--abort"]);
}

#[test]
fn cherry_pick_skips_commits_the_branch_already_has() {
    let (dir, repository) = repo();
    let root = dir.path();
    run(root, &["switch", "-qc", "topic"]);
    commit(root, "x.txt", "x\n", "add x");
    commit(root, "y.txt", "y\n", "add y");
    let x = run(root, &["rev-parse", "HEAD~1"]).trim().to_owned();
    let y = run(root, &["rev-parse", "HEAD"]).trim().to_owned();
    run(root, &["switch", "-q", "main"]);
    // main has x's change in another form.
    std::fs::write(root.join("x.txt"), "x\n").unwrap();
    std::fs::write(root.join("q.txt"), "q\n").unwrap();
    run(root, &["add", "--all"]);
    run(root, &["commit", "-qm", "add x and q"]);
    assert_eq!(
        repository.cherry_pick(&[&x, &y]).unwrap(),
        Integration::Completed
    );
    assert_eq!(repository.in_progress(), None);
    assert_eq!(subjects(root)[0], "add y");
}

#[test]
fn merges_several_branches_in_one_merge_commit() {
    let (dir, repository) = repo();
    let root = dir.path();
    for name in ["docs", "tests", "ci"] {
        run(root, &["switch", "-qc", name, "main"]);
        commit(root, &format!("{name}.txt"), name, &format!("Add {name}"));
    }
    run(root, &["switch", "-q", "main"]);
    commit(root, "main.txt", "main", "main moves on");

    let result = repository
        .merge_all(&["docs", "tests", "ci"], MergeMode::Default, false)
        .unwrap();

    assert_eq!(result, Integration::Completed);
    let parents = run(root, &["show", "-s", "--format=%P", "HEAD"]);
    assert_eq!(parents.split_whitespace().count(), 4, "main and all three");
    for name in ["docs", "tests", "ci", "main"] {
        assert!(root.join(format!("{name}.txt")).exists());
    }
    assert!(
        repository
            .merge_all(&["docs", "ci"], MergeMode::Squash, false)
            .is_err(),
        "several can't be squashed together"
    );
}

#[test]
fn stops_without_changes_when_several_branches_conflict() {
    let (dir, repository) = repo();
    let root = dir.path();
    for name in ["left", "right", "other"] {
        run(root, &["switch", "-qc", name, "main"]);
        if name == "other" {
            commit(root, "other.txt", name, name);
        } else {
            commit(root, "a.txt", name, name);
        }
    }
    run(root, &["switch", "-q", "main"]);
    commit(root, "main.txt", "main", "main moves on");
    let head = run(root, &["rev-parse", "HEAD"]);

    let error = repository
        .merge_all(&["left", "right", "other"], MergeMode::Default, false)
        .unwrap_err();

    assert_eq!(error.to_string(), bonsai_git::OCTOPUS_CONFLICT);
    assert_eq!(run(root, &["rev-parse", "HEAD"]), head);
    assert_eq!(run(root, &["status", "--porcelain"]), "");
    assert_eq!(repository.in_progress(), None);
}

#[test]
fn joins_unrelated_histories_only_when_asked() {
    let (dir, repository) = repo();
    let root = dir.path();
    run(root, &["switch", "-q", "--orphan", "imported"]);
    commit(
        root,
        "imported.txt",
        "imported",
        "Start the imported project",
    );
    run(root, &["switch", "-q", "main"]);

    let error = repository
        .merge("imported", MergeMode::Default)
        .unwrap_err();
    assert_eq!(error.to_string(), bonsai_git::UNRELATED_HISTORIES);
    assert!(!root.join("imported.txt").exists());

    let result = repository
        .merge_all(&["imported"], MergeMode::Default, true)
        .unwrap();
    assert_eq!(result, Integration::Completed);
    assert!(root.join("imported.txt").exists() && root.join("a.txt").exists());
    assert_eq!(
        run(root, &["show", "-s", "--format=%P", "HEAD"])
            .split_whitespace()
            .count(),
        2
    );
}

#[test]
fn leaves_nothing_half_done_when_several_branches_stop() {
    let (dir, repository) = repo();
    let root = dir.path();
    // Only the last branch conflicts: Git would stop with a merge in
    // progress; Bonsai puts it back and says to go one at a time.
    run(root, &["switch", "-qc", "docs", "main"]);
    commit(root, "docs.txt", "docs", "docs");
    run(root, &["switch", "-qc", "late", "main"]);
    commit(root, "a.txt", "late\n", "late");
    run(root, &["switch", "-q", "main"]);
    commit(root, "a.txt", "main\n", "main edit");
    let head = run(root, &["rev-parse", "HEAD"]);
    let error = repository
        .merge_all(&["docs", "late"], MergeMode::Default, false)
        .unwrap_err();
    assert_eq!(error.to_string(), bonsai_git::OCTOPUS_CONFLICT);
    assert_eq!(repository.in_progress(), None);
    assert_eq!(run(root, &["rev-parse", "HEAD"]), head);
    assert_eq!(run(root, &["status", "--porcelain"]), "");

    // An unrelated branch among several is refused up front, and named.
    run(root, &["switch", "-q", "--orphan", "imported"]);
    commit(root, "imported.txt", "imported", "imported");
    run(root, &["switch", "-q", "main"]);
    for unrelated in [false, true] {
        let error = repository
            .merge_all(&["docs", "imported"], MergeMode::Default, unrelated)
            .unwrap_err();
        assert_eq!(error.to_string(), bonsai_git::UNRELATED_IN_SEVERAL);
        assert_eq!(repository.in_progress(), None);
        assert_eq!(run(root, &["status", "--porcelain"]), "");
    }

    // Changes in the way aren't called a conflict.
    std::fs::write(root.join("main.txt"), "staged").unwrap();
    run(root, &["add", "main.txt"]);
    let error = repository
        .merge_all(&["docs", "late"], MergeMode::Default, false)
        .unwrap_err();
    assert_ne!(error.to_string(), bonsai_git::OCTOPUS_CONFLICT);
}

#[test]
fn settles_clashing_lines_with_a_side() {
    for (side, kept) in [(Side::Ours, "main\n"), (Side::Theirs, "topic\n")] {
        let (dir, repository) = diverged();
        let root = dir.path();
        commit(root, "b.txt", "from main\n", "main only");
        let options = MergeOptions {
            prefer: Some(side),
            ..MergeOptions::default()
        };
        assert_eq!(
            repository
                .merge_with(&["topic"], MergeMode::Default, false, options)
                .unwrap(),
            Integration::Completed
        );
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), kept);
        assert_eq!(
            std::fs::read_to_string(root.join("b.txt")).unwrap(),
            "from main\n"
        );
        assert_eq!(subjects(root)[0], "Merge branch 'topic'");
    }
}

#[test]
fn ignores_reindented_lines_when_asked() {
    let (dir, repository) = repo();
    let root = dir.path();
    commit(root, "a.txt", "fn x() {\n  one();\n  two();\n}\n", "code");
    run(root, &["switch", "-qc", "topic"]);
    commit(
        root,
        "a.txt",
        "fn x() {\n    one();\n    two();\n}\n",
        "reindent",
    );
    run(root, &["switch", "-q", "main"]);
    commit(
        root,
        "a.txt",
        "fn x() {\n  one();\n  three();\n}\n",
        "change",
    );

    assert_eq!(
        repository.merge("topic", MergeMode::Default).unwrap(),
        Integration::Conflicts
    );
    run(root, &["merge", "--abort"]);

    let options = MergeOptions {
        ignore_space: true,
        ..MergeOptions::default()
    };
    assert_eq!(
        repository
            .merge_with(&["topic"], MergeMode::Default, false, options)
            .unwrap(),
        Integration::Completed
    );
    assert!(
        std::fs::read_to_string(root.join("a.txt"))
            .unwrap()
            .contains("three();")
    );
}

#[test]
fn stops_before_committing_even_when_it_could_fast_forward() {
    let (dir, repository) = repo();
    let root = dir.path();
    run(root, &["switch", "-qc", "topic"]);
    commit(root, "b.txt", "new\n", "topic work");
    run(root, &["switch", "-q", "main"]);
    let before = run(root, &["rev-parse", "HEAD"]);

    let options = MergeOptions {
        no_commit: true,
        ..MergeOptions::default()
    };
    assert_eq!(
        repository
            .merge_with(&["topic"], MergeMode::Default, false, options)
            .unwrap(),
        Integration::Completed
    );
    assert_eq!(run(root, &["rev-parse", "HEAD"]), before);
    assert_eq!(repository.in_progress(), Some(InProgress::Merge));
    assert_eq!(
        std::fs::read_to_string(root.join("b.txt")).unwrap(),
        "new\n"
    );
    assert_eq!(
        repository
            .resolve_operation(OperationAction::Continue)
            .unwrap(),
        Integration::Completed
    );
    assert_eq!(subjects(root)[0], "Merge branch 'topic'");

    assert!(
        repository
            .merge_with(&["topic"], MergeMode::Squash, false, options)
            .is_err()
    );
}

#[test]
fn brings_back_a_conflict_marked_resolved() {
    let (dir, repository) = diverged();
    let root = dir.path();
    run(root, &["config", "rerere.enabled", "true"]);
    let _ = git().run(&git().command(["merge", "-q", "topic"]).cwd(root));
    assert_eq!(
        repository.snapshot().unwrap().resolved_conflicts,
        Vec::<PathBuf>::new()
    );
    std::fs::write(root.join("a.txt"), "both\n").unwrap();
    repository.mark_resolved(&["a.txt".into()]).unwrap();
    assert_eq!(conflicted(&repository), Vec::<PathBuf>::new());
    assert_eq!(
        repository.snapshot().unwrap().resolved_conflicts,
        [PathBuf::from("a.txt")]
    );

    repository.resolve_again(&["a.txt".into()]).unwrap();

    assert_eq!(conflicted(&repository), [PathBuf::from("a.txt")]);
    let text = std::fs::read_to_string(root.join("a.txt")).unwrap();
    assert!(text.contains("<<<<<<<") && text.contains("topic"), "{text}");
    assert_eq!(
        repository.snapshot().unwrap().resolved_conflicts,
        Vec::<PathBuf>::new()
    );

    // Resolved again, rerere doesn't put the old resolution back.
    std::fs::write(root.join("a.txt"), "main and topic\n").unwrap();
    repository.mark_resolved(&["a.txt".into()]).unwrap();
    repository.resolve_again(&["a.txt".into()]).unwrap();
    let text = std::fs::read_to_string(root.join("a.txt")).unwrap();
    assert!(text.contains("<<<<<<<"), "{text}");
}

#[test]
fn brings_back_a_conflict_over_a_deleted_file() {
    let (dir, repository) = repo();
    let root = dir.path();
    run(root, &["switch", "-qc", "topic"]);
    run(root, &["rm", "-q", "a.txt"]);
    run(root, &["commit", "-qm", "delete"]);
    run(root, &["switch", "-q", "main"]);
    commit(root, "a.txt", "changed\n", "change");
    let _ = git().run(&git().command(["merge", "-q", "topic"]).cwd(root));
    assert_eq!(conflicted(&repository), [PathBuf::from("a.txt")]);
    repository.mark_resolved(&["a.txt".into()]).unwrap();
    assert_eq!(conflicted(&repository), Vec::<PathBuf>::new());

    repository.resolve_again(&["a.txt".into()]).unwrap();

    assert_eq!(conflicted(&repository), [PathBuf::from("a.txt")]);
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "changed\n"
    );
}

#[test]
fn brings_back_a_conflict_resolved_by_deleting_the_file() {
    let (dir, repository) = repo();
    let root = dir.path();
    run(root, &["switch", "-qc", "topic"]);
    run(root, &["rm", "-q", "a.txt"]);
    run(root, &["commit", "-qm", "delete"]);
    run(root, &["switch", "-q", "main"]);
    commit(root, "a.txt", "changed\n", "change");
    let _ = git().run(&git().command(["merge", "-q", "topic"]).cwd(root));
    run(root, &["rm", "-q", "a.txt"]);
    assert_eq!(conflicted(&repository), Vec::<PathBuf>::new());
    assert_eq!(
        repository.snapshot().unwrap().resolved_conflicts,
        [PathBuf::from("a.txt")]
    );

    repository.resolve_again(&["a.txt".into()]).unwrap();

    assert_eq!(conflicted(&repository), [PathBuf::from("a.txt")]);
}

#[test]
fn a_conflict_from_an_earlier_rebase_step_isnt_offered_again() {
    let (dir, repository) = repo();
    let root = dir.path();
    run(root, &["switch", "-qc", "topic"]);
    commit(root, "a.txt", "topic\n", "topic edit");
    commit(root, "b.txt", "b\n", "add b");
    run(root, &["switch", "-q", "main"]);
    commit(root, "a.txt", "main\n", "main edit");
    run(root, &["switch", "-q", "topic"]);
    let rebase = git().run(
        &git()
            .command(["rebase", "-i", "main"])
            .env("GIT_SEQUENCE_EDITOR", "sed -i -e '2s/^pick/edit/'")
            .cwd(root),
    );
    assert!(rebase.is_err(), "the first step conflicts");
    std::fs::write(root.join("a.txt"), "both\n").unwrap();
    repository.mark_resolved(&["a.txt".into()]).unwrap();
    assert_eq!(
        repository.snapshot().unwrap().resolved_conflicts,
        [PathBuf::from("a.txt")]
    );
    git()
        .run(
            &git()
                .command(["rebase", "--continue"])
                .env("GIT_EDITOR", "true")
                .cwd(root),
        )
        .unwrap();
    let snapshot = repository.snapshot().unwrap();
    assert_eq!(
        snapshot.operation,
        Some(InProgress::Rebase),
        "stopped to edit"
    );
    assert_eq!(snapshot.resolved_conflicts, Vec::<PathBuf>::new());
}

#[test]
fn signs_off_commits_from_one_on() {
    let (dir, repository) = repo();
    let root = dir.path();
    commit(root, "b.txt", "b\n", "add b");
    let first = run(root, &["rev-parse", "HEAD"]).trim().to_owned();
    run(root, &["branch", "stacked"]);
    commit(root, "d.txt", "d\n", "add d");
    run(root, &["commit", "-q", "--amend", "--signoff", "--no-edit"]);
    std::fs::write(root.join("a.txt"), "dirty\n").unwrap();

    let result = repository.sign_off_commits_from(&first).unwrap();

    assert_eq!(result, Integration::Completed);
    let trailer = "Signed-off-by: Ada <ada@example.com>";
    assert_eq!(
        run(root, &["log", "-1", "--format=%B", "HEAD~1"]).trim(),
        format!("add b\n\n{trailer}")
    );
    assert_eq!(
        run(root, &["log", "-1", "--format=%B", "HEAD"]).trim(),
        format!("add d\n\n{trailer}"),
        "signed off once"
    );
    assert_eq!(
        run(root, &["log", "-1", "--format=%B", "HEAD~2"]).trim(),
        "base",
        "commits before it stay"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "dirty\n"
    );
    if git().version() >= bonsai_git::UPDATE_REFS_SINCE {
        assert_eq!(
            run(root, &["rev-parse", "stacked"]),
            run(root, &["rev-parse", "HEAD~1"]),
            "the stacked branch moved along"
        );
    }
}

#[test]
fn cherry_picks_a_commit_made_empty_on_purpose() {
    let (dir, repository) = repo();
    let root = dir.path();
    run(root, &["switch", "-qc", "topic"]);
    run(
        root,
        &["commit", "-q", "--allow-empty", "-m", "Run CI again"],
    );
    commit(root, "b.txt", "b\n", "add b");
    let commits: Vec<String> = run(root, &["rev-list", "--reverse", "main..topic"])
        .lines()
        .map(str::to_owned)
        .collect();
    run(root, &["switch", "-q", "main"]);
    let picks: Vec<&str> = commits.iter().map(String::as_str).collect();
    assert_eq!(
        repository.cherry_pick(&picks).unwrap(),
        Integration::Completed
    );
    assert_eq!(subjects(root)[..2], ["add b", "Run CI again"]);
}

#[test]
fn rebases_from_where_the_branch_started_when_its_base_was_rewritten() {
    let (dir, upstream) = repo();
    let up = dir.path();
    commit(up, "b.txt", "b\n", "B");
    commit(up, "c.txt", "c\n", "C");
    let clone_dir = tempfile::tempdir().unwrap();
    let here = clone_dir.path().join("here");
    run(
        up,
        &[
            "clone",
            "-q",
            &up.to_string_lossy(),
            &here.to_string_lossy(),
        ],
    );
    for (key, value) in [
        ("user.name", "Ada"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(&here, &["config", key, value]);
    }
    let repository = Repository::open(&git(), &here).unwrap();
    run(&here, &["switch", "-qc", "feature", "origin/main"]);
    commit(&here, "d.txt", "d\n", "D");
    assert_eq!(repository.upstream_rewrite("origin/main").unwrap(), None);

    // Upstream rewrites B and C (an amend keeps their authors' dates),
    // and the branch fetches that.
    let old_b = run(up, &["rev-parse", "HEAD~1"]).trim().to_owned();
    let old_c = run(up, &["rev-parse", "HEAD"]).trim().to_owned();
    run(up, &["reset", "-q", "--hard", "HEAD~2"]);
    for (old, file, text) in [(&old_b, "b.txt", "b2\n"), (&old_c, "c.txt", "c2\n")] {
        run(up, &["cherry-pick", old]);
        std::fs::write(up.join(file), text).unwrap();
        run(up, &["commit", "-qa", "--amend", "--no-edit"]);
    }
    drop(upstream);
    run(&here, &["fetch", "-q"]);

    let rewrite = repository.upstream_rewrite("origin/main").unwrap().unwrap();
    assert_eq!(rewrite.left_out, ["B", "C"]);
    assert!(rewrite.rewritten);
    let result = repository
        .rebase_from_fork_point("origin/main", &rewrite.fork_point, false)
        .unwrap();
    assert_eq!(result, Integration::Completed);
    assert_eq!(subjects(&here), ["D", "C", "B", "base"]);
    assert_eq!(run(&here, &["show", "HEAD~1:c.txt"]), "c2\n");
    assert_eq!(repository.upstream_rewrite("origin/main").unwrap(), None);
}

#[test]
fn a_commit_taken_off_the_base_may_be_the_branchs_own() {
    let (dir, repository) = repo();
    let root = dir.path();
    // Committed on main by mistake, moved to a branch, main put back.
    commit(root, "x.txt", "x\n", "X");
    run(root, &["switch", "-qc", "feature"]);
    run(root, &["switch", "-q", "main"]);
    run(root, &["reset", "-q", "--hard", "HEAD~1"]);
    commit(root, "y.txt", "y\n", "Y");
    run(root, &["switch", "-q", "feature"]);
    // With nothing after it, leaving it out would empty the branch.
    assert_eq!(repository.upstream_rewrite("main").unwrap(), None);
    commit(root, "z.txt", "z\n", "Z");
    let rewrite = repository.upstream_rewrite("main").unwrap().unwrap();
    assert_eq!(rewrite.left_out, ["X"]);
    assert!(!rewrite.rewritten);
}

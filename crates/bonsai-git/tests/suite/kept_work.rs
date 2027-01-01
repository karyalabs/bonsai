//! Ways an operation or its undo could lose work that nothing else holds.

use std::path::{Path, PathBuf};

use bonsai_git::{
    Git, NewWorktree, Repository, ResetMode, Resolution, Side, Undo, UndoStep, plan_undo,
};

fn git(root: &Path, args: &[&str]) -> String {
    let git = Git::locate(None).unwrap();
    git.run(&git.command(args.iter().copied()).cwd(root))
        .unwrap()
        .stdout_lossy()
}

/// A repository inside a folder of its own, with `a.txt` committed.
fn repo() -> (tempfile::TempDir, PathBuf, Repository) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("repo");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    for (key, value) in [
        ("user.name", "Ada Lovelace"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        git(&root, &["config", key, value]);
    }
    commit(&root, "a.txt", "base\n");
    (dir, root, repository)
}

fn commit(root: &Path, name: &str, text: &str) {
    std::fs::write(root.join(name), text).unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", text.trim()]);
}

fn read(root: &Path, name: &str) -> String {
    std::fs::read_to_string(root.join(name)).unwrap()
}

/// Merges `topic` into `main`: `a.txt` conflicts and `b.txt` is new.
fn conflict(root: &Path) {
    git(root, &["switch", "-qc", "topic"]);
    std::fs::write(root.join("b.txt"), "topic's\n").unwrap();
    commit(root, "a.txt", "topic\n");
    git(root, &["switch", "-q", "main"]);
    commit(root, "a.txt", "main\n");
    let program = Git::locate(None).unwrap();
    let merge = program.command(["merge", "topic"]).cwd(root);
    assert!(program.run(&merge).is_err());
}

fn hard_reset(repository: &Repository, target: &str) -> Undo {
    let before = repository.ref_state().unwrap();
    let paths = repository.files_lost_by_hard_reset(target).unwrap();
    let files = repository.back_up_files(&paths).unwrap();
    repository.reset(target, ResetMode::Hard).unwrap();
    let after = repository.ref_state().unwrap();
    let mut steps = plan_undo(&before, &after, true, Some(ResetMode::Hard));
    let expect = repository.back_up_files(&paths).unwrap();
    steps.push(UndoStep::RestoreFiles {
        files,
        expect,
        settled: false,
    });
    Undo {
        name: "Reset".into(),
        steps,
    }
}

#[test]
fn a_hard_reset_saves_untracked_files_the_commit_has_too() {
    let (_dir, root, repository) = repo();
    commit(&root, "notes.txt", "old\n");
    std::fs::create_dir(root.join("docs")).unwrap();
    commit(&root, "docs/a.md", "doc\n");
    git(&root, &["branch", "older"]);
    git(&root, &["rm", "-rq", "notes.txt", "docs"]);
    commit(&root, ".gitignore", "ignored.txt\n");
    std::fs::write(root.join("notes.txt"), "precious\n").unwrap();
    std::fs::write(root.join("docs"), "a file now\n").unwrap();
    std::fs::write(root.join("other.txt"), "left alone\n").unwrap();
    std::fs::write(root.join("a.txt"), "edited\n").unwrap();
    assert_eq!(
        repository.files_lost_by_hard_reset("older").unwrap(),
        ["a.txt", "docs", "notes.txt"].map(PathBuf::from)
    );
    let undo = hard_reset(&repository, "older");
    assert_eq!(read(&root, "notes.txt"), "old\n");
    repository.apply_undo(&undo).unwrap();
    assert_eq!(read(&root, "notes.txt"), "precious\n");
    assert_eq!(read(&root, "docs"), "a file now\n");
    assert_eq!(read(&root, "a.txt"), "edited\n");
    assert_eq!(read(&root, "other.txt"), "left alone\n");
}

#[test]
fn undo_leaves_a_branch_checked_out_in_another_worktree() {
    let (dir, root, repository) = repo();
    let other = dir.path().canonicalize().unwrap().join("other");
    let before = repository.ref_state().unwrap();
    repository
        .add_worktree(
            &other,
            &NewWorktree::NewBranch {
                name: "topic".into(),
                start: None,
            },
        )
        .unwrap();
    let after = repository.ref_state().unwrap();
    let undo = Undo {
        name: "Create worktree".into(),
        steps: plan_undo(&before, &after, false, None),
    };
    let error = repository.apply_undo(&undo).unwrap_err().to_string();
    assert!(error.contains("topic is checked out in"), "{error}");
    assert_eq!(git(&other, &["log", "-1", "--format=%s"]), "base\n");

    // Creating a branch and switching to it here still undoes.
    let before = repository.ref_state().unwrap();
    git(&root, &["switch", "-qc", "here"]);
    let after = repository.ref_state().unwrap();
    repository
        .apply_undo(&Undo {
            name: "Create branch".into(),
            steps: plan_undo(&before, &after, false, None),
        })
        .unwrap();
    assert_eq!(git(&root, &["branch", "--show-current"]), "main\n");
}

#[test]
fn undoing_a_discard_keeps_work_written_since() {
    let (_dir, root, repository) = repo();
    std::fs::write(root.join("a.txt"), "first\n").unwrap();
    let paths = [PathBuf::from("a.txt")];
    let files = repository.back_up_files(&paths).unwrap();
    repository.discard(&paths).unwrap();
    let expect = repository.back_up_files(&paths).unwrap();
    let undo = Undo {
        name: "Discard".into(),
        steps: vec![UndoStep::RestoreFiles {
            files,
            expect,
            settled: false,
        }],
    };
    std::fs::write(root.join("a.txt"), "later work\n").unwrap();
    let error = repository.apply_undo(&undo).unwrap_err().to_string();
    assert!(error.contains("a.txt was edited since"), "{error}");
    assert_eq!(read(&root, "a.txt"), "later work\n");
    // As it says: out of the way, the undo goes through, and so does redo.
    std::fs::rename(root.join("a.txt"), root.join("mine.txt")).unwrap();
    let redo = repository.apply_undo(&undo).unwrap().unwrap();
    assert_eq!(read(&root, "a.txt"), "first\n");
    std::fs::write(root.join("a.txt"), "more\n").unwrap();
    assert!(repository.apply_undo(&redo).is_err());
    assert_eq!(read(&root, "a.txt"), "more\n");
}

#[cfg(unix)]
#[test]
fn a_discarded_link_comes_back() {
    let (_dir, root, repository) = repo();
    std::os::unix::fs::symlink("somewhere else", root.join("link")).unwrap();
    let paths = [PathBuf::from("link")];
    let files = repository.back_up_files(&paths).unwrap();
    repository.delete_untracked(&paths).unwrap();
    assert!(root.join("link").symlink_metadata().is_err());
    let expect = repository.back_up_files(&paths).unwrap();
    let redo = repository
        .apply_undo(&Undo {
            name: "Discard".into(),
            steps: vec![UndoStep::RestoreFiles {
                files,
                expect,
                settled: false,
            }],
        })
        .unwrap()
        .unwrap();
    assert_eq!(
        std::fs::read_link(root.join("link")).unwrap(),
        PathBuf::from("somewhere else")
    );
    repository.apply_undo(&redo).unwrap();
    assert!(root.join("link").symlink_metadata().is_err());
}

#[test]
fn what_an_undo_had_left_can_be_tried_again() {
    let (_dir, root, repository) = repo();
    commit(&root, "b.txt", "b\n");
    std::fs::write(root.join("a.txt"), "precious\n").unwrap();
    let undo = hard_reset(&repository, "HEAD~1");
    std::fs::remove_file(root.join("a.txt")).unwrap();
    std::fs::create_dir(root.join("a.txt")).unwrap();
    std::fs::write(root.join("a.txt/inside"), "x").unwrap();
    let mut progress = bonsai_git::UndoProgress::default();
    assert!(repository.apply_undo_noting(&undo, &mut progress).is_err());
    std::fs::rename(root.join("a.txt"), root.join("moved")).unwrap();
    let left = progress.left.unwrap();
    repository.apply_undo(&left).unwrap();
    assert_eq!(read(&root, "a.txt"), "precious\n");
}

#[test]
fn files_come_back_in_the_middle_of_a_merge() {
    let (_dir, root, repository) = repo();
    conflict(&root);
    std::fs::write(root.join("a.txt"), "merged by hand\n").unwrap();
    let paths = [PathBuf::from("a.txt")];
    let files = repository.back_up_files(&paths).unwrap();
    repository.resolve_with(&paths, Side::Ours).unwrap();
    let expect = repository.back_up_files(&paths).unwrap();
    assert_eq!(read(&root, "a.txt"), "main\n");
    repository
        .apply_undo(&Undo {
            name: "Keep our version".into(),
            steps: vec![UndoStep::RestoreFiles {
                files,
                expect,
                settled: false,
            }],
        })
        .unwrap();
    assert_eq!(read(&root, "a.txt"), "merged by hand\n");
    assert!(root.join(".git/MERGE_HEAD").exists());
}

#[test]
fn unstage_all_leaves_conflicts_conflicted() {
    let (_dir, root, repository) = repo();
    conflict(&root);
    repository.unstage_all().unwrap();
    assert_eq!(
        git(&root, &["status", "--porcelain"]),
        "UU a.txt\n?? b.txt\n"
    );
}

#[test]
fn a_resolution_is_not_saved_over_a_file_that_changed() {
    let (_dir, root, repository) = repo();
    conflict(&root);
    let path = Path::new("a.txt");
    let segments = repository.read_conflicts(path).unwrap();
    let edited = format!("added elsewhere\n{}", read(&root, "a.txt"));
    std::fs::write(root.join(path), &edited).unwrap();
    let choice = [Some(Resolution::Ours)];
    assert!(
        repository
            .write_resolution(path, &segments, &choice)
            .is_err()
    );
    assert_eq!(read(&root, "a.txt"), edited);
    let segments = repository.read_conflicts(path).unwrap();
    repository
        .write_resolution(path, &segments, &choice)
        .unwrap();
    assert_eq!(read(&root, "a.txt"), "added elsewhere\nmain\n");
}

#[test]
fn merging_by_full_name_writes_the_message_git_writes_for_the_short_one() {
    let (_dir, root, repository) = repo();
    for name in ["topic", "other"] {
        git(&root, &["switch", "-qc", name, "main"]);
        commit(&root, name, "x\n");
    }
    git(&root, &["switch", "-qc", "work", "main"]);
    commit(&root, "w.txt", "x\n");
    git(&root, &["update-ref", "refs/remotes/origin/other", "other"]);
    for (full, message) in [
        ("refs/heads/topic", "Merge branch 'topic' into work"),
        (
            "refs/remotes/origin/other",
            "Merge remote-tracking branch 'origin/other' into work",
        ),
    ] {
        repository
            .merge(full, bonsai_git::MergeMode::Default)
            .unwrap();
        assert_eq!(git(&root, &["log", "-1", "--format=%B"]).trim(), message);
    }
}

#[test]
fn a_hard_reset_can_be_undone_redone_and_undone_again() {
    let (_dir, root, repository) = repo();
    commit(&root, "a.txt", "two\n");
    std::fs::write(root.join("a.txt"), "precious\n").unwrap();
    let undo = hard_reset(&repository, "HEAD~1");
    let redo = repository.apply_undo(&undo).unwrap().unwrap();
    assert_eq!(read(&root, "a.txt"), "precious\n");
    let again = repository.apply_undo(&redo).unwrap().unwrap();
    assert_eq!(read(&root, "a.txt"), "base\n");
    repository.apply_undo(&again).unwrap();
    assert_eq!(read(&root, "a.txt"), "precious\n");
}

#[test]
fn undoing_a_resolution_after_a_stash_pop_brings_the_conflict_back() {
    let (_dir, root, repository) = repo();
    std::fs::write(root.join("a.txt"), "stashed\n").unwrap();
    git(&root, &["stash"]);
    commit(&root, "a.txt", "other\n");
    let program = Git::locate(None).unwrap();
    let _ = program.run(&program.command(["stash", "pop"]).cwd(&root));
    assert_eq!(git(&root, &["status", "--porcelain"]), "UU a.txt\n");
    let paths = [PathBuf::from("a.txt")];
    let files = repository.back_up_files(&paths).unwrap();
    let segments = repository.read_conflicts(&paths[0]).unwrap();
    repository
        .write_resolution(&paths[0], &segments, &[Some(Resolution::Ours)])
        .unwrap();
    let expect = repository.back_up_files(&paths).unwrap();
    repository
        .apply_undo(&Undo {
            name: "R".into(),
            steps: vec![UndoStep::RestoreFiles {
                files,
                expect,
                settled: true,
            }],
        })
        .unwrap();
    assert!(read(&root, "a.txt").contains("<<<<<<<"));
    assert_eq!(git(&root, &["status", "--porcelain"]), "UU a.txt\n");
}

#[test]
fn keeping_a_deletion_can_be_undone_and_redone() {
    let (_dir, root, repository) = repo();
    git(&root, &["switch", "-qc", "topic"]);
    git(&root, &["rm", "-q", "a.txt"]);
    git(&root, &["commit", "-qm", "rm"]);
    git(&root, &["switch", "-q", "main"]);
    commit(&root, "a.txt", "main\n");
    let program = Git::locate(None).unwrap();
    let _ = program.run(&program.command(["merge", "topic"]).cwd(&root));
    let before = git(&root, &["status", "--porcelain"]);
    let paths = [PathBuf::from("a.txt")];
    let files = repository.back_up_files(&paths).unwrap();
    repository.resolve_with(&paths, Side::Theirs).unwrap();
    let resolved = git(&root, &["status", "--porcelain"]);
    let expect = repository.back_up_files(&paths).unwrap();
    let redo = repository
        .apply_undo(&Undo {
            name: "R".into(),
            steps: vec![UndoStep::RestoreFiles {
                files,
                expect,
                settled: true,
            }],
        })
        .unwrap()
        .unwrap();
    assert_eq!(git(&root, &["status", "--porcelain"]), before);
    repository.apply_undo(&redo).unwrap();
    assert_eq!(git(&root, &["status", "--porcelain"]), resolved);
}

#[test]
fn undoing_a_hard_reset_leaves_work_in_a_submodule_alone() {
    let (dir, root, repository) = repo();
    let sub = dir.path().join("sub");
    Repository::init(&Git::locate(None).unwrap(), &sub, Some("main")).unwrap();
    git(&sub, &["config", "user.name", "a"]);
    git(&sub, &["config", "user.email", "a@b"]);
    commit(&sub, "s.txt", "s\n");
    git(
        &root,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            sub.to_str().unwrap(),
            "sub",
        ],
    );
    git(&root, &["commit", "-qm", "sub"]);
    commit(&root, "a.txt", "two\n");
    std::fs::write(root.join("sub/s.txt"), "dirty\n").unwrap();
    std::fs::write(root.join("a.txt"), "precious\n").unwrap();
    assert!(repository.is_checked_out_submodule(Path::new("sub")));
    let undo = hard_reset(&repository, "HEAD~1");
    // work goes on in the submodule, which the reset never touched
    std::fs::write(root.join("sub/s.txt"), "dirtier\n").unwrap();
    repository.apply_undo(&undo).unwrap();
    assert_eq!(read(&root, "a.txt"), "precious\n");
}

#[test]
fn the_rest_of_a_half_done_undo_runs_once_its_way_is_clear() {
    let (_dir, root, repository) = repo();
    commit(&root, "z.txt", "z\n");
    commit(&root, "a.txt", "two\n");
    std::fs::write(root.join("a.txt"), "precious\n").unwrap();
    std::fs::write(root.join("z.txt"), "precious z\n").unwrap();
    let undo = hard_reset(&repository, "HEAD~1");
    std::fs::remove_file(root.join("z.txt")).unwrap();
    std::fs::create_dir(root.join("z.txt")).unwrap();
    std::fs::write(root.join("z.txt/inside"), "x").unwrap();
    let mut progress = bonsai_git::UndoProgress::default();
    assert!(repository.apply_undo_noting(&undo, &mut progress).is_err());
    assert!(progress.reverse.is_some(), "what ran can be reversed");
    std::fs::rename(root.join("z.txt"), root.join("moved")).unwrap();
    repository.apply_undo(&progress.left.unwrap()).unwrap();
    assert_eq!(read(&root, "a.txt"), "precious\n");
    assert_eq!(read(&root, "z.txt"), "precious z\n");
}

#[test]
fn hard_reset_out_of_a_merge_keeps_hand_work() {
    let (_dir, root, repository) = repo();
    commit(&root, "other.txt", "o\n");
    conflict(&root);
    std::fs::write(root.join("a.txt"), "merged by hand\n").unwrap();
    std::fs::write(root.join("other.txt"), "unrelated edits\n").unwrap();
    let paths = repository.files_lost_by_hard_reset("HEAD").unwrap();
    let files = repository.back_up_files(&paths).unwrap();
    repository.reset("HEAD", ResetMode::Hard).unwrap();
    let expect = repository.back_up_files(&paths).unwrap();
    let undo = Undo {
        name: "Reset".into(),
        steps: vec![UndoStep::RestoreFiles {
            files,
            expect,
            settled: false,
        }],
    };
    repository.apply_undo(&undo).unwrap();
    assert_eq!(read(&root, "a.txt"), "merged by hand\n");
    assert_eq!(read(&root, "other.txt"), "unrelated edits\n");
}

#[test]
fn hard_reset_to_another_commit_over_a_stash_conflict() {
    let (_dir, root, repository) = repo();
    std::fs::write(root.join("a.txt"), "stashed\n").unwrap();
    git(&root, &["stash"]);
    commit(&root, "a.txt", "other\n");
    let program = Git::locate(None).unwrap();
    let _ = program.run(&program.command(["stash", "pop"]).cwd(&root));
    std::fs::write(root.join("a.txt"), "merged by hand\n").unwrap();
    let undo = hard_reset(&repository, "HEAD~1");
    repository.apply_undo(&undo).unwrap();
    assert_eq!(read(&root, "a.txt"), "merged by hand\n");
}

#![cfg(unix)]
//! What a linked worktree or an undo would lose is noticed first.

use std::{
    fs,
    path::{Path, PathBuf},
};

use bonsai_git::{Git, NewWorktree, Oid, Repository, Undo, UndoStep};

fn git() -> Git {
    Git::locate(None).unwrap()
}

fn run(path: &Path, args: &[&str]) -> String {
    git()
        .run(&git().command(args.iter().copied()).cwd(path))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned()
}

fn fixture(files: &[&str]) -> (tempfile::TempDir, PathBuf, Repository) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&git(), &root, Some("main")).unwrap();
    for (k, v) in [
        ("user.name", "Ada"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(&root, &["config", k, v]);
    }
    for f in files {
        write(&root, f, "base\n");
    }
    run(&root, &["add", "-A"]);
    run(&root, &["commit", "-qm", "base"]);
    (dir, root, repository)
}

fn write(root: &Path, f: &str, text: &str) {
    let p = root.join(f);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

fn read(root: &Path, f: &str) -> String {
    fs::read_to_string(root.join(f)).unwrap_or_else(|e| format!("<{e}>"))
}

fn commit_at(path: &Path, subject: &str) -> String {
    write(path, "w.txt", subject);
    run(path, &["add", "-A"]);
    run(path, &["commit", "-qm", subject]);
    run(path, &["rev-parse", "HEAD"])
}

#[test]
fn forgetting_a_missing_worktree_keeps_a_marked_commit() {
    let (d, root, r) = fixture(&["a"]);
    let w = d.path().join("w");
    let good = run(&root, &["rev-parse", "HEAD"]);
    commit_at(&root, "two");
    commit_at(&root, "three");
    r.add_worktree(&w, &NewWorktree::Detached("HEAD".into()))
        .unwrap();
    run(&w, &["bisect", "start"]);
    let work = commit_at(&w, "work");
    run(&w, &["bisect", "bad"]);
    run(&w, &["bisect", "good", &good]);
    assert_ne!(run(&w, &["rev-parse", "HEAD"]), work);
    assert!(
        r.remove_worktree(&w, false).is_err(),
        "folder there: refused"
    );
    fs::remove_dir_all(&w).unwrap();
    let res = r.prune_worktrees();
    let kept = run(&root, &["rev-list", "--all", "--reflog"]).contains(&work);
    assert!(res.is_err() || kept, "forgot {work}: {res:?}");
}

#[test]
fn removes_a_worktree_at_a_pull_request() {
    let (d, root, r) = fixture(&["a"]);
    let pr = commit_at(&root, "pr");
    run(&root, &["update-ref", "refs/bonsai/pull/7/head", &pr]);
    run(&root, &["reset", "-q", "--hard", "HEAD^"]);
    let w = d.path().join("w");
    r.add_worktree(&w, &NewWorktree::Detached(pr)).unwrap();
    r.remove_worktree(&w, false).unwrap();
}

/// Bisecting a pull request's commits, which only Bonsai's own ref has.
/// Nothing was made in the worktree. Passes before 494dfc4.
#[test]
fn removes_a_bisect_worktree_over_a_pull_request() {
    let (d, root, r) = fixture(&["a"]);
    let good = run(&root, &["rev-parse", "HEAD"]);
    for n in 0..4 {
        commit_at(&root, &format!("c{n}"));
    }
    let bad = run(&root, &["rev-parse", "HEAD"]);
    run(&root, &["update-ref", "refs/bonsai/pull/7/head", &bad]);
    run(&root, &["reset", "-q", "--hard", &good]);
    r.bisect_start(&bad, &[&good]).unwrap();
    let w = d.path().join("w");
    r.move_bisect_to_worktree(&w).unwrap();
    r.remove_bisect_worktree(&w).unwrap();
}

#[test]
fn says_a_worktree_has_skipped_edits() {
    let (d, _root, r) = fixture(&["a", "local.toml"]);
    let w = d.path().join("w");
    r.add_worktree(
        &w,
        &NewWorktree::NewBranch {
            name: "t".into(),
            start: None,
        },
    )
    .unwrap();
    let wr = Repository::discover(&git(), &w).unwrap();
    write(&w, "local.toml", "mine\n");
    wr.set_skipped(&["a".into()], true).unwrap();
    assert!(!r.worktree_hides_work(&w), "skipped, but not changed");
    wr.set_skipped(&["local.toml".into()], true).unwrap();
    assert!(r.worktree_hides_work(&w));
}

#[test]
fn removing_a_worktree_keeps_untracked_when_status_hides_them() {
    let (d, root, r) = fixture(&["a"]);
    let w = d.path().join("w");
    r.add_worktree(
        &w,
        &NewWorktree::NewBranch {
            name: "t".into(),
            start: None,
        },
    )
    .unwrap();
    run(&root, &["config", "status.showUntrackedFiles", "no"]);
    write(&w, "new.txt", "mine\n");
    assert!(r.remove_worktree(&w, false).is_err());
}

#[test]
fn says_a_worktree_has_set_aside_changes() {
    let (d, _root, r) = fixture(&["a"]);
    let w = d.path().join("w");
    r.add_worktree(
        &w,
        &NewWorktree::NewBranch {
            name: "t".into(),
            start: None,
        },
    )
    .unwrap();
    commit_at(&w, "one");
    write(&w, "a", "uncommitted work\n");
    git()
        .run(
            &git()
                .command([
                    "-c",
                    "sequence.editor=perl -pi -e s/^pick/edit/",
                    "rebase",
                    "-i",
                    "--autostash",
                    "HEAD^",
                ])
                .cwd(&w),
        )
        .unwrap();
    assert_eq!(run(&w, &["status", "--porcelain"]), "");
    assert!(r.worktree_hides_work(&w));
}

/// One refused file: is anything written before the refusal, and is there a redo?
#[test]
fn an_undo_that_meets_a_link_writes_nothing() {
    let (d, root, r) = fixture(&["a.txt", "z.txt"]);
    write(&root, "a.txt", "old edit\n");
    write(&root, "notes/idea.txt", "idea\n");
    write(&root, "z.txt", "z edit\n");
    let t = [PathBuf::from("a.txt"), "z.txt".into()];
    let u = [PathBuf::from("notes/idea.txt")];
    let files = r
        .back_up_files(&[t.as_slice(), u.as_slice()].concat())
        .unwrap();
    r.discard(&t).unwrap();
    r.delete_untracked(&u).unwrap();
    write(&root, "a.txt", "newer work\n");
    fs::create_dir(d.path().join("else")).unwrap();
    let _ = fs::remove_dir(root.join("notes"));
    std::os::unix::fs::symlink("../else", root.join("notes")).unwrap();
    let res = r.apply_undo(&Undo {
        name: "Discard".into(),
        steps: vec![UndoStep::RestoreFiles {
            files,
            expect: Vec::new(),
            settled: false,
        }],
    });
    assert!(res.is_err());
    assert_eq!(read(&root, "z.txt"), "base\n");
    assert_eq!(
        read(&root, "a.txt"),
        "newer work\n",
        "refused, but written over, and no redo is returned"
    );
}

fn rebase_at(w: &Path, editor: &str, args: &[&str]) {
    let editor = format!("sequence.editor=perl -0pi -e '{editor}'");
    let mut full = vec!["-c", editor.as_str(), "rebase", "-i"];
    full.extend(args);
    run(w, &full);
}

#[test]
fn forgetting_a_missing_worktree_keeps_what_a_rebase_set_aside() {
    let (d, root, r) = fixture(&["a"]);
    let w = d.path().join("w");
    r.add_worktree(
        &w,
        &NewWorktree::NewBranch {
            name: "t".into(),
            start: None,
        },
    )
    .unwrap();
    commit_at(&w, "one");
    write(&w, "a", "uncommitted work\n");
    rebase_at(&w, "s/^pick/edit/m", &["--autostash", "HEAD^"]);
    run(&w, &["branch", "keep"]);
    fs::remove_dir_all(&w).unwrap();
    r.prune_worktrees().unwrap();
    assert_eq!(run(&root, &["show", "stash@{0}:a"]), "uncommitted work");
    assert_eq!(run(&root, &["worktree", "list"]).lines().count(), 1);
}

#[test]
fn a_bisect_worktree_with_skipped_edits_stays() {
    let (d, root, r) = fixture(&["a", "local.toml"]);
    let good = run(&root, &["rev-parse", "HEAD"]);
    for n in 0..4 {
        commit_at(&root, &format!("c{n}"));
    }
    let bad = run(&root, &["rev-parse", "HEAD"]);
    r.bisect_start(&bad, &[&good]).unwrap();
    let w = d.path().join("w");
    r.move_bisect_to_worktree(&w).unwrap();
    let there = Repository::discover(&git(), &w).unwrap();
    write(&w, "local.toml", "mine\n");
    there.set_skipped(&["local.toml".into()], true).unwrap();
    assert!(r.remove_bisect_worktree(&w).is_err());
    assert_eq!(read(&w, "local.toml"), "mine\n");
}

/// `git gc` elsewhere removed the marked commit: nothing is left to keep.
#[test]
fn forgets_a_missing_worktree_whose_marked_commit_is_gone() {
    let (d, root, r) = fixture(&["a"]);
    let good = run(&root, &["rev-parse", "HEAD"]);
    commit_at(&root, "two");
    commit_at(&root, "three");
    let w = d.path().join("w");
    r.add_worktree(&w, &NewWorktree::Detached("HEAD".into()))
        .unwrap();
    run(&w, &["bisect", "start"]);
    commit_at(&w, "work");
    run(&w, &["bisect", "bad"]);
    run(&w, &["bisect", "good", &good]);
    fs::remove_dir_all(&w).unwrap();
    run(&root, &["reflog", "expire", "--expire=now", "--all"]);
    run(
        &root,
        &[
            "-c",
            "gc.worktreePruneExpire=never",
            "gc",
            "-q",
            "--prune=now",
        ],
    );
    r.prune_worktrees().unwrap();
}

#[test]
fn a_worktree_that_a_paused_rebase_moved_off_its_commits_stays() {
    let (d, _root, r) = fixture(&["a"]);
    let w = d.path().join("w");
    r.add_worktree(&w, &NewWorktree::Detached("HEAD".into()))
        .unwrap();
    commit_at(&w, "c1");
    commit_at(&w, "c2");
    rebase_at(&w, r"s/^/break\n/", &["HEAD~2"]);
    let refused = r.remove_worktree(&w, true).unwrap_err().to_string();
    assert!(refused.contains("c2"), "{refused}");
}

#[test]
fn a_worktree_whose_bisect_started_at_its_own_commit_stays() {
    let (d, root, r) = fixture(&["a"]);
    let good = run(&root, &["rev-parse", "HEAD"]);
    for n in 0..4 {
        commit_at(&root, &format!("c{n}"));
    }
    let w = d.path().join("w");
    r.add_worktree(&w, &NewWorktree::Detached("HEAD".into()))
        .unwrap();
    commit_at(&w, "work");
    run(&w, &["bisect", "start", "main", &good]);
    let refused = r.remove_worktree(&w, true).unwrap_err().to_string();
    assert!(refused.contains("work"), "{refused}");
}

#[test]
fn knows_which_hidden_files_changed() {
    let (d, root, r) = fixture(&["a", "b"]);
    write(&root, "crlf.txt", "x\r\ny\r\n");
    std::os::unix::fs::symlink("a", root.join("link")).unwrap();
    run(&root, &["add", "-A"]);
    run(&root, &["commit", "-qm", "more"]);
    run(&root, &["config", "core.autocrlf", "true"]);
    let w = d.path().join("w");
    r.add_worktree(
        &w,
        &NewWorktree::NewBranch {
            name: "t".into(),
            start: None,
        },
    )
    .unwrap();
    let there = Repository::discover(&git(), &w).unwrap();
    there
        .set_skipped(&["a".into(), "crlf.txt".into(), "link".into()], true)
        .unwrap();
    assert!(!r.worktree_hides_work(&w), "nothing changed");
    fs::remove_file(w.join("link")).unwrap();
    std::os::unix::fs::symlink("b", w.join("link")).unwrap();
    assert!(r.worktree_hides_work(&w), "the link points elsewhere");
    fs::remove_file(w.join("link")).unwrap();
    std::os::unix::fs::symlink("a", w.join("link")).unwrap();
    run(&w, &["update-index", "--assume-unchanged", "b"]);
    assert!(!r.worktree_hides_work(&w));
    write(&w, "b", "mine\n");
    assert!(r.worktree_hides_work(&w), "assumed unchanged, but changed");
}

/// The newer text of the first file stays when a later one can't go back.
#[test]
fn an_undo_that_meets_a_folder_or_file_writes_nothing() {
    for folder in [true, false] {
        let (_d, root, r) = fixture(&["a.txt"]);
        write(&root, "a.txt", "old edit\n");
        write(&root, "n/idea", "idea\n");
        let files = r.back_up_files(&["a.txt".into(), "n/idea".into()]).unwrap();
        r.discard(&["a.txt".into()]).unwrap();
        fs::remove_dir_all(root.join("n")).unwrap();
        write(&root, "a.txt", "newer work\n");
        if folder {
            write(&root, "n/idea/x", "x\n");
        } else {
            write(&root, "n", "a file now\n");
        }
        let undo = Undo {
            name: "Discard".into(),
            steps: vec![
                UndoStep::SetRef {
                    name: "refs/tags/x".into(),
                    expect: None,
                    target: Some(Oid::new(run(&root, &["rev-parse", "HEAD"]))),
                },
                UndoStep::RestoreFiles {
                    files,
                    expect: Vec::new(),
                    settled: false,
                },
            ],
        };
        assert!(r.apply_undo(&undo).is_err());
        assert_eq!(read(&root, "a.txt"), "newer work\n");
        assert_eq!(run(&root, &["tag"]), "", "no step ran");
        // As the message says, then again.
        if folder {
            fs::remove_dir_all(root.join("n")).unwrap();
        } else {
            fs::remove_file(root.join("n")).unwrap();
        }
        r.apply_undo(&undo).unwrap();
        assert_eq!(read(&root, "n/idea"), "idea\n");
    }
}

/// `git gc` removed what the rebase set aside: nothing is left to keep.
#[test]
fn forgets_a_missing_worktree_whose_set_aside_changes_are_gone() {
    let (d, root, r) = fixture(&["a"]);
    let w = d.path().join("w");
    r.add_worktree(
        &w,
        &NewWorktree::NewBranch {
            name: "t".into(),
            start: None,
        },
    )
    .unwrap();
    commit_at(&w, "one");
    write(&w, "a", "uncommitted work\n");
    rebase_at(&w, "s/^pick/edit/m", &["--autostash", "HEAD^"]);
    fs::remove_dir_all(&w).unwrap();
    run(&root, &["reflog", "expire", "--expire=now", "--all"]);
    run(
        &root,
        &[
            "-c",
            "gc.worktreePruneExpire=never",
            "gc",
            "-q",
            "--prune=now",
        ],
    );
    r.prune_worktrees().unwrap();
    assert_eq!(run(&root, &["worktree", "list"]).lines().count(), 1);
}

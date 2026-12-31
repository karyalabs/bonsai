#![cfg(unix)]
//! What a linked worktree or an undo would lose is noticed first.

use std::{
    fs,
    path::{Path, PathBuf},
};

use bonsai_git::{Git, NewWorktree, Repository, Undo, UndoStep};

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
                    "sequence.editor=sed -i s/^pick/edit/",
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
        steps: vec![UndoStep::RestoreFiles { files }],
    });
    assert!(res.is_err());
    assert_eq!(read(&root, "z.txt"), "base\n");
    assert_eq!(
        read(&root, "a.txt"),
        "newer work\n",
        "refused, but written over, and no redo is returned"
    );
}

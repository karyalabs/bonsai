//! Freeing Git LFS space where files are needed by something other than a
//! branch. Needs Git LFS.

use std::path::{Path, PathBuf};

use bonsai_git::{Git, Oid, Repository};

fn git() -> Git {
    Git::locate(None).unwrap()
}

fn run(p: &Path, a: &[&str]) -> String {
    git()
        .run(&git().command(a.iter().copied()).cwd(p))
        .unwrap()
        .stdout_lossy()
}

/// `None` where Git LFS isn't installed, as in the other LFS tests.
fn setup() -> Option<(tempfile::TempDir, PathBuf, Repository)> {
    let d = tempfile::tempdir().unwrap();
    run(d.path(), &["init", "-q", "--bare", "server.git"]);
    let root = d.path().join("work");
    std::fs::create_dir_all(&root).unwrap();
    let r = Repository::init(&git(), &root, Some("main")).unwrap();
    for (k, v) in [
        ("user.name", "Ada"),
        ("user.email", "a@example.com"),
        ("gc.auto", "0"),
    ] {
        run(&root, &["config", k, v]);
    }
    r.lfs_version()?;
    r.lfs_track("*.bin").unwrap();
    run(&root, &["commit", "-qm", "lfs"]);
    std::fs::write(root.join("m.bin"), "one\n".repeat(1000)).unwrap();
    run(&root, &["add", "-A"]);
    run(&root, &["commit", "-qm", "one"]);
    let url = format!("file://{}", d.path().join("server.git").display());
    run(&root, &["remote", "add", "origin", &url]);
    run(&root, &["push", "-q", "origin", "main"]);
    Some((d, root, r))
}

fn obj(root: &Path, rev: &str) -> PathBuf {
    let o = bonsai_git::parse_lfs_pointer(&run(root, &["cat-file", "blob", rev]))
        .unwrap()
        .oid;
    root.join(".git/lfs/objects")
        .join(&o[..2])
        .join(&o[2..4])
        .join(&o)
}

fn drop_stash(root: &Path, r: &Repository, untracked: bool) -> PathBuf {
    let (f, rev) = if untracked {
        ("new.bin", "refs/stash^3:new.bin")
    } else {
        ("m.bin", "refs/stash:m.bin")
    };
    std::fs::write(root.join(f), "work\n".repeat(1000)).unwrap();
    r.stash_save("s", untracked).unwrap();
    let o = obj(root, rev);
    let s = Oid::new(run(root, &["rev-parse", "refs/stash"]).trim());
    r.stash_drop(0, &s).unwrap();
    assert!(o.is_file());
    o
}

#[test]
fn keeps_a_dropped_stashs_untracked_file() {
    let Some((_d, root, r)) = setup() else {
        return;
    };
    let o = drop_stash(&root, &r, true);
    r.lfs_prune(None).unwrap();
    assert!(o.is_file());
}

#[test]
fn keeps_what_another_worktree_needs() {
    let Some((d, root, r)) = setup() else {
        return;
    };
    let wt = d.path().join("wt");
    run(
        &root,
        &["worktree", "add", "-q", "--detach", wt.to_str().unwrap()],
    );
    std::fs::write(wt.join("m.bin"), "det\n".repeat(1000)).unwrap();
    run(&wt, &["commit", "-qam", "det"]);
    let c = run(&wt, &["rev-parse", "HEAD"]);
    let o1 = obj(&root, &format!("{}:m.bin", c.trim()));
    std::fs::write(wt.join("m.bin"), "staged\n".repeat(1000)).unwrap();
    run(&wt, &["add", "-A"]);
    let b = run(&wt, &["rev-parse", ":m.bin"]);
    let o2 = obj(&root, b.trim());
    std::fs::write(wt.join("m.bin"), "staged2\n".repeat(1000)).unwrap();
    run(&wt, &["add", "-A"]);
    let b = run(&wt, &["rev-parse", ":m.bin"]);
    let o3 = obj(&root, b.trim());
    r.lfs_prune(None).unwrap();
    assert!(
        o1.is_file() && o2.is_file() && o3.is_file(),
        "{} {} {}",
        o1.is_file(),
        o2.is_file(),
        o3.is_file()
    );
}

/// An object that can't be read stops fsck half way: its output then is
/// a short list, which must not be taken for the whole one.
#[test]
fn frees_nothing_when_git_cant_list_what_is_lost() {
    let Some((_d, root, r)) = setup() else {
        return;
    };
    let o = drop_stash(&root, &r, false);
    // A commit only the reflog has, with its folder's tree missing.
    std::fs::create_dir(root.join("d")).unwrap();
    std::fs::write(root.join("d/q"), "q\n").unwrap();
    run(&root, &["add", "-A"]);
    run(&root, &["commit", "-qm", "x"]);
    let tree = run(&root, &["rev-parse", "HEAD:d"]);
    run(&root, &["reset", "-q", "--hard", "HEAD~"]);
    std::fs::remove_file(
        root.join(".git/objects")
            .join(&tree[..2])
            .join(tree[2..].trim()),
    )
    .unwrap();
    // A loose object nothing needs, damaged.
    std::fs::write(root.join("../g"), "g\n").unwrap();
    let junk = run(&root, &["hash-object", "-w", "../g"]);
    let p = root
        .join(".git/objects")
        .join(&junk[..2])
        .join(junk[2..].trim());
    std::fs::remove_file(&p).unwrap();
    std::fs::write(&p, "garbage").unwrap();
    assert!(r.lfs_prune(None).is_err());
    assert!(o.is_file(), "the dropped stash's file is gone");
}

/// A pushed old version can go, whatever is staged: the row in Optimize
/// must still offer it.
#[test]
fn staged_files_dont_hide_what_a_prune_frees() {
    let Some((_d, root, r)) = setup() else {
        return;
    };
    let old = |a: &[&str]| {
        git()
            .run(
                &git()
                    .command(a.iter().copied())
                    .cwd(&root)
                    .env("GIT_COMMITTER_DATE", "2020-01-01T00:00:00Z")
                    .env("GIT_AUTHOR_DATE", "2020-01-01T00:00:00Z"),
            )
            .unwrap();
    };
    for name in ["older", "newer"] {
        std::fs::write(root.join("m.bin"), format!("{name}\n").repeat(1000)).unwrap();
        old(&["commit", "-qam", name]);
    }
    let o = obj(&root, "HEAD~:m.bin");
    run(&root, &["push", "-q", "origin", "main"]);
    let before = r.lfs_storage(None).unwrap().unwrap().prunable;
    for i in 0..3 {
        std::fs::write(
            root.join(format!("s{i}.bin")),
            format!("s{i}\n").repeat(1000),
        )
        .unwrap();
    }
    run(&root, &["add", "-A"]);
    let staged = r.lfs_storage(None).unwrap().unwrap().prunable;
    r.lfs_prune(None).unwrap();
    assert!(!o.is_file(), "the prune frees it");
    assert_eq!(before, staged);
}

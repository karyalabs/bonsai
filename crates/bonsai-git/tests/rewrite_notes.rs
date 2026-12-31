//! Notes through a rewrite of history, where something is in the way.

use std::path::Path;

use bonsai_git::{Git, PurgeTarget, Repository};

fn git() -> Git {
    Git::locate(None).unwrap()
}

fn run(p: &Path, a: &[&str]) -> String {
    let mut full = vec!["-c", "user.name=Ada", "-c", "user.email=ada@example.com"];
    full.extend_from_slice(a);
    git()
        .run(&git().command(full).cwd(p))
        .unwrap()
        .stdout_lossy()
}

fn commit(r: &Path, f: &str, c: &str, m: &str) {
    std::fs::write(r.join(f), c).unwrap();
    run(r, &["add", "-A"]);
    run(r, &["commit", "-qm", m]);
}

fn setup(ident: bool) -> (tempfile::TempDir, std::path::PathBuf, Repository) {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("app");
    std::fs::create_dir_all(&root).unwrap();
    let r = Repository::init(&git(), &root, Some("main")).unwrap();
    if ident {
        run(&root, &["config", "user.name", "Ada"]);
        run(&root, &["config", "user.email", "ada@example.com"]);
    } else {
        run(&root, &["config", "user.useConfigOnly", "true"]);
    }
    (d, root, r)
}

fn log(r: &Path) -> String {
    run(r, &["log", "--format=%s: %N", "main"])
}

/// The commit that only added the file goes, and its note must not
/// replace the one on the commit before it.
#[test]
fn a_removed_commits_note_does_not_replace_its_parents() {
    let (d, root, r) = setup(true);
    commit(&root, "a.txt", "a\n", "Start");
    run(&root, &["notes", "add", "-m", "Reviewed by Grace"]);
    commit(&root, "secret.env", "TOKEN=1\n", "Add secret");
    run(&root, &["notes", "add", "-m", "Holds TOKEN"]);
    commit(&root, "b.txt", "b\n", "Third");
    r.purge(
        &[PurgeTarget::Path("secret.env".into())],
        &d.path().join("b"),
        &|_| {},
    )
    .unwrap();
    let l = log(&root);
    assert!(l.contains("Start: Reviewed by Grace"), "{l}");
}

#[test]
fn a_removed_commits_note_does_not_move_to_its_parent() {
    let (d, root, r) = setup(true);
    commit(&root, "a.txt", "a\n", "Start");
    commit(&root, "secret.env", "TOKEN=1\n", "Add secret");
    run(&root, &["notes", "add", "-m", "Holds TOKEN"]);
    commit(&root, "b.txt", "b\n", "Third");
    r.purge(
        &[PurgeTarget::Path("secret.env".into())],
        &d.path().join("b"),
        &|_| {},
    )
    .unwrap();
    let l = log(&root);
    assert!(!l.contains("Holds TOKEN"), "{l}");
}

#[test]
fn a_purge_keeps_notes_without_a_git_identity() {
    let (d, root, r) = setup(false);
    commit(&root, "secret.env", "TOKEN=1\n", "Start");
    commit(&root, "a.txt", "a\n", "Second");
    run(&root, &["notes", "add", "-m", "Reviewed by Grace"]);
    r.purge(
        &[PurgeTarget::Path("secret.env".into())],
        &d.path().join("b"),
        &|_| {},
    )
    .unwrap();
    assert!(log(&root).contains("Second: Reviewed by Grace"));
}

#[test]
fn a_move_to_lfs_keeps_notes_without_a_git_identity() {
    let (d, root, r) = setup(false);
    if r.lfs_version().is_none() {
        return;
    }
    commit(&root, "big.bin", &"x\n".repeat(4000), "Start");
    run(&root, &["notes", "add", "-m", "Reviewed by Grace"]);
    r.lfs_migrate_history(&["*.bin".into()], &d.path().join("b"), &|_| {})
        .unwrap();
    assert!(log(&root).contains("Start: Reviewed by Grace"));
}

#[test]
fn a_ref_that_holds_no_notes_stops_nothing() {
    for kind in ["blob", "tag", "tree", "symref"] {
        let (d, root, r) = setup(true);
        commit(&root, "secret.env", "TOKEN=1\n", "Start");
        commit(&root, "a", "x\n", "Two");
        run(&root, &["notes", "add", "-m", "Reviewed by Grace"]);
        match kind {
            "blob" => {
                let o = run(&root, &["rev-parse", "HEAD:a"]);
                run(&root, &["update-ref", "refs/notes/odd", o.trim()]);
            }
            "tree" => {
                run(
                    &root,
                    &["update-ref", "refs/notes/odd", "refs/notes/commits^{tree}"],
                );
            }
            "tag" => {
                run(&root, &["tag", "-am", "x", "t", "refs/notes/commits"]);
                run(&root, &["update-ref", "refs/notes/odd", "t"]);
            }
            _ => {
                run(
                    &root,
                    &["symbolic-ref", "refs/notes/odd", "refs/notes/commits"],
                );
            }
        }
        r.purge(
            &[PurgeTarget::Path("secret.env".into())],
            &d.path().join("b"),
            &|_| {},
        )
        .unwrap();
        assert!(log(&root).contains("Two: Reviewed by Grace"), "{kind}");
    }
}

/// Two commits that differ only in the purged file become one.
#[test]
fn commits_that_become_one_keep_both_notes() {
    let (d, root, r) = setup(true);
    commit(&root, "a.txt", "a\n", "Start");
    for (branch, secret, note) in [("x", "1", "Note X"), ("y", "2", "Note Y")] {
        run(&root, &["switch", "-qc", branch, "main"]);
        std::fs::write(root.join("secret.env"), secret).unwrap();
        std::fs::write(root.join("b.txt"), "b\n").unwrap();
        run(&root, &["add", "-A"]);
        git()
            .run(
                &git()
                    .command(["commit", "-qm", "Same"])
                    .cwd(&root)
                    .env("GIT_AUTHOR_DATE", "2020-01-01T00:00:00Z")
                    .env("GIT_COMMITTER_DATE", "2020-01-01T00:00:00Z"),
            )
            .unwrap();
        run(&root, &["notes", "add", "-m", note]);
    }
    r.purge(
        &[PurgeTarget::Path("secret.env".into())],
        &d.path().join("b"),
        &|_| {},
    )
    .unwrap();
    let l = run(&root, &["log", "-1", "--format=%s: %N", "x"]);
    assert!(l.contains("Note X") && l.contains("Note Y"), "{l}");
}

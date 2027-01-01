//! Undoing Abort brings back what was in progress, whole or not at all.

use std::path::{Path, PathBuf};

use bonsai_git::{Git, HeadRef, InProgress, OperationAction, Repository, Undo, undo_abort};

fn run(root: &Path, args: &[&str]) -> bonsai_git::Result<String> {
    let git = Git::locate(None).unwrap();
    git.run(&git.command(args.iter().copied()).cwd(root))
        .map(|output| output.stdout_lossy())
}

fn git(root: &Path, args: &[&str]) -> String {
    run(root, args).unwrap()
}

fn write(root: &Path, name: &str, text: impl AsRef<[u8]>) {
    if let Some(folder) = root.join(name).parent() {
        std::fs::create_dir_all(folder).unwrap();
    }
    std::fs::write(root.join(name), text).unwrap();
}

fn read(root: &Path, name: &str) -> String {
    std::fs::read_to_string(root.join(name)).unwrap()
}

fn commit(root: &Path, files: &[(&str, &str)], message: &str) {
    for (name, text) in files {
        write(root, name, text);
    }
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", message]);
}

/// On `main`, with `topic` changing `a.txt` and `deep/new.txt` and then
/// `a.txt` and `c.txt`, and `main` changing `a.txt` and `d.txt`.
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
    let base = [
        ("a.txt", "base\n"),
        ("c.txt", "base\n"),
        ("d.txt", "base\n"),
        ("o.txt", "other\n"),
    ];
    commit(&root, &base, "base");
    git(&root, &["switch", "-qc", "topic"]);
    commit(
        &root,
        &[("a.txt", "topic\n"), ("deep/new.txt", "new\n")],
        "topic one",
    );
    commit(
        &root,
        &[("a.txt", "topic again\n"), ("c.txt", "topic\n")],
        "topic two",
    );
    git(&root, &["switch", "-q", "main"]);
    commit(&root, &[("a.txt", "main\n"), ("d.txt", "main\n")], "main");
    (dir, root, repository)
}

fn stop(root: &Path, args: &[&str]) {
    assert!(run(root, args).is_err(), "{args:?} should stop");
}

/// Everything in the work tree, byte for byte.
fn files(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).unwrap().flatten() {
            let path = entry.path();
            if entry.file_name() == ".git" {
                continue;
            }
            if path.is_symlink() {
                let to = std::fs::read_link(&path).unwrap();
                found.push((path, to.into_os_string().into_encoded_bytes()));
            } else if path.is_dir() {
                folders.push(path);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                found.push((path, bytes));
            }
        }
    }
    found.sort();
    found
}

/// All a person or Git could tell apart.
fn look(root: &Path, repository: &Repository) -> impl PartialEq + std::fmt::Debug + use<> {
    let state = repository.ref_state().unwrap();
    (
        git(root, &["status", "--porcelain=v2", "--branch"]),
        git(root, &["ls-files", "-s"]),
        git(root, &["ls-files", "--resolve-undo"]),
        files(root),
        repository.in_progress(),
        (state.head, state.refs),
    )
}

fn abort(repository: &Repository) -> Undo {
    let saved = repository.save_operation().unwrap().expect("can come back");
    repository
        .resolve_operation(OperationAction::Abort)
        .unwrap();
    assert_eq!(repository.in_progress(), None);
    let after = repository.ref_state().unwrap();
    Undo {
        name: "Abort".into(),
        steps: vec![undo_abort(saved, &after).unwrap()],
    }
}

/// Aborts what is in progress, undoes that, and compares everything.
fn abort_and_back(root: &Path, repository: &Repository) {
    let before = look(root, repository);
    let undo = abort(repository);
    assert_eq!(repository.apply_undo(&undo).unwrap(), None);
    assert_eq!(look(root, repository), before);
    assert!(
        !std::fs::read_dir(repository.git_dir())
            .unwrap()
            .flatten()
            .any(|e| {
                let name = e.file_name();
                name.to_string_lossy().starts_with("bonsai-")
            }),
        "no scratch files stay"
    );
}

/// The undo fails with `why` in its message and changes nothing.
fn refused(root: &Path, repository: &Repository, undo: &Undo, why: &str) {
    let before = look(root, repository);
    let error = repository.apply_undo(undo).unwrap_err().to_string();
    assert!(error.contains(why), "{error}");
    assert_eq!(look(root, repository), before);
}

fn go_on(repository: &Repository) {
    repository
        .resolve_operation(OperationAction::Continue)
        .unwrap();
}

#[test]
fn a_half_resolved_merge() {
    let (_dir, root, repository) = repo();
    stop(&root, &["merge", "topic"]);
    write(&root, "a.txt", "half merged by hand\n");
    write(&root, "untracked.txt", "mine\n");
    write(&root, "staged.txt", "added during the merge\n");
    git(&root, &["add", "staged.txt"]);
    write(&root, "o.txt", "edited and not staged\n");
    abort_and_back(&root, &repository);
    git(&root, &["add", "a.txt"]);
    go_on(&repository);
    assert_eq!(
        git(&root, &["log", "-1", "--format=%s"]).trim(),
        "Merge branch 'topic'"
    );
    assert_eq!(
        git(&root, &["rev-parse", "HEAD^2"]),
        git(&root, &["rev-parse", "topic"])
    );
}

#[test]
fn a_resolved_conflict_can_still_be_opened_again() {
    for ours in [false, true] {
        let (_dir, root, repository) = repo();
        stop(&root, &["merge", "topic"]);
        // As `main` has it, the resolution is no change at all.
        write(&root, "a.txt", if ours { "main\n" } else { "by hand\n" });
        repository.mark_resolved(&["a.txt".into()]).unwrap();
        assert_eq!(
            repository.resolved_conflicts().unwrap(),
            [PathBuf::from("a.txt")]
        );
        abort_and_back(&root, &repository);
        repository.resolve_again(&["a.txt".into()]).unwrap();
        assert!(read(&root, "a.txt").contains("<<<<<<<"));
    }
}

#[test]
fn deleted_and_added_on_both_sides() {
    let (_dir, root, repository) = repo();
    git(&root, &["switch", "-q", "topic"]);
    std::fs::remove_file(root.join("d.txt")).unwrap();
    commit(&root, &[("both.txt", "topic's\n")], "delete d");
    for from in ["main", "topic"] {
        git(&root, &["switch", "-q", "main"]);
        if from == "main" {
            commit(&root, &[("both.txt", "main's\n")], "add both");
        }
        git(&root, &["switch", "-q", from]);
        let other = if from == "main" { "topic" } else { "main" };
        stop(&root, &["merge", other]);
        write(&root, "d.txt", "kept, with an edit\n");
        abort_and_back(&root, &repository);
        git(&root, &["merge", "--abort"]);
        assert_eq!(git(&root, &["status", "--porcelain"]), "");
    }
}

#[test]
fn a_cherry_pick_of_one_commit_and_of_several() {
    for picks in [&["topic"][..], &["main..topic"][..]] {
        let (_dir, root, repository) = repo();
        let mut args = vec!["cherry-pick"];
        args.extend(picks);
        stop(&root, &args);
        write(&root, "a.txt", "picked by hand\n");
        abort_and_back(&root, &repository);
        assert_eq!(repository.in_progress(), Some(InProgress::CherryPick));
    }
}

/// Aborting the second pick also takes back the first, which was done.
#[test]
fn a_cherry_pick_that_made_commits() {
    let (_dir, root, repository) = repo();
    let start = git(&root, &["rev-parse", "main"]);
    stop(&root, &["cherry-pick", "main..topic"]);
    write(&root, "a.txt", "first by hand\n");
    git(&root, &["add", "a.txt"]);
    run(
        &root,
        &["-c", "core.editor=true", "cherry-pick", "--continue"],
    )
    .unwrap_err();
    assert_ne!(git(&root, &["rev-parse", "main"]), start);
    abort_and_back(&root, &repository);
    write(&root, "a.txt", "second by hand\n");
    git(&root, &["add", "a.txt"]);
    go_on(&repository);
    assert_eq!(repository.in_progress(), None);
    assert_eq!(
        git(&root, &["log", "--format=%s", "-3"]),
        "topic two\ntopic one\nmain\n"
    );
}

#[test]
fn a_revert() {
    let (_dir, root, repository) = repo();
    git(&root, &["switch", "-q", "topic"]);
    stop(&root, &["revert", "HEAD~1"]);
    write(&root, "a.txt", "reverted by hand\n");
    abort_and_back(&root, &repository);
    git(&root, &["add", "-A"]);
    go_on(&repository);
    assert_eq!(
        git(&root, &["log", "-1", "--format=%s"]).trim(),
        "Revert \"topic one\""
    );
}

#[test]
fn a_rebase_with_commits_done_and_left() {
    let (_dir, root, repository) = repo();
    git(&root, &["switch", "-q", "topic"]);
    commit(&root, &[("e.txt", "three\n")], "topic three");
    stop(&root, &["rebase", "main"]);
    write(&root, "a.txt", "first by hand\n");
    git(&root, &["add", "a.txt"]);
    run(&root, &["-c", "core.editor=true", "rebase", "--continue"]).unwrap_err();
    write(&root, "a.txt", "second by hand\n");
    git(&root, &["add", "a.txt"]);
    // A hard reset is what aborts a rebase, so these go too.
    write(&root, "o.txt", "edited and not staged\n");
    write(&root, "untracked.txt", "mine\n");
    abort_and_back(&root, &repository);
    write(&root, "o.txt", "other\n");
    go_on(&repository);
    assert_eq!(repository.in_progress(), None);
    assert_eq!(read(&root, "a.txt"), "second by hand\n");
    assert_eq!(git(&root, &["branch", "--show-current"]).trim(), "topic");
    assert_eq!(
        git(&root, &["log", "--format=%s", "-4"]),
        "topic three\ntopic two\ntopic one\nmain\n"
    );
}

/// Line endings Git would convert, a link, a program, and names that need
/// care come back byte for byte.
#[cfg(unix)]
#[test]
fn files_come_back_byte_for_byte() {
    use std::os::unix::fs::PermissionsExt as _;
    let (_dir, root, repository) = repo();
    commit(&root, &[(".gitattributes", "* text=auto\n")], "attributes");
    stop(&root, &["merge", "topic"]);
    write(&root, "a.txt", b"mixed\r\nendings\nand \xff\r\n");
    write(&root, "*odd [name]\u{e9}.txt", "x\r\n");
    write(&root, "run.sh", "#!/bin/sh\n");
    std::fs::set_permissions(root.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink("nowhere", root.join("link")).unwrap();
    git(
        &root,
        &[
            "add",
            "--",
            ":(literal)*odd [name]\u{e9}.txt",
            "run.sh",
            "link",
        ],
    );
    abort_and_back(&root, &repository);
    let mode = root.join("run.sh").metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o111, 0o111);
}

#[test]
fn a_linked_worktree_and_a_detached_head() {
    let (dir, root, _) = repo();
    let linked = dir.path().canonicalize().unwrap().join("linked");
    git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            linked.to_str().unwrap(),
        ],
    );
    let repository = Repository::open(&Git::locate(None).unwrap(), &linked).unwrap();
    stop(&linked, &["merge", "topic"]);
    write(&linked, "a.txt", "by hand\n");
    abort_and_back(&linked, &repository);
    git(&linked, &["merge", "--abort"]);
    stop(&linked, &["rebase", "topic"]);
    abort_and_back(&linked, &repository);
}

#[test]
fn later_work_is_never_written_over() {
    let (_dir, root, repository) = repo();
    stop(&root, &["merge", "topic"]);
    write(&root, "a.txt", "by hand\n");
    write(&root, "note.txt", "staged\n");
    git(&root, &["add", "note.txt"]);
    std::fs::remove_file(root.join("note.txt")).unwrap();
    let undo = abort(&repository);

    write(&root, "a.txt", "edited since\n");
    refused(&root, &repository, &undo, "a.txt was changed since");
    // Staged, then back as it was on disk.
    git(&root, &["add", "a.txt"]);
    write(&root, "a.txt", "main\n");
    refused(&root, &repository, &undo, "a.txt was changed since");
    git(&root, &["reset", "-q", "--hard"]);

    write(&root, "deep/new.txt", "made since\n");
    refused(&root, &repository, &undo, "deep/new.txt was made since");
    // An ignored file too.
    write(&root, ".git/info/exclude", "deep\n");
    refused(&root, &repository, &undo, "deep/new.txt was made since");
    std::fs::remove_dir_all(root.join("deep")).unwrap();
    write(&root, "deep", "a file now\n");
    refused(&root, &repository, &undo, "deep is a file now");
    std::fs::remove_file(root.join("deep")).unwrap();

    git(&root, &["commit", "-q", "--allow-empty", "-m", "since"]);
    refused(&root, &repository, &undo, "Another commit");
    git(&root, &["reset", "-q", "--hard", "HEAD~1"]);
    git(&root, &["switch", "-qc", "elsewhere"]);
    refused(&root, &repository, &undo, "Another commit");
    git(&root, &["switch", "-q", "main"]);

    stop(&root, &["merge", "topic"]);
    refused(&root, &repository, &undo, "in progress");
    git(&root, &["merge", "--abort"]);

    // One the merge deleted on disk but not in the index, made again.
    write(&root, "note.txt", "made since\n");
    // Edits elsewhere are in no one's way.
    write(&root, "o.txt", "edited since\n");
    repository.apply_undo(&undo).unwrap();
    assert_eq!(read(&root, "a.txt"), "by hand\n");
    assert_eq!(read(&root, "o.txt"), "edited since\n");
    assert_eq!(read(&root, "note.txt"), "made since\n");
    assert_eq!(repository.in_progress(), Some(InProgress::Merge));
}

/// A step that fails after the files were written takes them back, and the
/// undo works once what was in the way is gone.
#[test]
fn a_failure_halfway_is_taken_back() {
    for command in ["merge", "rebase", "cherry-pick"] {
        for lock in ["HEAD.lock", "CHERRY_PICK_HEAD.lock", "REBASE_HEAD.lock"] {
            let (_dir, root, repository) = repo();
            stop(
                &root,
                &[command, "main..topic"].map(|arg| {
                    if command != "cherry-pick" && arg == "main..topic" {
                        "topic"
                    } else {
                        arg
                    }
                }),
            );
            write(&root, "a.txt", "by hand\n");
            let before = look(&root, &repository);
            let undo = abort(&repository);
            let aborted = look(&root, &repository);
            write(&root, &format!(".git/{lock}"), "");
            let failed = repository.apply_undo(&undo).is_err();
            if failed {
                assert_eq!(look(&root, &repository), aborted, "{command} {lock}");
                std::fs::remove_file(root.join(".git").join(lock)).unwrap();
                repository.apply_undo(&undo).unwrap();
            }
            assert_eq!(look(&root, &repository), before, "{command} {lock}");
            let needs = match lock {
                "HEAD.lock" | "REBASE_HEAD.lock" => command == "rebase",
                _ => command == "cherry-pick",
            };
            assert!(failed || !needs, "{command} should meet {lock}");
        }
    }
}

#[test]
fn what_cant_come_back_whole_isnt_offered() {
    // Set aside changes, which the abort puts back.
    let (_dir, root, repository) = repo();
    write(&root, "o.txt", "set aside\n");
    stop(&root, &["merge", "--autostash", "topic"]);
    write(&root, "a.txt", "by hand\n");
    assert_eq!(repository.save_operation().unwrap(), None);
    // The resolution is still saved, for Recover Lost Files.
    let blob = git(&root, &["hash-object", "a.txt"]);
    git(&root, &["cat-file", "-e", blob.trim()]);
    git(&root, &["merge", "--abort"]);
    assert_eq!(read(&root, "o.txt"), "set aside\n");
    stop(&root, &["rebase", "--autostash", "topic"]);
    assert_eq!(repository.save_operation().unwrap(), None);
    git(&root, &["rebase", "--abort"]);
    git(&root, &["restore", "o.txt"]);

    // Commands still to run.
    stop(&root, &["rebase", "--exec", "true", "topic"]);
    assert_eq!(repository.save_operation().unwrap(), None);
    git(&root, &["rebase", "--abort"]);

    git(&root, &["bisect", "start"]);
    assert_eq!(repository.save_operation().unwrap(), None);
    git(&root, &["bisect", "reset"]);
    assert_eq!(repository.save_operation().unwrap(), None);
}

/// A submodule's checkout is left alone by both.
#[test]
fn a_submodule_in_conflict() {
    let (dir, root, repository) = repo();
    let inner = dir.path().canonicalize().unwrap().join("inner");
    let other = Repository::init(&Git::locate(None).unwrap(), &inner, Some("main")).unwrap();
    for key in ["user.name", "user.email"] {
        git(other.root(), &["config", key, "ada"]);
    }
    commit(&inner, &[("x", "1\n")], "one");
    git(
        &root,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            inner.to_str().unwrap(),
            "sub",
        ],
    );
    git(&root, &["commit", "-qm", "add sub"]);
    git(&root, &["switch", "-qc", "side"]);
    let sub = root.join("sub");
    for key in ["user.name", "user.email"] {
        git(&sub, &["config", key, "ada"]);
    }
    commit(&sub, &[("x", "side\n")], "side");
    commit(&root, &[("a.txt", "side\n")], "sub to side");
    git(&root, &["switch", "-q", "main"]);
    git(&sub, &["checkout", "-q", "HEAD~1"]);
    commit(&sub, &[("x", "main\n")], "main");
    commit(&root, &[("a.txt", "main two\n")], "sub to main");
    stop(&root, &["merge", "side"]);
    write(&root, "sub/x", "edited inside\n");
    abort_and_back(&root, &repository);
    assert_eq!(read(&root, "sub/x"), "edited inside\n");
}

#[test]
fn nothing_to_undo_when_another_branch_is_out() {
    let (_dir, root, repository) = repo();
    stop(&root, &["merge", "topic"]);
    let saved = repository.save_operation().unwrap().unwrap();
    let mut after = repository.ref_state().unwrap();
    assert_eq!(undo_abort(saved.clone(), &after), None, "still in progress");
    after.busy = false;
    after.head = HeadRef::Branch("topic".into(), None);
    assert_eq!(undo_abort(saved, &after), None);
}

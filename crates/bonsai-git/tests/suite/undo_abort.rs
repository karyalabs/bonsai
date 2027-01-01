//! Undoing Abort brings back what was in progress, whole or not at all.

use std::path::{Path, PathBuf};

use bonsai_git::{Git, HeadRef, InProgress, OperationAction, Repository, Undo};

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
        steps: vec![repository.undo_abort(saved, &after).unwrap()],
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
    refused(&root, &repository, &undo, "a.txt was staged since");
    git(&root, &["reset", "-q", "--hard"]);
    // It would become part of the merge.
    write(&root, "o.txt", "for another commit\n");
    git(&root, &["add", "o.txt"]);
    refused(&root, &repository, &undo, "o.txt was staged since");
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
    assert_eq!(
        repository.undo_abort(saved.clone(), &after),
        None,
        "still in progress"
    );
    after.busy = false;
    after.head = HeadRef::Branch("topic".into(), None);
    assert_eq!(repository.undo_abort(saved, &after), None);
}

fn exec(root: &Path, name: &str, script: &str) -> String {
    use std::os::unix::fs::PermissionsExt as _;
    let path = root.join(".git").join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_str().unwrap().to_owned()
}

/// `dir/f` becomes `dir`, a link to `to`, on topic.
fn folder_to_link(to: &str) -> (tempfile::TempDir, PathBuf, Repository) {
    let (dir, root, repository) = repo();
    commit(&root, &[("dir/f", "f\n")], "dir on main");
    git(&root, &["switch", "-qc", "linked"]);
    std::fs::remove_dir_all(root.join("dir")).unwrap();
    std::os::unix::fs::symlink(to, root.join("dir")).unwrap();
    commit(&root, &[("a.txt", "linked\n")], "link");
    git(&root, &["switch", "-q", "main"]);
    commit(&root, &[("a.txt", "main again\n")], "main again");
    (dir, root, repository)
}

#[test]
fn folder_replaced_by_link_merge() {
    let (_d, root, repository) = folder_to_link("elsewhere");
    stop(&root, &["merge", "linked"]);
    abort_and_back(&root, &repository);
}

#[test]
fn folder_replaced_by_file_merge() {
    let (_d, root, repository) = repo();
    commit(&root, &[("dir/f", "f\n")], "dir on main");
    git(&root, &["switch", "-qc", "filed"]);
    std::fs::remove_dir_all(root.join("dir")).unwrap();
    commit(&root, &[("a.txt", "x\n"), ("dir", "file\n")], "file");
    git(&root, &["switch", "-q", "main"]);
    commit(&root, &[("a.txt", "main again\n")], "main again");
    stop(&root, &["merge", "filed"]);
    abort_and_back(&root, &repository);
}

#[test]
fn file_replaced_by_folder_merge() {
    let (_d, root, repository) = repo();
    git(&root, &["switch", "-qc", "foldered"]);
    std::fs::remove_file(root.join("c.txt")).unwrap();
    commit(&root, &[("a.txt", "x\n"), ("c.txt/in", "in\n")], "folder");
    git(&root, &["switch", "-q", "main"]);
    commit(&root, &[("a.txt", "main again\n")], "main again");
    stop(&root, &["merge", "foldered"]);
    abort_and_back(&root, &repository);
}

#[test]
fn file_replaced_by_folder_rebase() {
    let (_d, root, repository) = repo();
    git(&root, &["switch", "-qc", "foldered"]);
    std::fs::remove_file(root.join("c.txt")).unwrap();
    commit(&root, &[("c.txt/in", "in\n")], "folder");
    commit(&root, &[("a.txt", "x\n")], "a");
    git(&root, &["switch", "-q", "main"]);
    commit(&root, &[("a.txt", "main again\n")], "main again");
    git(&root, &["switch", "-q", "foldered"]);
    // Only the folder's commit is done and a's stops.
    stop(&root, &["rebase", "main"]);
    abort_and_back(&root, &repository);
}

#[test]
fn directory_file_conflict() {
    let (_d, root, repository) = repo();
    git(&root, &["switch", "-qc", "foldered"]);
    commit(&root, &[("n/in", "in\n")], "folder");
    git(&root, &["switch", "-q", "main"]);
    commit(&root, &[("n", "a file\n")], "file");
    stop(&root, &["merge", "foldered"]);
    abort_and_back(&root, &repository);
}

#[test]
fn rename_conflict() {
    let (_d, root, repository) = repo();
    git(&root, &["switch", "-qc", "r1"]);
    git(&root, &["mv", "c.txt", "r1.txt"]);
    git(&root, &["commit", "-qm", "r1"]);
    git(&root, &["switch", "-q", "main"]);
    git(&root, &["mv", "c.txt", "r2.txt"]);
    git(&root, &["commit", "-qm", "r2"]);
    stop(&root, &["merge", "r1"]);
    abort_and_back(&root, &repository);
}

/// Stops a merge that brings files of `filter` in, and breaks that filter
/// once the merge is aborted. Also returns how the merge looked.
fn with_broken_filter(root: &Path, repository: &Repository, filter: &str) -> (Undo, String) {
    let smudge = exec(
        root,
        "smudge",
        "[ -e \"$(dirname \"$0\")/broken\" ] && exit 1; cat",
    );
    for (key, value) in [
        ("clean", "cat"),
        ("smudge", smudge.as_str()),
        ("required", "true"),
    ] {
        git(root, &["config", &format!("filter.{filter}.{key}"), value]);
    }
    let attributes = format!("deep/* filter={filter}\n");
    write(root, ".git/info/attributes", &attributes);
    stop(root, &["merge", "topic"]);
    write(root, "a.txt", "by hand\n");
    let before = format!("{:?}", look(root, repository));
    let undo = abort(repository);
    write(root, ".git/broken", "");
    (undo, before)
}

/// Git LFS fails while files are written when it no longer has one of them.
/// That leaves nothing half done.
#[test]
fn smudge_fails_halfway() {
    let (_d, root, repository) = repo();
    let (undo, before) = with_broken_filter(&root, &repository, "lfs");
    refused(&root, &repository, &undo, "");
    std::fs::remove_file(root.join(".git/broken")).unwrap();
    repository.apply_undo(&undo).unwrap();
    assert_eq!(format!("{:?}", look(&root, &repository)), before);
}

/// Files of any other filter come back from Bonsai's own copies, so a filter
/// that fails is not in the way.
#[test]
fn a_broken_filter_is_not_needed() {
    let (_d, root, repository) = repo();
    let (undo, before) = with_broken_filter(&root, &repository, "f");
    repository.apply_undo(&undo).unwrap();
    assert_eq!(format!("{:?}", look(&root, &repository)), before);
}

#[test]
fn intent_to_add_rebase() {
    let (_d, root, repository) = repo();
    git(&root, &["switch", "-q", "topic"]);
    stop(&root, &["rebase", "main"]);
    write(&root, "ita.txt", "content\n");
    git(&root, &["add", "-N", "ita.txt"]);
    abort_and_back(&root, &repository);
}

#[test]
fn untracked_folder_over_a_file_rebase() {
    let (_d, root, repository) = repo();
    git(&root, &["switch", "-q", "topic"]);
    stop(&root, &["rebase", "main"]);
    std::fs::remove_file(root.join("o.txt")).unwrap();
    write(&root, "o.txt/precious", "mine\n");
    abort_and_back(&root, &repository);
}

#[test]
fn link_over_a_folder_by_hand_rebase() {
    let (_d, root, repository) = repo();
    commit(&root, &[("dir/f", "f\n")], "dir on main");
    git(&root, &["switch", "-q", "topic"]);
    stop(&root, &["rebase", "main"]);
    std::fs::remove_dir_all(root.join("dir")).unwrap();
    write(&root, "other/f", "the other\n");
    std::os::unix::fs::symlink("other", root.join("dir")).unwrap();
    abort_and_back(&root, &repository);
}

fn with_sub(ignore: &str, recurse: bool) -> (tempfile::TempDir, PathBuf, Repository) {
    let (dir, root, repository) = repo();
    let inner = dir.path().canonicalize().unwrap().join("inner");
    Repository::init(&Git::locate(None).unwrap(), &inner, Some("main")).unwrap();
    for key in ["user.name", "user.email"] {
        git(&inner, &["config", key, "ada"]);
    }
    commit(&inner, &[("x", "1\n")], "one");
    commit(&inner, &[("x", "2\n")], "two");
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
    git(&root.join("sub"), &["checkout", "-q", "HEAD~1"]);
    if !ignore.is_empty() {
        git(
            &root,
            &[
                "config",
                "-f",
                ".gitmodules",
                "submodule.sub.ignore",
                ignore,
            ],
        );
    }
    git(&root, &["add", "-f", ".gitmodules", "sub"]);
    git(&root, &["commit", "-qm", "add sub"]);
    git(&root, &["switch", "-qc", "bump"]);
    git(&root.join("sub"), &["checkout", "-q", "main"]);
    write(&root, "a.txt", "bump\n");
    git(&root, &["add", "-f", "a.txt"]);
    let two = git(&root.join("sub"), &["rev-parse", "HEAD"]);
    git(
        &root,
        &[
            "update-index",
            "--cacheinfo",
            &format!("160000,{},sub", two.trim()),
        ],
    );
    git(&root, &["commit", "-qm", "bump sub"]);
    git(&root, &["switch", "-q", "main"]);
    git(&root.join("sub"), &["checkout", "-q", "HEAD~1"]);
    commit(&root, &[("a.txt", "main two\n")], "main two");
    if recurse {
        git(&root, &["config", "submodule.recurse", "true"]);
    }
    (dir, root, repository)
}

#[test]
fn ignored_submodule_bump() {
    let (_d, root, repository) = with_sub("all", false);
    stop(&root, &["merge", "bump"]);
    write(&root, "a.txt", "both\n");
    git(&root, &["add", "a.txt"]);
    let want = git(&root, &["rev-parse", "bump:sub"]);
    assert_eq!(git(&root, &["rev-parse", ":sub"]), want);
    let undo = abort(&repository);
    repository.apply_undo(&undo).unwrap();
    go_on(&repository);
    assert_eq!(git(&root, &["rev-parse", "HEAD:sub"]), want);
}

#[test]
fn plain_submodule_bump() {
    let (_d, root, repository) = with_sub("", false);
    stop(&root, &["merge", "bump"]);
    abort_and_back(&root, &repository);
}

#[test]
fn recursed_submodule_bump() {
    let (_d, root, repository) = with_sub("", true);
    stop(&root, &["merge", "bump"]);
    abort_and_back(&root, &repository);
}

#[test]
fn submodule_added_by_the_other_side() {
    let (_d, root, repository) = with_sub("", false);
    git(&root, &["switch", "-qc", "old", "main~2"]);
    commit(&root, &[("a.txt", "old\n")], "old");
    std::fs::remove_dir_all(root.join("sub")).ok();
    stop(&root, &["merge", "main"]);
    abort_and_back(&root, &repository);
}

#[test]
fn submodule_removed_by_the_other_side() {
    let (_d, root, repository) = with_sub("", false);
    git(&root, &["switch", "-qc", "gone"]);
    git(&root, &["rm", "-q", "--cached", "sub"]);
    std::fs::rename(root.join("sub"), root.parent().unwrap().join("kept")).unwrap();
    commit(&root, &[("a.txt", "gone\n")], "gone");
    git(&root, &["switch", "-q", "main"]);
    std::fs::remove_dir_all(root.join("sub")).unwrap();
    std::fs::rename(root.parent().unwrap().join("kept"), root.join("sub")).unwrap();
    commit(&root, &[("a.txt", "main three\n")], "three");
    stop(&root, &["merge", "gone"]);
    abort_and_back(&root, &repository);
}

/// Finishing the rebase would move `lower` under the other worktree.
#[test]
fn updated_ref_checked_out_elsewhere() {
    let (dir, root, repository) = repo();
    git(&root, &["branch", "lower", "topic~1"]);
    git(&root, &["switch", "-q", "topic"]);
    git(&root, &["config", "rebase.updateRefs", "true"]);
    stop(&root, &["rebase", "main"]);
    abort_and_back(&root, &repository);
    if !root.join(".git/rebase-merge/update-refs").exists() {
        return; // Git before 2.38.
    }
    let undo = abort(&repository);
    let linked = dir.path().canonicalize().unwrap().join("linked");
    git(
        &root,
        &["worktree", "add", "-q", linked.to_str().unwrap(), "lower"],
    );
    refused(&root, &repository, &undo, "would move lower");
}

/// Edits since the abort in a file flagged so that Git does not look.
#[test]
fn hidden_edits_since() {
    for flag in ["--assume-unchanged", "--skip-worktree"] {
        for crlf in [false, true] {
            let (_d, root, repository) = repo();
            commit(&root, &[(".gitattributes", "* text=auto\n")], "attributes");
            stop(&root, &["merge", "topic"]);
            write(&root, "a.txt", if crlf { "main\r\n" } else { "by hand\n" });
            let undo = abort(&repository);
            git(&root, &["update-index", flag, "a.txt"]);
            write(&root, "a.txt", "mine since\n");
            refused(&root, &repository, &undo, "a.txt was changed since");
            assert_eq!(read(&root, "a.txt"), "mine since\n", "{flag} {crlf}");
        }
    }
}

#[test]
fn rebase_root() {
    let (_d, root, repository) = repo();
    git(&root, &["switch", "-q", "topic"]);
    stop(&root, &["rebase", "--root", "--onto", "main"]);
    abort_and_back(&root, &repository);
}

/// Every stop of an interactive rebase ends the same with and without an
/// abort and its undo in the middle.
#[test]
fn interactive_stops_end_the_same() {
    for kind in [
        "squash",
        "fixup",
        "fixup -C",
        "edit",
        "reword",
        "break",
        "squash-clean",
    ] {
        let mut ends = Vec::new();
        for undone in [false, true] {
            let (_d, root, repository) = repo();
            git(&root, &["switch", "-q", "topic"]);
            commit(&root, &[("e.txt", "three\n")], "topic three");
            let editor = exec(
                &root,
                "todo",
                &match kind {
                    "break" => "perl -i -pe '$_ .= \"break\\n\" if $. == 1' \"$1\"".to_owned(),
                    // Out of order, so that it stops over a conflict.
                    "squash" | "fixup" | "fixup -C" => format!(
                        "perl -0777 -i -pe 's/^pick (.*)\\n(.*)\\n/$2\\n{kind} $1\\n/' \"$1\""
                    ),
                    "squash-clean" => {
                        "perl -i -pe 's/^pick/edit/ if $. == 2; s/^pick/squash/ if $. == 3' \"$1\""
                            .to_owned()
                    }
                    kind => format!("perl -i -pe 's/^pick/{kind}/ if $. == 2' \"$1\""),
                },
            );
            let base = git(&root, &["merge-base", "main", "topic"]);
            let message = exec(&root, "msg", "exit 1");
            let program = Git::locate(None)
                .unwrap()
                .with_env("GIT_EDITOR", message.as_str())
                .with_env("GIT_SEQUENCE_EDITOR", editor.as_str());
            let started = program.run(&program.command(["rebase", "-i", base.trim()]).cwd(&root));
            assert_eq!(
                repository.in_progress(),
                Some(InProgress::Rebase),
                "{kind} {started:?}"
            );
            for _ in 0..6 {
                if repository.in_progress().is_none() {
                    break;
                }
                if undone {
                    abort_and_back(&root, &repository);
                }
                if !git(&root, &["ls-files", "-u"]).is_empty() {
                    write(&root, "a.txt", "resolved\n");
                    git(&root, &["add", "-A"]);
                }
                let _ = run(&root, &["-c", "core.editor=true", "rebase", "--continue"]);
            }
            assert_eq!(repository.in_progress(), None, "{kind}");
            ends.push(git(&root, &["log", "--format=%T %B%an", "topic"]));
        }
        assert_eq!(ends[0], ends[1], "{kind}");
    }
}

#[test]
fn octopus_and_no_commit() {
    let (_d, root, repository) = repo();
    for n in ["x", "y"] {
        git(&root, &["switch", "-qc", n, "main"]);
        commit(&root, &[(&format!("{n}.txt"), n)], n);
    }
    git(&root, &["switch", "-q", "main"]);
    git(&root, &["merge", "--no-commit", "--no-ff", "x", "y"]);
    abort_and_back(&root, &repository);
    go_on(&repository);
    assert_eq!(
        git(&root, &["log", "-1", "--format=%P"])
            .split_whitespace()
            .count(),
        3
    );
}

#[test]
fn hand_commits_while_stopped() {
    let (_d, root, repository) = repo();
    git(&root, &["switch", "-q", "topic"]);
    stop(&root, &["rebase", "main"]);
    write(&root, "a.txt", "m\n");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "by hand"]);
    commit(&root, &[("extra.txt", "e\n")], "extra by hand");
    write(&root, "extra.txt", "unstaged\n");
    abort_and_back(&root, &repository);
}

#[test]
fn odd_names() {
    for name in ["new\nline.txt", "Icon\r", "\"c.txt\"", "-n", ":x", "a b\tc"] {
        let (_d, root, repository) = repo();
        stop(&root, &["merge", "topic"]);
        write(&root, name, "odd\n");
        git(&root, &["add", "-A"]);
        abort_and_back(&root, &repository);
    }
}

#[test]
fn auto_merge_comes_back() {
    let (_d, root, repository) = repo();
    stop(&root, &["merge", "topic"]);
    let before = repository.auto_merge();
    let undo = abort(&repository);
    repository.apply_undo(&undo).unwrap();
    assert_eq!(repository.auto_merge(), before);
}

#[test]
fn index_shapes() {
    for (key, value) in [
        ("core.splitIndex", "true"),
        ("index.version", "4"),
        ("core.untrackedCache", "true"),
        ("diff.noprefix", "true"),
        ("diff.relative", "true"),
        ("core.safecrlf", "true"),
        ("diff.ignoreSubmodules", "all"),
        ("core.fileMode", "false"),
        ("core.symlinks", "false"),
        ("core.ignoreCase", "true"),
    ] {
        let (_d, root, repository) = repo();
        git(&root, &["config", key, value]);
        git(&root, &["update-index", "--force-write-index"]);
        stop(&root, &["merge", "topic"]);
        write(&root, "a.txt", "by hand\n");
        abort_and_back(&root, &repository);
    }
}

/// A repository over SHA-256, and a submodule's own work tree.
#[test]
fn sha256() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    git(
        &root,
        &["init", "-q", "-b", "main", "--object-format=sha256"],
    );
    git(&root, &["config", "user.name", "a"]);
    git(&root, &["config", "user.email", "a"]);
    commit(&root, &[("a", "1\n"), ("r", "r\n")], "one");
    git(&root, &["switch", "-qc", "t"]);
    commit(&root, &[("a", "t\n"), ("n", "n\n")], "t");
    git(&root, &["switch", "-q", "main"]);
    commit(&root, &[("a", "m\n")], "m");
    let repository = Repository::open(&Git::locate(None).unwrap(), &root).unwrap();
    stop(&root, &["merge", "t"]);
    abort_and_back(&root, &repository);
    write(&root, "a", "both\n");
    repository.mark_resolved(&["a".into()]).unwrap();
    abort_and_back(&root, &repository);
}

/// Staged, and again with other words on disk, for a rebase's hard reset.
#[test]
fn staged_version_differs_from_disk_rebase() {
    let (_d, root, repository) = repo();
    git(&root, &["switch", "-q", "topic"]);
    stop(&root, &["rebase", "main"]);
    write(&root, "o.txt", "staged\n");
    write(&root, "fresh.txt", "staged\n");
    git(&root, &["add", "o.txt", "fresh.txt"]);
    write(&root, "o.txt", "on disk\n");
    write(&root, "fresh.txt", "on disk\n");
    abort_and_back(&root, &repository);
}

/// What can't come back isn't offered: the abort leaves the pick's steps
/// there, and Git doesn't show edits to a file with these flags.
#[test]
fn a_sequence_left_over_and_hidden_files_arent_offered() {
    let (_d, root, repository) = repo();
    git(&root, &["switch", "-q", "topic"]);
    stop(&root, &["rebase", "main"]);
    write(&root, "a.txt", "m\n");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "by hand"]);
    stop(&root, &["cherry-pick", "main..topic"]);
    let saved = repository.save_operation().unwrap().unwrap();
    repository
        .resolve_operation(OperationAction::Abort)
        .unwrap();
    let after = repository.ref_state().unwrap();
    assert_eq!(repository.undo_abort(saved, &after), None);

    for flag in ["--assume-unchanged", "--skip-worktree"] {
        let (_d, root, repository) = repo();
        stop(&root, &["merge", "topic"]);
        git(&root, &["update-index", flag, "c.txt"]);
        assert_eq!(repository.save_operation().unwrap(), None, "{flag}");
    }
}

/// Git refuses an abort that would lose an edit, and Abort says so.
#[test]
fn an_abort_git_refuses_is_an_error() {
    let (_d, root, repository) = repo();
    stop(&root, &["merge", "topic"]);
    write(&root, "c.txt", "edited after Git merged it\n");
    let before = look(&root, &repository);
    let refused = repository.resolve_operation(OperationAction::Abort);
    assert!(refused.unwrap_err().to_string().contains("c.txt"));
    assert_eq!(look(&root, &repository), before);
}

/// Another Git at work is waited for, not written past.
#[test]
fn a_locked_index_is_left_alone() {
    let (_d, root, repository) = repo();
    stop(&root, &["merge", "topic"]);
    let undo = abort(&repository);
    write(&root, ".git/index.lock", "");
    refused(&root, &repository, &undo, "Another Git command");
    assert!(root.join(".git/index.lock").exists());
    std::fs::remove_file(root.join(".git/index.lock")).unwrap();
    repository.apply_undo(&undo).unwrap();
}

/// On a Mac's disk, the old name is there when the new one is looked for.
/// Git leaves the old one on such a disk; the person may have corrected it.
#[test]
fn a_rename_of_case_alone() {
    for by_hand in [false, true] {
        let (_d, root, repository) = repo();
        commit(&root, &[("dir/Readme.md", "read\n")], "readme");
        git(&root, &["switch", "-qc", "cased"]);
        git(&root, &["mv", "dir/Readme.md", "dir/README.md"]);
        commit(&root, &[("a.txt", "cased\n")], "cased");
        git(&root, &["switch", "-q", "main"]);
        commit(&root, &[("a.txt", "main again\n")], "main again");
        stop(&root, &["merge", "cased"]);
        if by_hand {
            let new = root.join("dir/README.md");
            let aside = root.join("dir/aside");
            std::fs::rename(&new, &aside).unwrap();
            std::fs::rename(&aside, &new).unwrap();
        }
        abort_and_back(&root, &repository);
    }
}

/// What is there by then is the person's own, and ignored.
/// `topic` stops tracking `d.txt` and ignores it, as for a local settings
/// file. While the merge is stopped the person has their own `d.txt`.
#[test]
fn a_file_the_other_side_stopped_tracking() {
    for command in ["merge", "cherry-pick"] {
        let (_d, root, repository) = repo();
        git(&root, &["switch", "-qc", "untrack"]);
        git(&root, &["rm", "-q", "--cached", "d.txt"]);
        commit(
            &root,
            &[(".gitignore", "d.txt\n"), ("a.txt", "untrack\n")],
            "untrack d",
        );
        std::fs::remove_file(root.join("d.txt")).unwrap();
        git(&root, &["switch", "-q", "main"]);
        git(&root, &["reset", "-q", "--hard"]);
        commit(&root, &[("a.txt", "main again\n")], "main again");
        stop(&root, &[command, "untrack"]);
        write(&root, "d.txt", "my own settings\n");
        let before = look(&root, &repository);
        let undo = abort(&repository);
        repository.apply_undo(&undo).unwrap();
        assert_eq!(look(&root, &repository), before, "{command}");
    }
}

/// An ignored file that a later commit of the rebase has too.
#[test]
fn an_ignored_file_a_later_commit_adds() {
    let (_d, root, repository) = repo();
    git(&root, &["switch", "-q", "topic"]);
    commit(&root, &[("later.txt", "committed\n")], "topic three");
    write(&root, ".git/info/exclude", "later.txt\n");
    stop(&root, &["rebase", "main"]);
    write(&root, "later.txt", "my own\n");
    abort_and_back(&root, &repository);
}

#[test]
fn announced_then_deleted() {
    let (_d, root, repository) = repo();
    git(&root, &["switch", "-q", "topic"]);
    stop(&root, &["rebase", "main"]);
    write(&root, "ita.txt", "x\n");
    git(&root, &["add", "-N", "ita.txt"]);
    std::fs::remove_file(root.join("ita.txt")).unwrap();
    let undo = abort(&repository);
    repository.apply_undo(&undo).unwrap();
    assert_eq!(repository.in_progress(), Some(InProgress::Rebase));
    assert!(!root.join("ita.txt").exists());
}

/// A link made by hand over a folder the rebase's branch has.
#[test]
fn a_link_over_a_folder_of_the_branch() {
    let (_d, root, repository) = repo();
    git(&root, &["switch", "-q", "topic"]);
    commit(
        &root,
        &[("dir/f", "f\n"), ("a.txt", "three\n")],
        "topic three",
    );
    git(&root, &["switch", "-q", "main"]);
    commit(&root, &[("dir/f", "f\n")], "dir on main");
    git(&root, &["switch", "-q", "topic"]);
    stop(&root, &["rebase", "main"]);
    std::fs::remove_dir_all(root.join("dir")).unwrap();
    std::os::unix::fs::symlink("/somewhere/else", root.join("dir")).unwrap();
    abort_and_back(&root, &repository);
}

/// `git rm --cached` of a file that a later commit of the rebase deletes.
#[test]
fn a_file_the_abort_leaves_behind() {
    let (_d, root, repository) = repo();
    git(&root, &["switch", "-q", "topic"]);
    std::fs::remove_file(root.join("o.txt")).unwrap();
    commit(&root, &[], "delete o");
    stop(&root, &["rebase", "main"]);
    git(&root, &["rm", "-q", "--cached", "o.txt"]);
    abort_and_back(&root, &repository);
}

/// `git diff` doesn't show line endings it converts, or what a filter drops,
/// as nbstripout does with a notebook's results.
#[test]
fn edits_git_doesnt_see() {
    for (attribute, mine) in [
        ("text=auto", "cell\r\n"),
        ("filter=strip", "cell\nresult of an hour\n"),
    ] {
        let (_d, root, repository) = repo();
        git(&root, &["config", "filter.strip.clean", "sed /^result/d"]);
        git(&root, &["config", "filter.strip.smudge", "cat"]);
        write(&root, ".git/info/attributes", format!("* {attribute}\n"));
        git(&root, &["switch", "-qc", "cells", "main~1"]);
        commit(&root, &[("c.txt", "cell\n")], "cell");
        commit(&root, &[("a.txt", "cells\n")], "stops");
        stop(&root, &["rebase", "main"]);
        write(&root, "c.txt", mine);
        // Whether status lists it depends on when Git last read it.
        let undo = abort(&repository);
        assert_eq!(read(&root, "c.txt"), "cell\n");
        repository.apply_undo(&undo).unwrap();
        assert_eq!(read(&root, "c.txt"), mine);
    }
}

/// On `picks`, one commit stops tracking `d.txt`, ignores it and changes
/// `c.txt`, and the next conflicts with `main`, which is checked out.
fn picks() -> (tempfile::TempDir, PathBuf, Repository) {
    let (dir, root, repository) = repo();
    git(&root, &["switch", "-qc", "picks"]);
    git(&root, &["rm", "-q", "--cached", "d.txt"]);
    commit(
        &root,
        &[(".gitignore", "d.txt\n"), ("c.txt", "picked\n")],
        "untrack d",
    );
    commit(&root, &[("a.txt", "picks\n")], "stops");
    git(&root, &["switch", "-qf", "main"]);
    commit(&root, &[("a.txt", "main again\n")], "main again");
    (dir, root, repository)
}

/// Line endings hide the edit from `git diff`, and adding the file makes Git
/// take it for unchanged. The abort goes back past a commit that changed it.
#[test]
fn hidden_edits_git_has_read() {
    for add in [false, true] {
        let (_d, root, repository) = repo();
        write(&root, ".git/info/attributes", "* text=auto\n");
        git(&root, &["switch", "-q", "topic"]);
        stop(&root, &["rebase", "main"]);
        write(&root, "d.txt", "main\r\n");
        if add {
            git(&root, &["add", "-A"]);
            abort_and_back(&root, &repository);
        } else {
            // Git calls it changed until it reads it again, as the undo does.
            let before = files(&root);
            repository.apply_undo(&abort(&repository)).unwrap();
            assert_eq!(files(&root), before);
        }
    }
    let (_d, root, repository) = picks();
    write(&root, ".git/info/attributes", "* text=auto\n");
    stop(&root, &["cherry-pick", "main..picks"]);
    write(&root, "c.txt", "picked\r\n");
    git(&root, &["add", "-A"]);
    abort_and_back(&root, &repository);
}

/// The abort puts the tracked file back over the person's own.
#[test]
fn a_file_an_earlier_pick_stopped_tracking() {
    let (_d, root, repository) = picks();
    stop(&root, &["cherry-pick", "main..picks"]);
    write(&root, "d.txt", "my own settings\n");
    abort_and_back(&root, &repository);

    // Reverting the commit that began to track it.
    let (_d, root, repository) = repo();
    write(&root, ".git/info/exclude", "s.txt\n");
    commit(&root, &[("a.txt", "one\n")], "one");
    write(&root, "s.txt", "shared\n");
    git(&root, &["add", "-f", "s.txt"]);
    git(&root, &["commit", "-qm", "track s"]);
    commit(&root, &[("a.txt", "two\n")], "two");
    stop(&root, &["revert", "--no-edit", "HEAD~1", "HEAD~2"]);
    assert!(!root.join("s.txt").exists());
    write(&root, "s.txt", "my own settings\n");
    abort_and_back(&root, &repository);
}

/// An edit since the abort that `git diff` doesn't show stops the undo. A
/// file written again as it was doesn't.
#[test]
fn a_hidden_edit_since_the_abort() {
    let (_d, root, repository) = repo();
    write(&root, ".git/info/attributes", "* text=auto\n");
    stop(&root, &["merge", "topic"]);
    let before = look(&root, &repository);
    let undo = abort(&repository);
    write(&root, "c.txt", "base\r\n");
    refused(&root, &repository, &undo, "c.txt was changed since");
    git(&root, &["add", "-A"]);
    refused(&root, &repository, &undo, "c.txt was changed since");
    std::fs::remove_file(root.join("c.txt")).unwrap();
    refused(&root, &repository, &undo, "c.txt was changed since");
    write(&root, "c.txt", "base\n");
    repository.apply_undo(&undo).unwrap();
    assert_eq!(look(&root, &repository), before);
}

/// Git checks these out with other line endings than it keeps.
#[test]
fn files_git_checked_out_again_since_the_abort() {
    let (_d, root, repository) = repo();
    write(&root, ".git/info/attributes", "* text eol=crlf\n");
    git(&root, &["switch", "-q", "topic"]);
    git(&root, &["switch", "-q", "main"]);
    stop(&root, &["merge", "topic"]);
    let before = look(&root, &repository);
    let undo = abort(&repository);
    git(&root, &["switch", "-q", "topic"]);
    git(&root, &["switch", "-q", "main"]);
    repository.apply_undo(&undo).unwrap();
    assert_eq!(look(&root, &repository), before);
}

/// Whether Git has `text` stored.
fn stored(root: &Path, name: &str) -> bool {
    let blob = git(root, &["hash-object", "--no-filters", name]);
    run(root, &["cat-file", "-e", blob.trim()]).is_ok()
}

/// A Mac's disk takes no such name.
#[cfg(target_os = "linux")]
#[test]
fn a_name_that_isnt_text_loses_nothing() {
    use std::os::unix::ffi::OsStrExt as _;
    let (_d, root, repository) = repo();
    stop(&root, &["merge", "topic"]);
    write(&root, "a.txt", "an hour of resolving\n");
    let odd = std::ffi::OsStr::from_bytes(b"A caf\xe9.txt");
    std::fs::write(root.join(odd), "odd\n").unwrap();
    git(&root, &["add", "-A", "--", "A*"]);
    assert_eq!(repository.save_operation().unwrap(), None);
    assert!(stored(&root, "a.txt"));
}

/// It can't come back, but the edits it throws away are kept.
#[test]
fn a_rebase_that_applies_patches() {
    let (_d, root, repository) = repo();
    git(&root, &["switch", "-q", "topic"]);
    stop(&root, &["rebase", "--apply", "main"]);
    write(&root, "a.txt", "an hour of resolving\n");
    write(&root, "o.txt", "an hour of editing\n");
    assert_eq!(repository.save_operation().unwrap(), None);
    assert!(stored(&root, "a.txt") && stored(&root, "o.txt"));
}

/// Git would delete the folder, commits and all.
#[test]
fn a_repository_where_the_abort_puts_a_file() {
    for inner in ["d.txt", "d.txt/lib"] {
        let (_d, root, repository) = repo();
        git(&root, &["switch", "-q", "topic"]);
        stop(&root, &["rebase", "main"]);
        std::fs::remove_file(root.join("d.txt")).unwrap();
        let sub = root.join(inner);
        std::fs::create_dir_all(&sub).unwrap();
        git(&sub, &["init", "-q"]);
        let error = repository.save_operation().unwrap_err().to_string();
        assert!(error.contains("d.txt is a folder"), "{error}");
        std::fs::rename(root.join("d.txt"), root.join("mine")).unwrap();
        abort(&repository);
    }
}

/// A rebase of `late` onto `main` that stopped over `a.txt`, with `sub` in
/// both and `current`, a link to it.
fn late() -> (tempfile::TempDir, PathBuf, Repository) {
    let (dir, root, repository) = with_sub("", false);
    std::os::unix::fs::symlink("sub", root.join("current")).unwrap();
    commit(&root, &[], "link");
    git(&root, &["switch", "-qc", "late"]);
    commit(&root, &[("a.txt", "late\n")], "late");
    git(&root, &["switch", "-q", "main"]);
    commit(&root, &[("a.txt", "main late\n")], "main late");
    git(&root, &["switch", "-q", "late"]);
    stop(&root, &["rebase", "main"]);
    (dir, root, repository)
}

/// `submodule.recurse` doesn't let the abort reach edits in a submodule.
#[test]
fn a_rebase_with_edits_in_a_submodule() {
    let (_d, root, repository) = late();
    git(&root, &["config", "submodule.recurse", "true"]);
    write(&root, "sub/x", "my edit\n");
    abort_and_back(&root, &repository);
}

/// Nor in a merge that moved the submodule, where the person has a file the
/// older commit there has too.
#[test]
fn a_merge_with_work_in_a_submodule() {
    for command in ["merge", "cherry-pick"] {
        for own_commit in [false, true] {
            let (_d, root, repository) = with_sub("", true);
            let sub = root.join("sub");
            for key in ["user.name", "user.email"] {
                git(&sub, &["config", key, "ada"]);
            }
            // `bump` moves to a commit without `x`.
            git(&root, &["switch", "-qf", "bump"]);
            git(&sub, &["rm", "-q", "x"]);
            commit(&sub, &[("y", "y\n")], "three");
            git(&root, &["add", "sub"]);
            git(&root, &["commit", "-q", "--amend", "--no-edit"]);
            git(&root, &["switch", "-q", "main"]);
            stop(&root, &[command, "bump"]);
            let staged = git(&root, &["rev-parse", ":sub"]);
            git(&sub, &["checkout", "-q", staged.trim()]);
            if own_commit {
                commit(&sub, &[("y", "fixed\n")], "four");
                git(&root, &["add", "sub"]);
            }
            write(&sub, "x", "an hour of work\n");
            abort_and_back(&root, &repository);
        }
    }
}

/// Git LFS's attributes came with the files: without them, Git would write
/// the files as pointers. Line endings stand in for the filter here.
#[test]
fn attributes_that_come_with_the_files() {
    let attributes = (".gitattributes", "*.bin filter=lfs text eol=crlf\n");
    for command in ["merge", "cherry-pick", "rebase"] {
        let (_d, root, repository) = repo();
        if command != "rebase" {
            git(&root, &["switch", "-qc", "art"]);
        }
        let files = [("a.txt", "art\n"), attributes, ("p.bin", "one\r\n")];
        commit(&root, &files, "art");
        if command == "rebase" {
            git(&root, &["switch", "-q", "topic"]);
            stop(&root, &["rebase", "main"]);
        } else {
            git(&root, &["switch", "-q", "main"]);
            commit(&root, &[("a.txt", "main again\n")], "main again");
            stop(&root, &[command, "art"]);
        }
        abort_and_back(&root, &repository);
    }
}

/// What is in a submodule's place isn't one: it is kept, and the undo isn't
/// offered when a commit has the submodule.
#[test]
fn something_else_in_a_submodules_place() {
    for staged in [false, true] {
        let (_d, root, repository) = late();
        std::fs::remove_dir_all(root.join("sub")).unwrap();
        write(&root, "sub", "a file of mine\n");
        if staged {
            git(&root, &["add", "sub"]);
        }
        assert_eq!(repository.save_operation().unwrap(), None);
        assert!(stored(&root, "sub"));
    }
    let (dir, root, repository) = late();
    std::fs::remove_dir_all(root.join("sub")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("inner"), root.join("sub")).unwrap();
    assert_eq!(repository.save_operation().unwrap(), None);

    // A tracked link that now leads to another repository.
    let (dir, root, repository) = late();
    std::fs::remove_file(root.join("current")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("inner"), root.join("current")).unwrap();
    abort_and_back(&root, &repository);
}

/// The other side put a file where the submodule was.
#[test]
fn a_submodule_replaced_by_a_file() {
    let (_d, root, repository) = with_sub("", false);
    git(&root, &["switch", "-qc", "file"]);
    git(&root, &["rm", "-q", "sub"]);
    commit(&root, &[("a.txt", "file\n"), ("sub", "a file\n")], "file");
    std::fs::remove_file(root.join("sub")).unwrap();
    git(&root, &["switch", "-qf", "main"]);
    commit(&root, &[("a.txt", "main late\n")], "main late");
    stop(&root, &["merge", "file"]);
    write(&root, "sub", "a file, edited\n");
    assert_eq!(repository.save_operation().unwrap(), None);
    assert!(stored(&root, "sub"));
}

/// The other side turned `lib` into a submodule. The abort deletes its
/// folder to put the file back, so what is in there stops it.
#[test]
fn a_file_turned_into_a_submodule() {
    for command in ["merge", "cherry-pick", "rebase"] {
        for (name, checked_out) in [
            ("lib/x", true),
            ("lib/notes", true),
            ("lib/build.o", true),
            ("lib/notes", false),
        ] {
            let (dir, root, repository) = with_sub("", false);
            let inner = dir.path().canonicalize().unwrap().join("inner");
            commit(&root, &[("lib", "a file\n")], "lib");
            git(&root, &["switch", "-qc", "turned"]);
            git(&root, &["rm", "-q", "lib"]);
            let allow = ["-c", "protocol.file.allow=always", "submodule", "-q"];
            let add = ["add", inner.to_str().unwrap(), "lib"];
            git(&root, &[&allow[..], &add].concat());
            commit(&root, &[("a.txt", "turned\n")], "lib is a submodule");
            std::fs::remove_dir_all(root.join("lib")).unwrap();
            git(&root, &["switch", "-qf", "main"]);
            commit(&root, &[("a.txt", "main late\n")], "late");
            stop(&root, &[command, "turned"]);
            if checked_out {
                git(&root, &[&allow[..], &["update", "--init", "lib"]].concat());
                write(&root, ".git/modules/lib/info/exclude", "*.o\n");
                // Nothing of its own yet: it can go, and be checked out again.
                assert_eq!(repository.save_operation().unwrap(), None);
            }
            write(&root, name, "an hour of work\n");
            if name == "lib/x" {
                git(
                    &root.join("lib"),
                    &["update-index", "--assume-unchanged", "x"],
                );
            }
            let refuses = || {
                let error = repository.save_operation().unwrap_err().to_string();
                assert!(error.contains("lib is a folder"), "{command}: {error}");
            };
            refuses();
            if name == "lib/x" {
                // A submodule in it, whose commits are nowhere else.
                let lib = root.join("lib");
                git(&lib, &["update-index", "--no-assume-unchanged", "x"]);
                git(&lib, &["checkout", "-q", "x"]);
                let inside = lib.join("nested");
                git(&lib, &["init", "-q", "nested"]);
                let name = ["-c", "user.name=ada", "-c", "user.email=ada"];
                let commit = ["commit", "-q", "--allow-empty", "-m", "nested"];
                git(&inside, &[&name[..], &commit].concat());
                git(&lib, &["add", "nested"]);
                git(&lib, &[&name[..], &commit[..2], &["-m", "add"]].concat());
                assert_eq!(git(&lib, &["status", "--porcelain"]), "");
                refuses();
            }
        }
    }
}

/// An ignored repository where the merge deleted a file.
#[test]
fn an_ignored_repository_where_a_merge_deleted_a_file() {
    for command in ["merge", "cherry-pick"] {
        for inner in ["tools", "tools/lib"] {
            let (_d, root, repository) = repo();
            commit(&root, &[("tools", "a script\n")], "tools");
            git(&root, &["switch", "-qc", "gone"]);
            git(&root, &["rm", "-q", "tools"]);
            commit(
                &root,
                &[("a.txt", "gone\n"), (".gitignore", "/tools/\n")],
                "a folder now",
            );
            git(&root, &["switch", "-q", "main"]);
            commit(&root, &[("a.txt", "main again\n")], "main again");
            stop(&root, &[command, "gone"]);
            std::fs::create_dir_all(root.join(inner)).unwrap();
            git(&root.join(inner), &["init", "-q"]);
            let error = repository.save_operation().unwrap_err().to_string();
            assert!(error.contains("tools is a folder"), "{error}");
        }
    }
}

/// A rebase's abort takes back edits Git was told not to look for.
#[test]
fn an_edit_marked_assume_unchanged() {
    for args in [&["rebase", "main"][..], &["rebase", "--apply", "main"]] {
        let (_d, root, repository) = repo();
        git(&root, &["switch", "-q", "topic"]);
        write(&root, "o.txt", "my local settings\n");
        git(&root, &["update-index", "--assume-unchanged", "o.txt"]);
        stop(&root, args);
        assert_eq!(repository.save_operation().unwrap(), None);
        assert!(stored(&root, "o.txt"));
    }
    // One that wasn't edited is in nobody's way.
    let (_d, root, repository) = repo();
    git(&root, &["switch", "-q", "topic"]);
    git(&root, &["update-index", "--assume-unchanged", "o.txt"]);
    stop(&root, &["rebase", "main"]);
    abort_and_back(&root, &repository);
}

/// The abort leaves a file whose line endings hide an edit, and an undo that
/// fails moves it away and back. That isn't a change since the abort.
#[test]
fn undone_again_after_a_failure() {
    let (_d, root, repository) = repo();
    write(&root, ".git/info/attributes", "* text=auto\n");
    git(&root, &["switch", "-q", "topic"]);
    stop(&root, &["rebase", "main"]);
    write(&root, "deep/new.txt", "new\r\n");
    git(&root, &["add", "deep/new.txt"]);
    let before = look(&root, &repository);
    let undo = abort(&repository);
    write(&root, ".git/REBASE_HEAD.lock", "");
    refused(&root, &repository, &undo, "");
    std::fs::remove_file(root.join(".git/REBASE_HEAD.lock")).unwrap();
    repository.apply_undo(&undo).unwrap();
    assert_eq!(look(&root, &repository), before);
}

/// `git add -N` of a file the last commit has, conflicted or taken out.
#[test]
fn announced_over_a_committed_file() {
    for (name, take_out) in [("a.txt", false), ("o.txt", true)] {
        let (_d, root, repository) = repo();
        git(&root, &["switch", "-q", "topic"]);
        stop(&root, &["rebase", "main"]);
        if take_out {
            git(&root, &["rm", "-q", "--cached", name]);
        }
        git(&root, &["add", "-N", name]);
        abort_and_back(&root, &repository);
    }
}

#![cfg(unix)]
//! A file's name is a name, not a pattern: `report [1].md` must not also
//! mean `report 1.md`. And two names that share one file on a disk that
//! ignores case stay two names.

use std::{
    fs,
    path::{Path, PathBuf},
};

use bonsai_git::{Git, Repository, Side};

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

#[test]
fn discarding_a_bracketed_file_leaves_its_neighbour_alone() {
    let (_d, root, r) = fixture(&["app/report [1].md", "app/report 1.md"]);
    write(&root, "app/report [1].md", "edit\n");
    write(&root, "app/report 1.md", "a day's work\n");
    let paths = [PathBuf::from("app/report [1].md")];
    let files = r.back_up_files(&paths).unwrap();
    assert_eq!(files.len(), 1);
    r.discard(&paths).unwrap();
    assert_eq!(read(&root, "app/report 1.md"), "a day's work\n");
}

#[test]
fn discarding_a_file_with_a_star_leaves_others_alone() {
    let (_d, root, r) = fixture(&["a*.txt", "a (1).txt"]);
    write(&root, "a*.txt", "edit\n");
    write(&root, "a (1).txt", "a day's work\n");
    r.discard(&[PathBuf::from("a*.txt")]).unwrap();
    assert_eq!(read(&root, "a (1).txt"), "a day's work\n");
}

#[test]
fn discarding_a_deleted_bracketed_file_leaves_its_neighbour_alone() {
    let (_d, root, r) = fixture(&["report [1].txt", "report 1.txt"]);
    fs::remove_file(root.join("report [1].txt")).unwrap();
    write(&root, "report 1.txt", "a day's work\n");
    r.discard(&[PathBuf::from("report [1].txt")]).unwrap();
    assert_eq!(read(&root, "report 1.txt"), "a day's work\n");
}

#[test]
fn restoring_a_bracketed_file_leaves_its_neighbour_alone() {
    let (_d, root, r) = fixture(&["app/report [1].md", "app/report 1.md"]);
    write(&root, "app/report 1.md", "a day's work\n");
    r.restore_from("HEAD", &["app/report [1].md".into()])
        .unwrap();
    assert_eq!(read(&root, "app/report 1.md"), "a day's work\n");
}

#[test]
fn taking_a_side_leaves_the_neighbour_alone() {
    let (_d, root, r) = fixture(&["report [1].txt", "report 1.txt"]);
    run(&root, &["switch", "-qc", "topic"]);
    write(&root, "report [1].txt", "topic\n");
    run(&root, &["commit", "-qam", "t"]);
    run(&root, &["switch", "-q", "main"]);
    write(&root, "report [1].txt", "main\n");
    run(&root, &["commit", "-qam", "m"]);
    write(&root, "report 1.txt", "a day's work\n");
    let _ = git().run(&git().command(["merge", "topic"]).cwd(&root));
    assert_eq!(read(&root, "report 1.txt"), "a day's work\n");
    r.resolve_with(&["report [1].txt".into()], Side::Ours)
        .unwrap();
    assert_eq!(read(&root, "report 1.txt"), "a day's work\n");
}

#[test]
fn taking_a_deletion_leaves_the_neighbour_there() {
    let (_d, root, r) = fixture(&["report [1].txt", "report 1.txt"]);
    run(&root, &["switch", "-qc", "topic"]);
    run(&root, &["rm", "-q", "--", ":(literal)report [1].txt"]);
    run(&root, &["commit", "-qam", "t"]);
    run(&root, &["switch", "-q", "main"]);
    write(&root, "report [1].txt", "main\n");
    run(&root, &["commit", "-qam", "m"]);
    let _ = git().run(&git().command(["merge", "topic"]).cwd(&root));
    r.resolve_with(&["report [1].txt".into()], Side::Theirs)
        .unwrap();
    assert_eq!(read(&root, "report 1.txt"), "base\n");
}

#[test]
fn stops_tracking_only_the_named_file() {
    let (_d, root, r) = fixture(&["report [1].txt", "report 1.txt"]);
    r.stop_tracking(&["report [1].txt".into()]).unwrap();
    assert_eq!(run(&root, &["ls-files"]), "report 1.txt");
}

#[test]
fn unstaging_a_bracketed_file_leaves_its_neighbour_staged() {
    let (_d, root, r) = fixture(&["report [1].txt", "report 1.txt"]);
    write(&root, "report [1].txt", "e\n");
    write(&root, "report 1.txt", "staged version\n");
    run(&root, &["add", "-A"]);
    write(&root, "report 1.txt", "later\n");
    r.unstage(&["report [1].txt".into()]).unwrap();
    assert_eq!(run(&root, &["show", ":report 1.txt"]), "staged version");
}

#[test]
fn removes_an_ignored_folder_with_a_bracketed_name() {
    let (_d, root, r) = fixture(&["a", ".gitignore"]);
    write(&root, ".gitignore", "out*/\n");
    write(&root, "out [1]/deep/x", "x");
    write(&root, "out 1/x", "x");
    let e = r.ignored_entries().unwrap();
    let p: Vec<String> = e
        .into_iter()
        .map(|e| e.path)
        .filter(|p| p.contains('['))
        .collect();
    assert_eq!(p, ["out [1]/"]);
    r.remove_ignored(&p).unwrap();
    assert!(!root.join("out [1]").exists() && root.join("out 1/x").exists());
}

/// `readme.md` and `README.md` in the index, and one file for both and for
/// `Readme.md`, as on a disk that ignores case. On one that doesn't, hard
/// links stand in for it.
fn twins(text: &str) -> (tempfile::TempDir, PathBuf, Repository) {
    let (d, root, r) = fixture(&["readme.md"]);
    write(&root, "other", "the other file\n");
    let other = run(&root, &["hash-object", "-w", "other"]);
    fs::remove_file(root.join("other")).unwrap();
    let entry = format!("100644,{other},README.md");
    run(&root, &["update-index", "--add", "--cacheinfo", &entry]);
    run(&root, &["config", "core.ignorecase", "true"]);
    write(&root, "readme.md", text);
    for name in ["README.md", "Readme.md"] {
        if !root.join(name).exists() {
            fs::hard_link(root.join("readme.md"), root.join(name)).unwrap();
        }
    }
    (d, root, r)
}

#[test]
fn renaming_a_case_twin_keeps_uncommitted_edits() {
    let (_d, root, r) = twins("uncommitted edits\n");
    r.move_path("readme.md".as_ref(), "Readme.md".as_ref())
        .unwrap();
    assert_eq!(read(&root, "Readme.md"), "uncommitted edits\n");
}

#[test]
fn renaming_a_case_twin_onto_the_other_is_refused() {
    let (_d, root, r) = twins("base\n");
    assert!(
        r.move_path("readme.md".as_ref(), "README.md".as_ref())
            .is_err()
    );
    assert_eq!(run(&root, &["show", ":README.md"]), "the other file");
}

#[test]
fn stashing_a_bracketed_file_leaves_its_neighbour_alone() {
    let (_d, root, r) = fixture(&["report [1].md", "report 1.md"]);
    write(&root, "report [1].md", "edit\n");
    write(&root, "report 1.md", "a day's work\n");
    r.stash_paths("one", false, &["report [1].md".into()])
        .unwrap();
    assert_eq!(read(&root, "report [1].md"), "base\n");
    assert_eq!(read(&root, "report 1.md"), "a day's work\n");
}

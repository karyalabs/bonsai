use std::path::{Path, PathBuf};

use bonsai_git::{Git, Repository, case_collisions};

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

fn fixture(files: &[&str]) -> (tempfile::TempDir, Repository) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    run(root, &["config", "user.name", "Ada Lovelace"]);
    run(root, &["config", "user.email", "ada@example.com"]);
    run(root, &["config", "commit.gpgsign", "false"]);
    for file in files {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("{file}\n")).unwrap();
    }
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "Start"]);
    (dir, repository)
}

fn staged(root: &Path) -> String {
    run(root, &["diff", "--cached", "--name-status", "-M"])
}

#[test]
fn moves_a_file_into_a_new_folder() {
    let (dir, repository) = fixture(&["readme.md"]);
    repository
        .move_path(Path::new("readme.md"), Path::new("docs/guide/readme.md"))
        .unwrap();
    assert_eq!(staged(dir.path()), "R100\treadme.md\tdocs/guide/readme.md");
}

#[test]
fn changes_only_the_case() {
    let (dir, repository) = fixture(&["readme.md", "Src/main.rs"]);
    repository
        .move_path(Path::new("readme.md"), Path::new("README.md"))
        .unwrap();
    repository
        .move_path(Path::new("Src"), Path::new("src"))
        .unwrap();
    assert_eq!(
        staged(dir.path()),
        "R100\treadme.md\tREADME.md\nR100\tSrc/main.rs\tsrc/main.rs"
    );
    assert!(!run(dir.path(), &["status", "--porcelain"]).contains("bonsai-move"));
}

#[test]
fn refuses_a_taken_or_outside_path() {
    let (_dir, repository) = fixture(&["a.txt", "b.txt"]);
    for to in [
        "b.txt",
        "../a.txt",
        "/tmp/a.txt",
        "a.txt",
        "",
        ".git/a.txt",
        "./a.txt",
    ] {
        assert!(
            repository
                .move_path(Path::new("a.txt"), Path::new(to))
                .is_err(),
            "{to}"
        );
    }
}

#[test]
fn finds_paths_that_differ_only_in_case() {
    // Made through the index, since this disk may ignore case.
    let (dir, repository) = fixture(&["a.txt"]);
    let root = dir.path();
    let blob = run(root, &["rev-parse", "HEAD:a.txt"]);
    for path in [
        "README.md",
        "readme.md",
        "Docs/x.md",
        "docs/y.md",
        "docs/z.md",
    ] {
        run(
            root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("100644,{blob},{path}"),
            ],
        );
    }
    assert_eq!(
        case_collisions(&repository.files_at(None).unwrap()),
        vec![
            vec![PathBuf::from("Docs"), PathBuf::from("docs")],
            vec![PathBuf::from("README.md"), PathBuf::from("readme.md")],
        ]
    );
}

#[test]
fn tidies_dot_parts_and_cleans_up_after_a_refusal() {
    let (dir, repository) = fixture(&["a.txt", "src/main.rs"]);
    let root = dir.path();
    repository
        .move_path(Path::new("./a.txt"), Path::new("./notes/./a.txt"))
        .unwrap();
    assert_eq!(staged(root), "R100\ta.txt\tnotes/a.txt");
    // Git refuses an untracked source; the folders made for it go.
    std::fs::write(root.join("loose.txt"), "x").unwrap();
    assert!(
        repository
            .move_path(Path::new("loose.txt"), Path::new("new/deeper/loose.txt"))
            .is_err()
    );
    assert!(!root.join("new").exists());
    assert!(
        repository
            .move_path(Path::new("src"), Path::new("src/inner"))
            .is_err()
    );
}

#[test]
fn moves_one_of_two_case_twins_in_the_index() {
    let (dir, repository) = fixture(&["a.txt"]);
    let root = dir.path();
    // Both are put in the index by hand: a disk that ignores case, such as
    // a Mac's, holds one file for the two names, and `git add` would find
    // one of them.
    for (path, text) in [("readme.md", "lower\n"), ("README.md", "upper\n")] {
        std::fs::write(root.join(path), text).unwrap();
        let blob = git()
            .run(
                &git()
                    .command(["hash-object", "-w", "--stdin"])
                    .stdin(text)
                    .cwd(root),
            )
            .unwrap()
            .stdout_lossy();
        run(
            root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("100644,{},{path}", blob.trim()),
            ],
        );
    }
    run(root, &["commit", "-qm", "Twins"]);
    let lower = run(root, &["rev-parse", "HEAD:readme.md"]);
    run(root, &["config", "core.ignorecase", "true"]);

    repository
        .move_path(Path::new("readme.md"), Path::new("notes.md"))
        .unwrap();

    assert_eq!(run(root, &["rev-parse", ":notes.md"]), lower);
    assert_eq!(
        run(root, &["ls-files", "--", "README.md", "readme.md"]),
        "README.md"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("notes.md")).unwrap(),
        "lower\n"
    );
}

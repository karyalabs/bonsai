use std::path::Path;

use bonsai_git::{Git, Repository, SubtreeAction};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str]) -> String {
    git()
        .run(&git().command(args.iter().copied()).cwd(path))
        .unwrap()
        .stdout_lossy()
}

fn configure(path: &Path) {
    for (key, value) in [
        ("user.name", "Ada"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(path, &["config", key, value]);
    }
}

fn commit(root: &Path, file: &str, contents: &str, message: &str) {
    std::fs::write(root.join(file), contents).unwrap();
    run(root, &["add", "--all"]);
    run(root, &["commit", "-qm", message]);
}

#[test]
fn adds_pulls_and_pushes_a_subtree() {
    let dir = tempfile::tempdir().unwrap();
    // The other repository: a bare one, and a clone to work in.
    let bare = dir.path().join("lib.git");
    run(
        dir.path(),
        &["init", "-q", "--bare", "-b", "main", "lib.git"],
    );
    let lib = dir.path().join("lib");
    run(dir.path(), &["clone", "-q", bare.to_str().unwrap(), "lib"]);
    configure(&lib);
    commit(&lib, "lib.rs", "pub fn one() {}\n", "Start lib");
    run(&lib, &["push", "-q", "origin", "HEAD:main"]);

    let root = dir.path().join("app");
    let repository = Repository::init(&git(), &root, Some("main")).unwrap();
    configure(&root);
    commit(&root, "main.rs", "fn main() {}\n", "Start app");
    if !repository.has_subtree() {
        eprintln!("git subtree isn't installed; skipping");
        return;
    }
    let url = bare.to_str().unwrap();

    repository
        .subtree(
            SubtreeAction::Add,
            "vendor/lib/",
            url,
            "main",
            true,
            None,
            None,
        )
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("vendor/lib/lib.rs")).unwrap(),
        "pub fn one() {}\n"
    );
    let found = repository.subtrees().unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].prefix, "vendor/lib");
    assert_eq!(found[0].repository.as_deref(), Some(url));
    assert_eq!(found[0].branch.as_deref(), Some("main"));
    let refused = repository
        .subtree(
            SubtreeAction::Add,
            "vendor/lib",
            url,
            "main",
            true,
            None,
            None,
        )
        .unwrap_err();
    assert!(refused.to_string().contains("already exists"), "{refused}");

    for branch in ["+main", "main:other", "-f", "bad..name"] {
        let refused = repository
            .subtree(
                SubtreeAction::Push,
                "vendor/lib",
                url,
                branch,
                false,
                None,
                None,
            )
            .unwrap_err();
        assert!(
            refused.to_string().contains("isn't one Git can use"),
            "{branch}"
        );
    }

    // New work in lib comes in with Pull.
    commit(
        &lib,
        "lib.rs",
        "pub fn one() {}\npub fn two() {}\n",
        "Add two",
    );
    run(&lib, &["push", "-q", "origin", "HEAD:main"]);
    std::fs::write(root.join("main.rs"), "fn main() { two(); }\n").unwrap();
    let dirty = repository
        .subtree(
            SubtreeAction::Pull,
            "vendor/lib",
            url,
            "main",
            true,
            None,
            None,
        )
        .unwrap_err();
    assert!(dirty.to_string().contains("Commit or stash"), "{dirty}");
    run(&root, &["checkout", "--", "main.rs"]);
    repository
        .subtree(
            SubtreeAction::Pull,
            "vendor/lib",
            url,
            "main",
            true,
            None,
            None,
        )
        .unwrap();
    assert!(
        std::fs::read_to_string(root.join("vendor/lib/lib.rs"))
            .unwrap()
            .contains("two")
    );

    // A fix made here goes back with Push.
    commit(
        &root,
        "vendor/lib/README.md",
        "# lib\n",
        "Document lib from the app",
    );
    repository
        .subtree(
            SubtreeAction::Push,
            "vendor/lib",
            url,
            "readme",
            false,
            None,
            None,
        )
        .unwrap();
    let pushed = run(&bare, &["show", "readme:README.md"]);
    assert_eq!(pushed, "# lib\n");
}

#[test]
fn reads_subtree_folders_and_checks_new_ones() {
    let log = "Add 'vendor/lib/' from commit 'abc'\n\ngit-subtree-dir: vendor/lib\ngit-subtree-mainline: 1\ngit-subtree-split: 2\n\nSquashed 'tools/' changes\n\ngit-subtree-dir: tools\ngit-subtree-split: 3\nMerge\ngit-subtree-dir: vendor/lib/\n";
    assert_eq!(bonsai_git::parse_subtree_dirs(log), ["vendor/lib", "tools"]);
    for bad in [
        "", "/", "../out", "a/../b", ".git/x", "a//b", "a\nb", "-x", "-",
    ] {
        assert!(bonsai_git::subtree_prefix_problem(bad).is_some(), "{bad:?}");
    }
    assert_eq!(bonsai_git::subtree_prefix_problem("vendor/lib/"), None);
    assert_eq!(
        bonsai_git::subtree_folder_for("https://github.com/ada/lib.git"),
        "lib"
    );
    assert_eq!(
        bonsai_git::subtree_folder_for("git@github.com:ada/ui-kit"),
        "ui-kit"
    );
}

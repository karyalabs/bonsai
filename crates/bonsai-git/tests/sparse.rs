//! Checking out only some folders of a repository.

use bonsai_git::{Git, Repository};

fn git(root: &std::path::Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
        .args(args)
        .current_dir(root)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

#[test]
fn checks_out_only_chosen_folders_and_back() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("monorepo");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    for path in [
        "README.md",
        "app/main.rs",
        "docs/guide.md",
        "libs/core/lib.rs",
    ] {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, format!("{path}\n")).unwrap();
    }
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "Start"]);

    assert!(!repository.sparse_checkout().unwrap().enabled);
    assert_eq!(
        repository.top_level_folders().unwrap(),
        ["app", "docs", "libs"]
    );

    repository
        .set_sparse_folders(&["app".to_owned(), "libs/core/".to_owned()], None)
        .unwrap();
    let sparse = repository.sparse_checkout().unwrap();
    assert!(sparse.enabled);
    assert_eq!(sparse.folders, ["app", "libs/core"]);
    assert!(root.join("README.md").exists(), "top-level files stay");
    assert!(root.join("app/main.rs").exists());
    assert!(!root.join("docs/guide.md").exists(), "docs leaves the tree");

    repository.disable_sparse_checkout().unwrap();
    assert!(!repository.sparse_checkout().unwrap().enabled);
    assert!(root.join("docs/guide.md").exists(), "everything is back");
}

#[test]
fn checks_out_nested_folders_with_a_sparse_index() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("monorepo");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    for path in [
        "README.md",
        "libs/notes.md",
        "libs/core/lib.rs",
        "libs/net/lib.rs",
        "libs/net/tls/lib.rs",
    ] {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, format!("{path}\n")).unwrap();
    }
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "Start"]);

    assert_eq!(
        repository.subfolders("libs").unwrap(),
        ["libs/core", "libs/net"]
    );
    assert_eq!(
        repository.subfolders("libs/net/").unwrap(),
        ["libs/net/tls"]
    );
    assert!(repository.subfolders("libs/core").unwrap().is_empty());

    repository
        .set_sparse_folders(
            &["libs/net".to_owned(), "libs/net/tls".to_owned()],
            Some(true),
        )
        .unwrap();
    let sparse = repository.sparse_checkout().unwrap();
    assert!(sparse.cone);
    assert!(sparse.sparse_index);
    assert_eq!(sparse.folders, ["libs/net"]);
    assert!(
        root.join("libs/notes.md").exists(),
        "files of a parent folder stay"
    );
    assert!(root.join("libs/net/tls/lib.rs").exists());
    assert!(!root.join("libs/core/lib.rs").exists());

    repository
        .set_sparse_folders(&["libs/net".to_owned()], Some(false))
        .unwrap();
    assert!(!repository.sparse_checkout().unwrap().sparse_index);
}

#[test]
fn leaves_pattern_checkouts_alone() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("patterns");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    for path in ["a.txt", "docs/b.md"] {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "x\n").unwrap();
    }
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "Start"]);
    git(&root, &["sparse-checkout", "set", "--no-cone", "*.md"]);

    let sparse = repository.sparse_checkout().unwrap();
    assert!(sparse.enabled);
    assert!(!sparse.cone);
    assert_eq!(sparse.folders, ["*.md"]);
    assert!(
        repository
            .set_sparse_folders(&["docs".to_owned()], None)
            .is_err()
    );
    assert!(root.join("docs/b.md").exists());
}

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
        .set_sparse_folders(&["app".to_owned(), "libs/core/".to_owned()])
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

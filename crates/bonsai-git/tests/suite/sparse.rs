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
    assert_eq!(
        repository.subfolders("libs/core").unwrap(),
        Vec::<String>::new()
    );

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

#[test]
fn says_which_changed_files_git_kept() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("kept");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    for path in ["app/main.rs", "libs/net/lib.rs"] {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "x\n").unwrap();
    }
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "Start"]);
    // A submodule entry, pointing at any commit.
    let head = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&root)
        .output()
        .unwrap();
    let head = String::from_utf8(head.stdout).unwrap();
    let entry = format!("160000,{},vendor", head.trim());
    git(&root, &["update-index", "--add", "--cacheinfo", &entry]);
    git(&root, &["commit", "-q", "-m", "Vendor"]);
    assert_eq!(
        repository.top_level_folders().unwrap(),
        ["app", "libs"],
        "submodules aren't folders"
    );
    std::fs::write(root.join("libs/net/lib.rs"), "changed\n").unwrap();
    let error = repository
        .set_sparse_folders(&["app".to_owned()], None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("kept 1 changed file"), "{error}");
    assert!(error.contains("libs/net/lib.rs"), "{error}");
    assert_eq!(repository.sparse_checkout().unwrap().folders, ["app"]);
}

/// Ignored files of the person's own (a `.env`, build output) in a folder
/// that leaves the checkout aren't in Git: nothing can bring them back.
#[test]
fn leaving_a_folder_out_keeps_its_ignored_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("monorepo");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    for path in ["README.md", ".gitignore", "app/main.rs", "docs/guide.md"] {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let text = if path == ".gitignore" { ".env\n" } else { path };
        std::fs::write(&file, text).unwrap();
    }
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "Start"]);
    std::fs::write(root.join("docs/.env"), "API_KEY=only-copy\n").unwrap();

    let applied = repository.set_sparse_folders(&["app".to_owned()], Some(true));
    assert!(
        applied.is_err() || root.join("docs/.env").exists(),
        "docs/.env was deleted without a word: {applied:?}"
    );
    // Refused before anything changed, naming the file.
    let refused = applied.unwrap_err().to_string();
    assert!(refused.contains("docs/.env"), "{refused}");
    assert!(root.join("docs/guide.md").exists());
    assert!(!repository.sparse_checkout().unwrap().enabled);

    // Without a sparse index too: Git deletes them either way.
    let refused = repository
        .set_sparse_folders(&["app".to_owned()], Some(false))
        .unwrap_err()
        .to_string();
    assert!(refused.contains("docs/.env"), "{refused}");
    assert!(root.join("docs/.env").exists());

    // Ignored files that stay are no reason to refuse: at the top, in a
    // folder Git doesn't track, or in a folder still checked out.
    std::fs::rename(root.join("docs/.env"), root.join(".env")).unwrap();
    std::fs::create_dir(root.join("build")).unwrap();
    std::fs::write(root.join("build/.env"), "out\n").unwrap();
    std::fs::write(root.join("app/.env"), "app\n").unwrap();
    repository
        .set_sparse_folders(&["app".to_owned()], Some(true))
        .unwrap();
    assert!(repository.sparse_checkout().unwrap().sparse_index);
    for kept in [".env", "build/.env", "app/.env"] {
        assert!(root.join(kept).exists(), "{kept}");
    }

    // A folder left out earlier that has ignored files again, as a build
    // leaves them: applying, even only to change the index, would delete
    // them.
    std::fs::create_dir(root.join("docs")).unwrap();
    std::fs::write(root.join("docs/.env"), "API_KEY=only-copy\n").unwrap();
    let refused = repository
        .set_sparse_folders(&["app".to_owned()], Some(false))
        .unwrap_err()
        .to_string();
    assert!(refused.contains("docs/.env"), "{refused}");
    assert!(root.join("docs/.env").exists());
    assert!(repository.sparse_checkout().unwrap().sparse_index);
}

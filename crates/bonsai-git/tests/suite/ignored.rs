//! Listing and removing ignored files.

use bonsai_git::{Git, Repository, parse_ignored};

#[test]
fn reads_ls_files_output() {
    assert_eq!(
        parse_ignored("!! target/\0R  new.txt\0!! old\0?? notes.txt\0!! .env\0"),
        ["target/", ".env"]
    );
    assert_eq!(parse_ignored(""), Vec::<String>::new());
}

#[test]
fn lists_ignored_files_largest_first_and_removes_chosen_ones() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("mill");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    std::fs::write(root.join(".gitignore"), "target/\n.env\n*.log\n").unwrap();
    std::fs::create_dir_all(root.join("target/debug")).unwrap();
    std::fs::write(root.join("target/debug/mill"), vec![0u8; 4096]).unwrap();
    std::fs::write(root.join("target/stamp"), "x").unwrap();
    std::fs::write(root.join(".env"), "TOKEN=1\n").unwrap();
    std::fs::create_dir(root.join("logs")).unwrap();
    std::fs::write(root.join("logs/run.log"), "ran\n").unwrap();
    std::fs::write(root.join("notes.txt"), "not ignored\n").unwrap();

    let entries = repository.ignored_entries().unwrap();
    let listed: Vec<(&str, bool, u64)> = entries
        .iter()
        .map(|e| (e.path.as_str(), e.is_dir, e.bytes))
        .collect();
    assert_eq!(
        listed,
        [
            ("target/", true, 4097),
            (".env", false, 8),
            ("logs/", true, 4),
        ]
    );

    repository
        .remove_ignored(&["target/".to_owned(), "logs/".to_owned()])
        .unwrap();
    assert!(!root.join("target").exists());
    assert!(!root.join("logs").exists());
    assert!(root.join(".env").exists());
    assert!(root.join("notes.txt").exists());
}

#[test]
fn says_which_rule_ignores_a_path_and_ignores_just_for_you() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("mill");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    std::fs::write(
        root.join(".gitignore"),
        "# build\ntarget/\n*.log\n!keep.log\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("target")).unwrap();
    std::fs::write(root.join("target/stamp"), "x").unwrap();
    std::fs::write(root.join("run.log"), "x").unwrap();
    std::fs::write(root.join("keep.log"), "x").unwrap();
    std::fs::write(root.join("notes.txt"), "x").unwrap();

    repository
        .ignore_locally(&bonsai_git::IgnoreRule::Path("notes.txt".into()))
        .unwrap();
    // Twice adds it once.
    repository
        .ignore_locally(&bonsai_git::IgnoreRule::Path("notes.txt".into()))
        .unwrap();
    let exclude = std::fs::read_to_string(root.join(".git/info/exclude")).unwrap();
    assert_eq!(exclude.matches("/notes.txt").count(), 1);
    // Not in the shared .gitignore.
    assert!(
        !std::fs::read_to_string(root.join(".gitignore"))
            .unwrap()
            .contains("notes")
    );

    let paths: Vec<String> = ["target/", "run.log", "keep.log", "notes.txt", "other.txt"]
        .map(str::to_owned)
        .to_vec();
    let found = repository.ignore_sources(&paths).unwrap();
    let described: Vec<Option<String>> = found
        .iter()
        .map(|s| s.as_ref().map(bonsai_git::IgnoreSource::describe))
        .collect();
    assert_eq!(
        described,
        [
            Some("Ignored by .gitignore, line 2 (target/)".to_owned()),
            Some("Ignored by .gitignore, line 3 (*.log)".to_owned()),
            None,
            Some("Ignored just for you (/notes.txt, in info/exclude)".to_owned()),
            None,
        ]
    );
}

/// Bug hunt: a chosen entry is a name, not a pattern. Removing the ignored
/// folder `cache [old]/` must leave the ignored `cache d/` alone.
#[test]
fn removing_a_bracketed_ignored_entry_leaves_the_others_alone() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("mill");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    std::fs::write(root.join(".gitignore"), "cache*/\n").unwrap();
    std::fs::create_dir(root.join("cache [old]")).unwrap();
    std::fs::write(root.join("cache [old]/junk"), "x").unwrap();
    std::fs::create_dir(root.join("cache d")).unwrap();
    std::fs::write(root.join("cache d/.env"), "TOKEN=only-copy\n").unwrap();

    let entries = repository.ignored_entries().unwrap();
    let mut listed: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
    listed.sort_unstable();
    assert_eq!(listed, ["cache [old]/", "cache d/"]);

    repository
        .remove_ignored(&["cache [old]/".to_owned()])
        .unwrap();
    assert!(!root.join("cache [old]").exists());
    assert!(
        root.join("cache d/.env").exists(),
        "removing `cache [old]/` also removed `cache d/`, which wasn't chosen"
    );
}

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

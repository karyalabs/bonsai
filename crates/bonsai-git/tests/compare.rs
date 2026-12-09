use std::path::Path;

use bonsai_git::{Git, Repository};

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

fn commit(root: &Path, file: &str, text: &str, message: &str) {
    std::fs::write(root.join(file), text).unwrap();
    run(root, &["add", file]);
    run(root, &["commit", "-q", "-m", message]);
}

#[test]
fn compares_commits_and_changes_on_each_side() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    run(root, &["config", "user.name", "Ada Lovelace"]);
    run(root, &["config", "user.email", "ada@example.com"]);
    commit(root, "README.md", "hi\n", "Start");
    let start = run(root, &["rev-parse", "HEAD"]);
    run(root, &["checkout", "-q", "-b", "feature"]);
    commit(root, "a.rs", "a\nb\n", "Add a");
    commit(root, "README.md", "hello\n", "Reword the readme");
    commit(root, "c.rs", "c\n", "Add c");
    run(root, &["checkout", "-q", "main"]);
    commit(root, "main.rs", "fn main() {}\n", "Add main");

    // A commit is in its own history and its descendants', not a
    // sibling's, as a reviewed commit isn't after a force-push.
    let feature = run(root, &["rev-parse", "feature"]);
    let main = run(root, &["rev-parse", "main"]);
    assert!(repository.is_ancestor(&start, &feature));
    assert!(repository.is_ancestor(&feature, &feature));
    assert!(!repository.is_ancestor(&feature, &start));
    assert!(!repository.is_ancestor(&main, &feature));
    assert!(!repository.is_ancestor(&"0".repeat(40), &feature));

    let comparison = repository.compare("main", "feature", 2).unwrap();
    assert_eq!(
        comparison.head_oid.as_str(),
        run(root, &["rev-parse", "feature"])
    );
    assert_eq!(comparison.merge_base.unwrap().as_str(), start);
    assert_eq!(comparison.ahead_count, 3);
    assert_eq!(comparison.behind_count, 1);
    let ahead: Vec<_> = comparison
        .ahead
        .iter()
        .map(|c| c.summary.as_str())
        .collect();
    assert_eq!(
        ahead,
        ["Add c", "Reword the readme"],
        "newest first, limited"
    );
    assert_eq!(comparison.behind[0].summary, "Add main");
    assert_eq!(comparison.files_changed, 3);
    assert_eq!(comparison.insertions, 4);
    assert_eq!(comparison.deletions, 1);

    let same = repository.compare("main", "main", 10).unwrap();
    assert_eq!((same.ahead_count, same.behind_count), (0, 0));
    assert!(same.ahead.is_empty() && same.behind.is_empty());
    assert_eq!(same.files_changed, 0);

    assert!(repository.compare("main", "nope", 10).is_err());
}

#[test]
fn lists_the_paths_a_branch_changed_since_it_left_its_base() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    run(root, &["config", "user.name", "Ada Lovelace"]);
    run(root, &["config", "user.email", "ada@example.com"]);
    commit(root, "README.md", "hi\n", "Start");
    commit(root, "old.rs", "fn old() {}\n", "Add old");
    run(root, &["checkout", "-q", "-b", "feature"]);
    commit(root, "a b.rs", "a\n", "Add a file with a space");
    run(root, &["mv", "old.rs", "new.rs"]);
    run(root, &["commit", "-q", "-m", "Move old"]);
    run(root, &["checkout", "-q", "main"]);
    commit(root, "main.rs", "fn main() {}\n", "Add main");

    // Not what main changed meanwhile; a moved file at both its paths.
    assert_eq!(
        repository.changed_paths("main", "feature").unwrap(),
        ["a b.rs", "new.rs", "old.rs"]
    );
    assert!(repository.changed_paths("main", "nope").is_err());
    // One revision each, and never an option.
    for (base, head) in [
        ("", "feature"),
        ("--output=x", "feature"),
        ("main", "-h"),
        ("main..feature", "feature"),
    ] {
        assert!(
            repository.changed_paths(base, head).is_err(),
            "{base} {head}"
        );
    }
    assert!(!root.join("x").exists());
}

#[test]
fn knows_which_commits_the_base_already_has() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    run(root, &["config", "user.name", "Ada Lovelace"]);
    run(root, &["config", "user.email", "ada@example.com"]);
    commit(root, "README.md", "hi\n", "Start");
    run(root, &["checkout", "-q", "-b", "feature"]);
    commit(root, "a.rs", "a\n", "Add a");
    commit(root, "b.rs", "b\n", "Add b");
    commit(root, "c.rs", "c\n", "Add c");
    let b = run(root, &["rev-parse", "HEAD~1"]);
    run(root, &["checkout", "-q", "main"]);
    run(root, &["cherry-pick", &b]);

    let comparison = repository.compare("main", "feature", 100).unwrap();
    assert_eq!(comparison.already_in_base.len(), 1);
    assert_eq!(comparison.already_in_base[0].as_str(), b);
    let missing: Vec<String> = comparison
        .missing_from_base()
        .unwrap()
        .iter()
        .map(|oid| run(root, &["log", "-1", "--format=%s", oid.as_str()]))
        .collect();
    assert_eq!(missing, ["Add a", "Add c"], "oldest first, without b");
    // Not when some weren't loaded.
    assert!(
        repository
            .compare("main", "feature", 1)
            .unwrap()
            .missing_from_base()
            .is_none()
    );
}

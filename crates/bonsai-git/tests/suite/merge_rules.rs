use std::path::Path;

use bonsai_git::{Git, MergeRule, MergeSetting, Repository};

fn run(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn write(dir: &Path, file: &str, text: &str) {
    std::fs::write(dir.join(file), text).unwrap();
}

#[test]
fn a_changelog_keeps_both_sides_lines_from_now_on() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
    write(root, "CHANGELOG.md", "# Changes\n- one\n");
    write(
        root,
        ".gitattributes",
        "*.png binary\n/CHANGELOG.md merge=binary\n",
    );
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "base"]);
    run(root, &["switch", "-qc", "side"]);
    write(root, "CHANGELOG.md", "# Changes\n- one\n- side\n");
    run(root, &["commit", "-qam", "side"]);
    run(root, &["switch", "-q", "main"]);
    write(root, "CHANGELOG.md", "# Changes\n- one\n- main\n");
    run(root, &["commit", "-qam", "main"]);
    run(root, &["merge", "-q", "side"]);
    let path = Path::new("CHANGELOG.md");
    assert_eq!(
        repository.merge_rule(path).unwrap(),
        MergeSetting::Rule(MergeRule::WholeFile)
    );

    // Settles the conflict now, and replaces the earlier rule's line.
    repository
        .set_merge_rule(path, Some(MergeRule::Union))
        .unwrap();
    assert_eq!(
        repository.merge_rule(path).unwrap(),
        MergeSetting::Rule(MergeRule::Union)
    );
    assert_eq!(
        std::fs::read_to_string(root.join(".gitattributes")).unwrap(),
        "*.png binary\n/CHANGELOG.md merge=union\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("CHANGELOG.md")).unwrap(),
        "# Changes\n- one\n- main\n- side\n"
    );
    assert_eq!(run(root, &["ls-files", "--unmerged"]), "");

    // Back to Git's usual way.
    repository.set_merge_rule(path, None).unwrap();
    assert_eq!(repository.merge_rule(path).unwrap(), MergeSetting::Usual);
    assert_eq!(
        std::fs::read_to_string(root.join(".gitattributes")).unwrap(),
        "*.png binary\n"
    );
}

fn conflict(root: &Path, file: &str, base: &[u8], side: &[u8], main: &[u8]) {
    std::fs::write(root.join(file), base).unwrap();
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "base"]);
    run(root, &["switch", "-qc", "side"]);
    std::fs::write(root.join(file), side).unwrap();
    run(root, &["commit", "-qam", "side"]);
    run(root, &["switch", "-q", "main"]);
    std::fs::write(root.join(file), main).unwrap();
    run(root, &["commit", "-qam", "main"]);
    run(root, &["merge", "-q", "side"]);
}

#[test]
fn binary_content_stays_in_conflict_when_keeping_both_sides() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
    conflict(root, "data.bin", b"a\0\n", b"a\0\nside\n", b"a\0\nmain\n");
    let path = Path::new("data.bin");
    repository
        .set_merge_rule(path, Some(MergeRule::Union))
        .unwrap();
    assert_ne!(run(root, &["ls-files", "--unmerged"]), "");
}

#[test]
fn a_file_with_a_space_and_a_wider_rule_goes_back_to_the_usual_merge() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
    write(root, ".gitattributes", "*.lock -merge\r\n");
    conflict(root, "my deps.lock", b"a\n", b"a\nside\n", b"main\na\n");
    let path = Path::new("my deps.lock");
    assert_eq!(
        repository.merge_rule(path).unwrap(),
        MergeSetting::Rule(MergeRule::WholeFile)
    );

    repository
        .set_merge_rule(path, Some(MergeRule::Union))
        .unwrap();
    repository
        .set_merge_rule(path, Some(MergeRule::Union))
        .unwrap();
    // No temporary files left behind.
    assert_eq!(
        run(root, &["ls-files", "--others", "--exclude-standard"]),
        ""
    );
    assert_eq!(
        std::fs::read_to_string(root.join(".gitattributes")).unwrap(),
        "*.lock -merge\r\n\"/my deps.lock\" merge=union\r\n"
    );
    assert_eq!(run(root, &["ls-files", "--unmerged"]), "");

    repository.set_merge_rule(path, None).unwrap();
    assert_eq!(repository.merge_rule(path).unwrap(), MergeSetting::Usual);
    assert_eq!(
        std::fs::read_to_string(root.join(".gitattributes")).unwrap(),
        "*.lock -merge\r\n\"/my deps.lock\" merge\r\n"
    );
}

#[test]
fn a_rule_another_attributes_file_overrides_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
    std::fs::create_dir_all(root.join(".git/info")).unwrap();
    write(root, ".git/info/attributes", "CHANGELOG.md merge=binary\n");
    write(root, "CHANGELOG.md", "x\n");
    let path = Path::new("CHANGELOG.md");
    assert!(
        repository
            .set_merge_rule(path, Some(MergeRule::Union))
            .is_err()
    );
    assert!(!root.join(".gitattributes").exists());
}

#[test]
fn a_conflicted_link_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
    std::os::unix::fs::symlink("a.md", root.join("link")).unwrap();
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "base"]);
    run(root, &["switch", "-qc", "side"]);
    std::fs::remove_file(root.join("link")).unwrap();
    std::os::unix::fs::symlink("b.md", root.join("link")).unwrap();
    run(root, &["commit", "-qam", "side"]);
    run(root, &["switch", "-q", "main"]);
    std::fs::remove_file(root.join("link")).unwrap();
    std::os::unix::fs::symlink("c.md", root.join("link")).unwrap();
    run(root, &["commit", "-qam", "main"]);
    run(root, &["merge", "-q", "side"]);
    let path = Path::new("link");
    assert!(
        repository
            .set_merge_rule(path, Some(MergeRule::Union))
            .is_err()
    );
    assert!(!root.join(".gitattributes").exists());
}

#[test]
fn merge_default_is_not_the_usual_merge() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
    run(root, &["config", "merge.default", "union"]);
    write(root, "notes.md", "x\n");
    let path = Path::new("notes.md");
    assert_eq!(
        repository.merge_rule(path).unwrap(),
        MergeSetting::Rule(MergeRule::Union)
    );
    repository.set_merge_rule(path, None).unwrap();
    assert_eq!(repository.merge_rule(path).unwrap(), MergeSetting::Usual);
    assert_eq!(
        std::fs::read_to_string(root.join(".gitattributes")).unwrap(),
        "/notes.md merge\n"
    );
}

use std::path::Path;

use bonsai_git::{ExportRuleKind, Git, Repository};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str]) -> String {
    git()
        .run(&git().command(args.iter().copied()).cwd(path))
        .unwrap()
        .stdout_lossy()
}

fn write(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

#[test]
fn leaves_out_and_fills_in_what_the_rules_say() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    for (key, value) in [
        ("user.name", "Ada"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(root, &["config", key, value]);
    }
    write(root, ".github/workflows/ci.yml", "on: push\n");
    write(root, "tests/smoke.rs", "fn main() {}\n");
    write(root, "src/lib.rs", "pub fn a() {}\n");
    write(root, "VERSION", "$Format:%h$\n");
    write(root, "README.md", "hi\n");
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "Start"]);

    let before = repository.export_rules().unwrap();
    assert_eq!(before.files, 5);
    assert_eq!(before.rules, vec![]);
    assert_eq!(before.left_out.len(), 0);
    assert_eq!(before.suggestions, vec![".github", "tests"]);
    assert_eq!(before.placeholders, vec!["VERSION"]);

    repository
        .add_export_rule("/.github", ExportRuleKind::LeaveOut)
        .unwrap();
    repository
        .add_export_rule("tests/", ExportRuleKind::LeaveOut)
        .unwrap();
    repository
        .add_export_rule("VERSION", ExportRuleKind::FillIn)
        .unwrap();
    // Adding one twice changes nothing.
    repository
        .add_export_rule("VERSION", ExportRuleKind::FillIn)
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join(".gitattributes")).unwrap(),
        "/.github export-ignore\ntests/ export-ignore\nVERSION export-subst\n"
    );
    let after = repository.export_rules().unwrap();
    assert!(after.uncommitted);
    assert_eq!(after.rules.len(), 3);
    assert_eq!(
        after.left_out,
        vec![".github/workflows/ci.yml", "tests/smoke.rs"]
    );
    assert_eq!(after.filled_in, vec!["VERSION"]);
    assert_eq!(after.placeholders.len(), 0);
    assert_eq!(after.suggestions.len(), 0);

    // What git archive does once they're committed.
    run(root, &["add", ".gitattributes"]);
    run(root, &["commit", "-qm", "Export rules"]);
    assert!(!repository.export_rules().unwrap().uncommitted);
    let archive = root.join("out.tar");
    repository.archive("HEAD", &archive, "app").unwrap();
    let bytes = std::fs::read(&archive).unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(!text.contains("ci.yml"));
    assert!(!text.contains("smoke.rs"));
    assert!(text.contains("app/src/lib.rs"));
    assert!(!text.contains("$Format:"));

    // Taking one off keeps the others.
    let rule = after
        .rules
        .iter()
        .find(|rule| rule.pattern == "tests/")
        .unwrap()
        .clone();
    repository.remove_export_rule(&rule).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join(".gitattributes")).unwrap(),
        "/.github export-ignore\nVERSION export-subst\n"
    );
    // A stale rule is refused rather than removing the wrong line.
    assert!(repository.remove_export_rule(&rule).is_err());
}

#[test]
fn removing_one_attribute_keeps_the_rest_of_its_line() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    write(root, ".gitattributes", "*.png binary export-ignore\n");
    write(root, "a.png", "x");
    run(root, &["add", "."]);
    let rules = repository.export_rules().unwrap();
    assert_eq!(rules.left_out, vec!["a.png"]);
    repository.remove_export_rule(&rules.rules[0]).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join(".gitattributes")).unwrap(),
        "*.png binary\n"
    );
}

#[test]
fn keeps_the_files_own_line_endings_and_quoting() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    write(
        root,
        ".gitattributes",
        "*.sh text eol=lf\r\n\"my docs\" export-ignore   -diff\r\n",
    );
    write(root, "my docs/a.txt", "x");
    run(root, &["add", "."]);
    let rules = repository.export_rules().unwrap();
    assert_eq!(rules.rules[0].pattern, "my docs");
    assert_eq!(rules.left_out, vec!["my docs/a.txt"]);
    repository
        .add_export_rule("notes", ExportRuleKind::LeaveOut)
        .unwrap();
    repository.remove_export_rule(&rules.rules[0]).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join(".gitattributes")).unwrap(),
        "*.sh text eol=lf\r\n\"my docs\"   -diff\r\nnotes export-ignore\r\n"
    );
}

#[test]
fn refuses_what_git_would_ignore_and_tidies_up_its_own_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    write(root, "a.txt", "x");
    run(root, &["add", "."]);
    assert!(
        repository
            .add_export_rule("!a.txt", ExportRuleKind::LeaveOut)
            .is_err()
    );
    assert!(
        repository
            .add_export_rule("./a.txt", ExportRuleKind::LeaveOut)
            .is_err()
    );
    repository
        .add_export_rule("a.txt", ExportRuleKind::LeaveOut)
        .unwrap();
    let rules = repository.export_rules().unwrap();
    assert_eq!(rules.left_out, vec!["a.txt"]);
    // The file Bonsai made goes again with its last rule.
    repository.remove_export_rule(&rules.rules[0]).unwrap();
    assert!(!root.join(".gitattributes").exists());
}

#[cfg(unix)]
#[test]
fn never_writes_through_a_planted_link_and_lists_untracked_rules() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    let target = outside.path().join("profile");
    std::fs::write(&target, "keep me\n").unwrap();
    std::os::unix::fs::symlink(&target, root.join(".gitattributes.bonsai-new")).unwrap();
    write(root, "sub/.gitattributes", "drafts export-ignore\n");
    write(root, "sub/drafts/a.md", "x");
    run(root, &["add", "sub/drafts/a.md"]);
    repository
        .add_export_rule("a.txt", ExportRuleKind::LeaveOut)
        .unwrap();
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep me\n");
    let rules = repository.export_rules().unwrap();
    assert!(
        rules
            .rules
            .iter()
            .any(|rule| rule.file == "sub/.gitattributes" && rule.pattern == "drafts")
    );
    assert_eq!(rules.left_out, vec!["sub/drafts/a.md"]);
}

/// Adding and removing a rule keep the other lines of `.gitattributes`
/// byte for byte, also when the file isn't UTF-8 (a Latin-1 file name).
#[test]
fn keeps_lines_that_are_not_utf8_as_they_are() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    let file = root.join(".gitattributes");
    // "café" in Latin-1, as the files are named on disk.
    let theirs: &[u8] = b"caf\xe9.dat binary\ncaf\xe9.log\texport-ignore -text\r\n";
    std::fs::write(&file, theirs).unwrap();
    repository
        .add_export_rule("/docs", ExportRuleKind::LeaveOut)
        .unwrap();
    let added = [theirs, b"/docs export-ignore\r\n"].concat();
    assert_eq!(
        std::fs::read(&file).unwrap(),
        added,
        "{:?}",
        String::from_utf8_lossy(&std::fs::read(&file).unwrap())
    );

    let rules = repository.export_rules().unwrap().rules;
    assert_eq!(rules.len(), 2);
    // A rule on a line of its own: the line goes, the rest stays.
    let docs = rules.iter().find(|rule| rule.pattern == "/docs").unwrap();
    repository.remove_export_rule(docs).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), theirs);
    // A rule on the line that isn't UTF-8: only the attribute goes.
    let log = rules.iter().find(|rule| rule.line == 2).unwrap();
    repository.remove_export_rule(log).unwrap();
    assert_eq!(
        std::fs::read(&file).unwrap(),
        b"caf\xe9.dat binary\ncaf\xe9.log -text\r\n"
    );
}

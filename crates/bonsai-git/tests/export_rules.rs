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
        "/.github export-ignore\ntests export-ignore\nVERSION export-subst\n"
    );
    let after = repository.export_rules().unwrap();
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
        .find(|rule| rule.pattern == "tests")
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

use std::path::Path;

use bonsai_git::{Git, Repository};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str]) {
    git()
        .run(&git().command(args.iter().copied()).cwd(path))
        .unwrap();
}

#[test]
fn drafts_notes_from_the_commits_since_the_previous_tag() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    for args in [
        &["config", "user.name", "Ada Lovelace"][..],
        &["config", "user.email", "ada@example.com"],
        &["config", "commit.gpgsign", "false"],
        &["config", "tag.gpgsign", "false"],
        &["commit", "-q", "--allow-empty", "-m", "Start"],
        &["tag", "-a", "v1.0.0", "-m", "One"],
        &["commit", "-q", "--allow-empty", "-m", "Add export"],
        &["commit", "-q", "--allow-empty", "-m", "Fix crash"],
        &["tag", "v1.1.0"],
    ] {
        run(root, args);
    }
    let first = repository.release_draft("v1.0.0").unwrap();
    assert_eq!(first.previous, None);
    assert_eq!(first.lines.len(), 1);
    assert!(first.markdown().starts_with("## Changes\n\n- Start ("));

    let second = repository.release_draft("v1.1.0").unwrap();
    assert_eq!(second.previous.as_deref(), Some("v1.0.0"));
    assert_eq!(second.lines.len(), 2);
    assert!(second.lines[0].starts_with("- Fix crash ("));
    assert!(second.markdown().starts_with("## Changes since v1.0.0\n\n"));
}

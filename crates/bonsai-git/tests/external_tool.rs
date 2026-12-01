use std::path::Path;

use bonsai_git::{ChangeKind, Error, Git, Repository};

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
        .args(args)
        // The machine's own settings, such as merge.ff=only, stay out.
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

#[test]
fn resolves_a_conflict_in_the_configured_merge_tool() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let isolated = Git::locate(None)
        .unwrap()
        .with_env("GIT_CONFIG_GLOBAL", "/dev/null")
        .with_env("GIT_CONFIG_NOSYSTEM", "1");
    let repository = Repository::init(&isolated, &root, Some("main")).unwrap();
    std::fs::write(root.join("a.txt"), "base\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "Base"]);
    git(&root, &["switch", "-qc", "other"]);
    std::fs::write(root.join("a.txt"), "theirs\n").unwrap();
    git(&root, &["commit", "-qam", "Theirs"]);
    git(&root, &["switch", "-q", "main"]);
    std::fs::write(root.join("a.txt"), "ours\n").unwrap();
    git(&root, &["commit", "-qam", "Ours"]);
    let merge = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
        .args(["merge", "-q", "other"])
        .current_dir(&root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(!merge.status.success());
    let status = std::process::Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(&root)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&status.stdout), "UU a.txt\n");

    // Nothing set up: Bonsai asks for a tool instead of letting Git guess
    // one that needs a terminal.
    let error = repository.merge_tool(Path::new("a.txt"), None).unwrap_err();
    assert!(matches!(error, Error::Refused(_)), "{error}");

    // A tool that takes their side.
    git(&root, &["config", "merge.tool", "theirs"]);
    git(
        &root,
        &[
            "config",
            "mergetool.theirs.cmd",
            r#"cp "$REMOTE" "$MERGED""#,
        ],
    );
    git(&root, &["config", "mergetool.theirs.trustExitCode", "true"]);
    git(&root, &["config", "mergetool.keepBackup", "false"]);
    repository.merge_tool(Path::new("a.txt"), None).unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "theirs\n"
    );
    let status = repository.snapshot().unwrap();
    assert!(
        status
            .changes
            .iter()
            .all(|change| !matches!(change.kind, ChangeKind::Conflicted(_))),
        "{:?}",
        status.changes
    );

    // Diff tools fall back to the merge tool's setting.
    git(&root, &["config", "difftool.theirs.cmd", "true"]);
    repository
        .diff_tool(Path::new("a.txt"), true, None)
        .unwrap();
}

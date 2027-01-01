//! Git Flow with plain Git: set up, start and finish branches.

use std::path::Path;

use bonsai_git::{FlowConfig, FlowKind, Git, Integration, Repository};

fn git(root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn commit(root: &Path, file: &str, text: &str, message: &str) {
    std::fs::write(root.join(file), text).unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", message]);
}

fn repo() -> (tempfile::TempDir, Repository) {
    let dir = tempfile::tempdir().unwrap();
    let repository =
        Repository::init(&Git::locate(None).unwrap(), dir.path(), Some("master")).unwrap();
    for (key, value) in [
        ("user.name", "Ada"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
        ("tag.gpgSign", "false"),
    ] {
        git(dir.path(), &["config", key, value]);
    }
    commit(dir.path(), "app.txt", "1\n", "Start");
    (dir, repository)
}

#[test]
fn features_and_releases_start_and_finish_where_git_flow_puts_them() {
    let (dir, repository) = repo();
    let root = dir.path();
    assert_eq!(repository.flow_config().unwrap(), None);
    let mut config = repository.flow_defaults();
    assert_eq!(config.main, "master");
    config.tag_prefix = "v".to_owned();
    repository.set_up_flow(&config).unwrap();
    assert_eq!(repository.flow_config().unwrap().as_ref(), Some(&config));
    assert_eq!(
        git(root, &["rev-parse", "develop"]),
        git(root, &["rev-parse", "master"])
    );

    // A feature starts on develop and finishes into it alone.
    repository
        .flow_start(&config, FlowKind::Feature, " login ")
        .unwrap();
    assert_eq!(git(root, &["branch", "--show-current"]), "feature/login");
    commit(root, "login.txt", "form\n", "Add login");
    let feature = config.branch("feature/login").unwrap();
    assert_eq!(
        repository.flow_finish(&config, &feature).unwrap(),
        Integration::Completed
    );
    assert_eq!(git(root, &["branch", "--show-current"]), "develop");
    assert_eq!(git(root, &["branch", "--list", "feature/login"]), "");
    assert_eq!(
        git(root, &["log", "-1", "--format=%s"]),
        "Merge branch 'feature/login' into develop"
    );
    assert!(
        git(root, &["ls-tree", "--name-only", "master"])
            .lines()
            .all(|f| f != "login.txt")
    );

    // A release merges into master, is tagged there, and comes back to develop.
    repository
        .flow_start(&config, FlowKind::Release, "1.0")
        .unwrap();
    commit(root, "app.txt", "1.0\n", "Bump to 1.0");
    let release = config.branch("release/1.0").unwrap();
    assert_eq!(
        repository.flow_finish(&config, &release).unwrap(),
        Integration::Completed
    );
    assert_eq!(git(root, &["show", "master:app.txt"]), "1.0");
    assert_eq!(git(root, &["show", "develop:app.txt"]), "1.0");
    assert_eq!(
        git(root, &["rev-parse", "v1.0^{commit}"]),
        git(root, &["rev-parse", "master"])
    );
    assert!(
        repository
            .flow_start(&config, FlowKind::Release, "1.0")
            .is_err(),
        "the tag exists"
    );
}

#[test]
fn a_conflicted_finish_carries_on_once_resolved() {
    let (dir, repository) = repo();
    let root = dir.path();
    let config = FlowConfig::with_main("master");
    repository.set_up_flow(&config).unwrap();
    repository
        .flow_start(&config, FlowKind::Hotfix, "1.0.1")
        .unwrap();
    commit(root, "app.txt", "hotfix\n", "Fix on master");
    git(root, &["switch", "-q", "develop"]);
    commit(root, "app.txt", "develop\n", "Work on develop");
    git(root, &["switch", "-q", "hotfix/1.0.1"]);

    let hotfix = config.branch("hotfix/1.0.1").unwrap();
    // master takes it cleanly and is tagged; develop conflicts.
    assert_eq!(
        repository.flow_finish(&config, &hotfix).unwrap(),
        Integration::Conflicts
    );
    assert_eq!(git(root, &["show", "master:app.txt"]), "hotfix");
    assert_eq!(
        git(root, &["rev-parse", "1.0.1^{commit}"]),
        git(root, &["rev-parse", "master"])
    );
    std::fs::write(root.join("app.txt"), "both\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "--no-edit"]);

    assert_eq!(
        repository.flow_finish(&config, &hotfix).unwrap(),
        Integration::Completed
    );
    assert_eq!(git(root, &["show", "develop:app.txt"]), "both");
    assert_eq!(git(root, &["branch", "--list", "hotfix/1.0.1"]), "");
}

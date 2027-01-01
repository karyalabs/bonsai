use bonsai_git::{Error, Git, Repository};

/// Git refuses a repository another account owns; trusting exactly that
/// folder lets it open. Needs root to hand the folder to another account,
/// so it only runs there.
#[test]
fn trusts_a_folder_another_account_owns() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("shared repo");
    let global = dir.path().join("gitconfig");
    std::fs::write(&global, "").unwrap();
    let git = Git::locate(None)
        .unwrap()
        .with_env("GIT_CONFIG_GLOBAL", &global)
        .with_env("GIT_CONFIG_NOSYSTEM", "1");
    Repository::init(&git, &repo, Some("main")).unwrap();
    let handed_over = std::process::Command::new("chown")
        .args(["-R", "nobody"])
        .arg(&repo)
        .status()
        .is_ok_and(|status| status.success());
    if !handed_over {
        eprintln!("skipped: can't change the folder's owner here");
        return;
    }
    let Err(Error::DubiousOwnership(folder)) = Repository::open(&git, &repo) else {
        panic!("expected a dubious ownership refusal");
    };
    assert_eq!(folder.file_name().unwrap(), "shared repo");
    bonsai_git::trust_folder(&git, &folder).unwrap();
    // Twice adds it once.
    bonsai_git::trust_folder(&git, &folder).unwrap();
    assert_eq!(
        std::fs::read_to_string(&global)
            .unwrap()
            .matches("directory =")
            .count(),
        1
    );
    Repository::open(&git, &repo).unwrap();
}

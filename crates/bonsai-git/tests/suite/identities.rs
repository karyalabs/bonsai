//! Folder identities: a name and email for every repository under a folder.

use bonsai_git::{Git, Repository};

#[test]
fn a_folder_identity_applies_to_repositories_inside_it() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path().canonicalize().unwrap();
    let global = home.join(".gitconfig");
    std::fs::write(
        &global,
        "[user]\n\tname = Personal\n\temail = me@example.com\n",
    )
    .unwrap();
    let git = Git::locate(None)
        .unwrap()
        .with_env("GIT_CONFIG_GLOBAL", &global)
        .with_env("HOME", &home);
    let dir = home.join("bonsai");
    let work = home.join("work");
    let repo = work.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    Repository::init(&git, &repo, Some("main")).unwrap();
    let other = home.join("oss");
    std::fs::create_dir_all(&other).unwrap();
    Repository::init(&git, &other, Some("main")).unwrap();
    let email = |path: &std::path::Path| {
        git.run(&git.command(["config", "user.email"]).cwd(path))
            .unwrap()
            .stdout_lossy()
            .trim()
            .to_owned()
    };

    assert_eq!(git.folder_identities(Some(&home)).unwrap(), []);
    let identity = git
        .set_folder_identity(
            work.to_str().unwrap(),
            "Ada",
            "ada@work.example",
            &dir,
            Some(&home),
        )
        .unwrap();
    assert_eq!(identity.folder, "~/work/");
    assert_eq!(email(&repo), "ada@work.example");
    assert_eq!(email(&other), "me@example.com");

    // Setting it again changes the same file.
    git.set_folder_identity("~/work", "Ada L.", "ada@corp.example", &dir, Some(&home))
        .unwrap();
    let identities = git.folder_identities(Some(&home)).unwrap();
    assert_eq!(identities.len(), 1);
    assert_eq!(identities[0].name.as_deref(), Some("Ada L."));
    assert_eq!(identities[0].file, identity.file);
    assert_eq!(email(&repo), "ada@corp.example");

    git.remove_folder_identity(&identities[0], &dir).unwrap();
    assert_eq!(email(&repo), "me@example.com");
    assert_eq!(git.folder_identities(Some(&home)).unwrap(), []);
    assert!(!identity.file.exists());
}

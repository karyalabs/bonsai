//! Showing several names and emails as one person with `.mailmap`.

use bonsai_git::{Git, Identity, Repository};

fn git(root: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn combines_and_separates_identities() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("people");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    for (name, email) in [("Ada", "ada@home.io"), ("ada", "ADA@work.io")] {
        git(
            &root,
            &[
                "-c",
                &format!("user.name={name}"),
                "-c",
                &format!("user.email={email}"),
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "work",
            ],
        );
    }
    // An earlier hand-written line is kept.
    std::fs::write(root.join(".mailmap"), "# Team\r\nBo <bo@x.io>\r\n").unwrap();

    let ada = Identity::new("Ada", "ada@home.io");
    let work = Identity::new("ada", "ADA@work.io");
    assert_eq!(
        repository
            .combine_in_mailmap(&ada, &[work.clone(), ada.clone()])
            .unwrap(),
        1
    );
    assert_eq!(
        std::fs::read_to_string(root.join(".mailmap")).unwrap(),
        "# Team\r\nBo <bo@x.io>\r\nAda <ada@home.io> ada <ADA@work.io>\r\n"
    );
    assert_eq!(
        git(&root, &["log", "--use-mailmap", "--format=%aN <%aE>"]),
        "Ada <ada@home.io>\nAda <ada@home.io>\n"
    );
    assert_eq!(
        repository
            .mailmap_names(&[work.clone(), ada.clone()])
            .unwrap(),
        [ada.clone(), ada.clone()]
    );

    // Combining again replaces the line rather than adding a second one.
    let renamed = Identity::new("Ada Lovelace", "ada@home.io");
    repository
        .combine_in_mailmap(&renamed, std::slice::from_ref(&work))
        .unwrap();
    let text = std::fs::read_to_string(root.join(".mailmap")).unwrap();
    assert_eq!(text.matches("ADA@work.io").count(), 1, "{text}");

    assert_eq!(
        repository
            .separate_in_mailmap(std::slice::from_ref(&work))
            .unwrap()
            .removed,
        1
    );
    assert_eq!(
        repository
            .mailmap_names(std::slice::from_ref(&work))
            .unwrap(),
        [work]
    );
    assert_eq!(
        std::fs::read_to_string(root.join(".mailmap")).unwrap(),
        "# Team\r\nBo <bo@x.io>\r\n"
    );
}

#[test]
fn refuses_a_mailmap_it_cant_safely_change() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("odd");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    let ada = Identity::new("Ada", "ada@x.io");
    let old = Identity::new("Ada", "old@x.io");
    std::fs::write(root.join(".mailmap"), b"Jos\xe9 <j@x.io>\n").unwrap();
    assert!(
        repository
            .combine_in_mailmap(&ada, std::slice::from_ref(&old))
            .is_err(),
        "not UTF-8"
    );
    std::fs::remove_file(root.join(".mailmap")).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.path().join("elsewhere"), root.join(".mailmap")).unwrap();
        assert!(
            repository
                .combine_in_mailmap(&ada, std::slice::from_ref(&old))
                .is_err(),
            "a link"
        );
        assert!(!dir.path().join("elsewhere").exists());
    }
}

#[cfg(unix)]
#[test]
fn keeps_the_file_mode_and_refuses_a_left_out_mailmap() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("mode");
    let repository = Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
    let file = root.join(".mailmap");
    std::fs::write(&file, "Bo <bo@x.io>\n").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let ada = Identity::new("Ada", "ada@x.io");
    let old = Identity::new("Ada", "old@x.io");
    repository
        .combine_in_mailmap(&ada, std::slice::from_ref(&old))
        .unwrap();
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );

    git(&root, &["add", ".mailmap"]);
    git(
        &root,
        &[
            "-c",
            "user.name=A",
            "-c",
            "user.email=a@x",
            "commit",
            "-qm",
            "map",
        ],
    );
    git(&root, &["update-index", "--skip-worktree", ".mailmap"]);
    std::fs::remove_file(&file).unwrap();
    let error = repository
        .combine_in_mailmap(&ada, std::slice::from_ref(&old))
        .unwrap_err()
        .to_string();
    assert!(error.contains("left out"), "{error}");
    assert!(!file.exists());
}

use std::path::Path;

use bonsai_git::{Git, RepoSettingsEdit, Repository, SigningChoice};

fn git() -> Git {
    // A stand-in for the global config, so the test doesn't read the machine's.
    Git::locate(None)
        .expect("git is installed")
        .with_env("GIT_CONFIG_GLOBAL", "/dev/null")
        .with_env("GIT_CONFIG_NOSYSTEM", "1")
        .with_env("GIT_CONFIG_COUNT", "2")
        .with_env("GIT_CONFIG_KEY_0", "user.name")
        .with_env("GIT_CONFIG_VALUE_0", "Ada Lovelace")
        .with_env("GIT_CONFIG_KEY_1", "commit.gpgsign")
        .with_env("GIT_CONFIG_VALUE_1", "true")
}

fn repo() -> (tempfile::TempDir, Repository) {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    (dir, repository)
}

/// A value in the repository's own config.
fn config(repository: &Repository, key: &str) -> Option<String> {
    let git = git();
    let output = git
        .run_unchecked(
            &git.command(["config", "--local", "--get", key])
                .cwd(repository.root()),
        )
        .unwrap();
    output
        .status
        .success()
        .then(|| output.stdout_lossy().trim().to_owned())
}

#[test]
fn a_lightweight_tag_skips_signing_that_needs_a_message() {
    let (dir, repository) = repo();
    let run = |args: &[&str]| {
        let git = git();
        git.run(&git.command(args.iter().copied()).cwd(dir.path()))
            .unwrap();
    };
    run(&[
        "-c",
        "user.name=A",
        "-c",
        "user.email=a@x",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-qm",
        "one",
    ]);
    run(&["config", "tag.gpgSign", "true"]);
    repository.create_tag("v1", None, None).unwrap();
    assert!(
        repository
            .snapshot()
            .unwrap()
            .tags
            .iter()
            .any(|t| t.name == "v1")
    );
}

#[test]
fn overrides_and_clears_identity_signing_and_pruning() {
    let (_dir, repository) = repo();
    let settings = repository.repo_settings().unwrap();
    assert_eq!(settings.name.local, None);
    assert_eq!(settings.name.inherited.as_deref(), Some("Ada Lovelace"));
    assert_eq!(settings.signing(), SigningChoice::Inherit);
    assert!(settings.inherits_signing());

    let edit = RepoSettingsEdit {
        name: Some("Ada".into()),
        email: Some(" ada@example.com ".into()),
        signing: SigningChoice::Ssh,
        key: Some("~/.ssh/id_ed25519.pub".into()),
        prune: Some(true),
        rerere: Some(true),
        update_refs: Some(true),
        fsmonitor: Some(true),
        show_base: Some(true),
    };
    repository.apply_repo_settings(&edit).unwrap();
    let settings = repository.repo_settings().unwrap();
    assert_eq!(settings.name.effective(), Some("Ada"));
    assert_eq!(settings.email.local.as_deref(), Some("ada@example.com"));
    assert_eq!(settings.signing(), SigningChoice::Ssh);
    assert_eq!(config(&repository, "tag.gpgSign").as_deref(), Some("true"));
    assert_eq!(settings.key.local.as_deref(), Some("~/.ssh/id_ed25519.pub"));
    assert_eq!(settings.prune.local.as_deref(), Some("true"));
    assert_eq!(settings.rerere.local.as_deref(), Some("true"));
    assert_eq!(settings.update_refs.local.as_deref(), Some("true"));
    assert_eq!(settings.fsmonitor.local.as_deref(), Some("true"));
    assert_eq!(settings.shows_base(), Some(true));
    assert!(settings.effectively_shows_base());

    repository
        .apply_repo_settings(&RepoSettingsEdit {
            name: None,
            email: Some("  ".into()),
            signing: SigningChoice::Off,
            key: None,
            prune: None,
            rerere: None,
            update_refs: None,
            fsmonitor: None,
            show_base: None,
        })
        .unwrap();
    let settings = repository.repo_settings().unwrap();
    assert_eq!(settings.name.local, None);
    assert_eq!(settings.name.effective(), Some("Ada Lovelace"));
    assert_eq!(settings.email.local, None);
    assert_eq!(settings.signing(), SigningChoice::Off);
    assert_eq!(config(&repository, "tag.gpgSign").as_deref(), Some("false"));
    assert_eq!(settings.format.local, None);
    assert_eq!(settings.prune.local, None);
    assert_eq!(settings.rerere.local, None);
    assert_eq!(settings.update_refs.local, None);
    assert_eq!(settings.fsmonitor.local, None);
    assert_eq!(settings.shows_base(), None);
}

#[test]
fn registers_for_background_maintenance() {
    let dir = tempfile::tempdir().unwrap();
    let global = dir.path().join("gitconfig");
    std::fs::write(&global, "").unwrap();
    let git = Git::locate(None)
        .unwrap()
        .with_env("GIT_CONFIG_GLOBAL", &global)
        .with_env("GIT_CONFIG_NOSYSTEM", "1");
    let root = dir.path().join("repo");
    let repository = Repository::init(&git, &root, Some("main")).unwrap();
    assert!(!repository.repo_settings().unwrap().maintained);
    // Scheduling needs launchd or cron, which test machines may lack.
    repository.set_background_maintenance(true, false).unwrap();
    assert!(repository.repo_settings().unwrap().maintained);
    assert!(
        std::fs::read_to_string(&global)
            .unwrap()
            .contains("[maintenance]")
    );
    repository.set_background_maintenance(false, false).unwrap();
    assert!(!repository.repo_settings().unwrap().maintained);
    // Taking out a repository that isn't in is fine, on any Git.
    repository.set_background_maintenance(false, false).unwrap();
}

fn run(root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(root)
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn remembered_resolutions_resolve_the_same_conflict_again() {
    let (dir, repository) = repo();
    let root = dir.path();
    std::fs::write(root.join("fruit.txt"), "apple\n").unwrap();
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "base"]);
    run(root, &["checkout", "-qb", "pear"]);
    std::fs::write(root.join("fruit.txt"), "pear\n").unwrap();
    run(root, &["commit", "-qam", "pear"]);
    run(root, &["checkout", "-q", "main"]);
    std::fs::write(root.join("fruit.txt"), "plum\n").unwrap();
    run(root, &["commit", "-qam", "plum"]);
    repository
        .apply_repo_settings(&RepoSettingsEdit {
            name: None,
            email: None,
            signing: SigningChoice::Off,
            key: None,
            prune: None,
            rerere: Some(true),
            update_refs: None,
            fsmonitor: None,
            show_base: None,
        })
        .unwrap();

    run(root, &["merge", "-q", "pear"]);
    std::fs::write(root.join("fruit.txt"), "pear and plum\n").unwrap();
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "merge"]);
    run(root, &["reset", "-q", "--hard", "HEAD~1"]);

    // The same merge again resolves, and stages, the conflict by itself.
    run(root, &["merge", "-q", "pear"]);
    assert_eq!(
        std::fs::read_to_string(root.join("fruit.txt")).unwrap(),
        "pear and plum\n"
    );
    assert_eq!(run(root, &["diff", "--name-only", "--diff-filter=U"]), "");
}

#[cfg(unix)]
#[test]
fn lists_hooks_and_turns_them_on_and_off() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, repository) = repo();
    let hooks = dir.path().join(".git/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let write = |name: &str, mode: u32| {
        let path: &Path = &hooks.join(name);
        std::fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    write("pre-commit", 0o755);
    write("commit-msg", 0o644);
    write("notes.txt", 0o755);

    let settings = repository.repo_settings().unwrap();
    let listed: Vec<(&str, bool)> = settings
        .hooks
        .iter()
        .map(|h| (h.name.as_str(), h.enabled))
        .collect();
    assert_eq!(listed, [("commit-msg", false), ("pre-commit", true)]);

    repository.set_hook_enabled("pre-commit", false).unwrap();
    repository.set_hook_enabled("commit-msg", true).unwrap();
    let settings = repository.repo_settings().unwrap();
    assert!(
        settings
            .hooks
            .iter()
            .all(|h| h.enabled != (h.name == "pre-commit"))
    );
    assert!(repository.set_hook_enabled("notes.txt", true).is_err());
    assert!(!settings.hooks_shared);
    // A hook that links to a tracked script stays as it is too.
    std::fs::write(dir.path().join("check.sh"), "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(
        dir.path().join("check.sh"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    std::os::unix::fs::symlink("../../check.sh", hooks.join("pre-rebase")).unwrap();
    assert!(repository.set_hook_enabled("pre-rebase", false).is_err());
    assert_eq!(
        std::fs::metadata(dir.path().join("check.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o111,
        0o111
    );

    // Hooks tracked in the repository through core.hooksPath stay as
    // they are: changing one would be a change to commit.
    let tracked = dir.path().join(".githooks");
    std::fs::create_dir_all(&tracked).unwrap();
    std::fs::write(tracked.join("pre-push"), "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(
        tracked.join("pre-push"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    repository
        .set_local_config("core.hooksPath", Some(".githooks"))
        .unwrap();
    let settings = repository.repo_settings().unwrap();
    assert!(settings.hooks_shared);
    assert!(repository.set_hook_enabled("pre-push", false).is_err());
    let mode = std::fs::metadata(tracked.join("pre-push"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o111, 0o111);
}

#[test]
fn rebasing_moves_stacked_branches_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // Without the signing the other tests' config turns on.
    let git = Git::locate(None)
        .unwrap()
        .with_env("GIT_CONFIG_GLOBAL", "/dev/null")
        .with_env("GIT_CONFIG_NOSYSTEM", "1");
    let repository = Repository::init(&git, root, Some("main")).unwrap();
    std::fs::write(root.join("base.txt"), "1\n").unwrap();
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "base"]);
    run(root, &["checkout", "-qb", "part-1"]);
    std::fs::write(root.join("one.txt"), "1\n").unwrap();
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "part 1"]);
    run(root, &["checkout", "-qb", "part-2"]);
    std::fs::write(root.join("two.txt"), "2\n").unwrap();
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "part 2"]);
    run(root, &["checkout", "-q", "main"]);
    std::fs::write(root.join("base.txt"), "2\n").unwrap();
    run(root, &["commit", "-qam", "main moves on"]);
    run(root, &["checkout", "-q", "part-2"]);
    repository
        .apply_repo_settings(&RepoSettingsEdit {
            name: Some("Ada".into()),
            email: Some("ada@example.com".into()),
            signing: SigningChoice::Off,
            key: None,
            prune: None,
            rerere: None,
            update_refs: Some(true),
            fsmonitor: None,
            show_base: None,
        })
        .unwrap();

    repository.rebase("main").unwrap();
    // part-1 moved with the stack: it is part-2's parent again, on main.
    assert_eq!(
        run(root, &["rev-parse", "part-1"]),
        run(root, &["rev-parse", "part-2~1"])
    );
    assert_eq!(
        run(root, &["rev-parse", "part-1~1"]),
        run(root, &["rev-parse", "main"])
    );
}

#[test]
fn conflicts_show_the_original_lines_when_asked() {
    let (dir, repository) = repo();
    let root = dir.path();
    std::fs::write(root.join("fruit.txt"), "apple\n").unwrap();
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "base"]);
    run(root, &["checkout", "-qb", "pear"]);
    std::fs::write(root.join("fruit.txt"), "pear\n").unwrap();
    run(root, &["commit", "-qam", "pear"]);
    run(root, &["checkout", "-q", "main"]);
    std::fs::write(root.join("fruit.txt"), "plum\n").unwrap();
    run(root, &["commit", "-qam", "plum"]);
    let edit = |show_base| RepoSettingsEdit {
        name: None,
        email: None,
        signing: SigningChoice::Off,
        key: None,
        prune: None,
        rerere: None,
        update_refs: None,
        fsmonitor: None,
        show_base,
    };
    let base = |repository: &bonsai_git::Repository| {
        repository
            .read_conflicts(Path::new("fruit.txt"))
            .unwrap()
            .into_iter()
            .find_map(|segment| match segment {
                bonsai_git::Segment::Conflict(conflict) => Some(conflict.base),
                bonsai_git::Segment::Common(_) => None,
            })
            .unwrap()
    };

    repository.apply_repo_settings(&edit(Some(true))).unwrap();
    run(root, &["merge", "-q", "pear"]);
    assert_eq!(base(&repository), Some(vec!["apple\n".to_owned()]));
    run(root, &["merge", "--abort"]);

    repository.apply_repo_settings(&edit(Some(false))).unwrap();
    assert_eq!(
        repository.repo_settings().unwrap().shows_base(),
        Some(false)
    );
    run(root, &["merge", "-q", "pear"]);
    assert_eq!(base(&repository), None);
}

#[test]
fn keeps_a_hand_set_conflict_style_on_save() {
    let (dir, repository) = repo();
    run(dir.path(), &["config", "merge.conflictStyle", "diff3"]);
    let settings = repository.repo_settings().unwrap();
    assert_eq!(settings.shows_base(), Some(true));
    repository
        .apply_repo_settings(&RepoSettingsEdit {
            name: None,
            email: None,
            signing: SigningChoice::Inherit,
            key: None,
            prune: None,
            rerere: None,
            update_refs: None,
            fsmonitor: None,
            show_base: settings.shows_base(),
        })
        .unwrap();
    assert_eq!(
        config(&repository, "merge.conflictStyle").as_deref(),
        Some("diff3")
    );
}

/// The edit Repository Settings saves when the sheet is opened and only the
/// name is typed: every other field as the sheet fills it from what it read
/// (`RepoSettingsSheet::load` and `edit` in the app).
fn edit_as_the_sheet_fills_it(repository: &Repository, name: &str) -> RepoSettingsEdit {
    let settings = repository.repo_settings().unwrap();
    let is_true = |v: &str| matches!(v.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1");
    RepoSettingsEdit {
        name: Some(name.to_owned()),
        email: settings.email.local.clone(),
        signing: settings.signing(),
        key: settings.key.local.clone(),
        prune: settings.prune.local.as_deref().map(is_true),
        rerere: settings.rerere.local.as_deref().map(is_true),
        update_refs: settings.update_refs.local.as_deref().map(is_true),
        fsmonitor: settings.fsmonitor.local.as_deref().map(is_true),
        show_base: settings.shows_base(),
    }
}

#[test]
fn saving_only_a_name_leaves_hand_written_settings_alone() {
    let (dir, repository) = repo();
    let run = |args: &[&str]| {
        let git = git();
        git.run(&git.command(args.iter().copied()).cwd(dir.path()))
            .unwrap();
    };
    // Written by hand in .git/config, all valid for Git.
    let by_hand = [
        // S/MIME signing with gpgsm.
        ("commit.gpgsign", "true"),
        ("gpg.format", "x509"),
        // Commits follow the global choice here; tags are never signed.
        ("tag.gpgSign", "false"),
        // Rerere itself is turned on globally; this repository stages
        // what it resolves.
        ("rerere.autoUpdate", "true"),
        // A Watchman hook rather than the built-in monitor.
        ("core.fsmonitor", ".git/hooks/query-watchman"),
        ("core.untrackedCache", "keep"),
    ];
    for (key, value) in by_hand {
        run(&["config", "--local", key, value]);
    }
    let edit = edit_as_the_sheet_fills_it(&repository, "Grace Hopper");
    repository.apply_repo_settings(&edit).unwrap();
    assert_eq!(
        config(&repository, "user.name").as_deref(),
        Some("Grace Hopper")
    );
    let changed: Vec<String> = by_hand
        .iter()
        .filter_map(|(key, value)| {
            let now = config(&repository, key);
            (now.as_deref() != Some(*value)).then(|| format!("{key}: {value} -> {now:?}"))
        })
        .collect();
    assert!(
        changed.is_empty(),
        "saving a new name rewrote settings nobody touched: {changed:#?}"
    );
}

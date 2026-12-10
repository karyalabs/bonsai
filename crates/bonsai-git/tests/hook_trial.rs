use std::path::Path;

use bonsai_git::{Git, Repository};

fn run(dir: &Path, args: &[&str]) {
    let git = Git::locate(None).unwrap();
    let mut full = vec![
        "-c",
        "user.name=Ada",
        "-c",
        "user.email=ada@example.com",
        "-c",
        "commit.gpgsign=false",
    ];
    full.extend_from_slice(args);
    git.run(&git.command(full).cwd(dir)).unwrap();
}

#[cfg(unix)]
fn executable(path: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[test]
fn tries_hooks_as_git_runs_them_and_with_another_path() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("mill");
    std::fs::create_dir(&root).unwrap();
    run(&root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("a"), "a\n").unwrap();
    run(&root, &["add", "."]);
    run(&root, &["commit", "-qm", "Start"]);
    // A tool only a shell's PATH would find.
    let tools = temp.path().join("tools");
    std::fs::create_dir(&tools).unwrap();
    executable(&tools.join("lint-mill"), "#!/bin/sh\necho linted\n");
    let hooks = root.join(".git/hooks");
    executable(&hooks.join("pre-commit"), "#!/bin/sh\nlint-mill\n");
    executable(
        &hooks.join("commit-msg"),
        "#!/bin/sh\ngrep -q 'Try the hook' \"$1\" && echo message ok\n",
    );
    executable(&hooks.join("pre-push"), "#!/bin/sh\necho \"push to $1\"\n");

    let git = Git::locate(None).unwrap();
    let repository = Repository::open(&git, &root).unwrap();
    let names: Vec<String> = repository
        .hooks()
        .unwrap()
        .into_iter()
        .map(|h| h.name)
        .collect();
    assert_eq!(names, ["commit-msg", "pre-commit", "pre-push"]);

    let failed = repository.try_hook("pre-commit", None).unwrap();
    assert!(!failed.success);
    assert!(failed.missing_program(), "{failed:?}");

    let mut path = std::env::split_paths(&std::env::var_os("PATH").unwrap()).collect::<Vec<_>>();
    path.push(tools.clone());
    git.use_path(Some(std::env::join_paths(path).unwrap()));
    let passed = repository.try_hook("pre-commit", None).unwrap();
    assert!(passed.success, "{passed:?}");
    assert_eq!(passed.output.trim(), "linted");

    let message = repository.try_hook("commit-msg", None).unwrap();
    assert_eq!(message.output.trim(), "message ok", "{message:?}");
    assert!(!root.join(".git/BONSAI_HOOK_TRIAL_MSG").exists());
    let push = repository.try_hook("pre-push", None).unwrap();
    assert!(push.success && push.output.contains("push to "), "{push:?}");
    assert!(repository.try_hook("pre-rebase", None).is_err());
    git.use_path(None);
}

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
    let left: Vec<_> = std::fs::read_dir(root.join(".git"))
        .unwrap()
        .filter_map(|entry| {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            name.starts_with("BONSAI_HOOK_TRIAL_MSG").then_some(name)
        })
        .collect();
    assert!(left.is_empty(), "{left:?}");
    let push = repository.try_hook("pre-push", None).unwrap();
    assert!(push.success && push.output.contains("push to "), "{push:?}");
    assert!(repository.try_hook("pre-rebase", None).is_err());
    git.use_path(None);
}

#[cfg(unix)]
fn init(temp: &Path) -> std::path::PathBuf {
    let root = temp.join("mill");
    std::fs::create_dir(&root).unwrap();
    run(&root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("a"), "a\n").unwrap();
    run(&root, &["add", "."]);
    run(&root, &["commit", "-qm", "Start"]);
    root
}

#[cfg(unix)]
#[test]
fn a_hook_that_leaves_something_running_still_finishes() {
    let temp = tempfile::tempdir().unwrap();
    let root = init(temp.path());
    executable(
        &root.join(".git/hooks/post-checkout"),
        "#!/bin/sh\necho indexed\nsleep 30 &\n",
    );
    let git = Git::locate(None).unwrap();
    let repository = Repository::open(&git, &root).unwrap();
    let started = std::time::Instant::now();
    let trial = repository.try_hook("post-checkout", None).unwrap();
    assert!(trial.success, "{trial:?}");
    assert_eq!(trial.output.trim(), "indexed");
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
}

#[cfg(unix)]
#[test]
fn a_stopped_hook_gets_to_put_things_back() {
    let temp = tempfile::tempdir().unwrap();
    let root = init(temp.path());
    let put_back = temp.path().join("put-back");
    executable(
        &root.join(".git/hooks/pre-commit"),
        &format!(
            "#!/bin/sh\ntrap 'sleep 1; touch {}; exit 1' TERM\nwhile :; do sleep 0.1; done\n",
            put_back.display()
        ),
    );
    let git = Git::locate(None).unwrap();
    let repository = Repository::open(&git, &root).unwrap();
    let cancel = bonsai_git::CancelToken::new();
    let stop = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(500));
        stop.cancel();
    });
    let result = repository.try_hook("pre-commit", Some(cancel));
    assert!(
        matches!(result, Err(bonsai_git::Error::Cancelled)),
        "{result:?}"
    );
    assert!(put_back.exists());
}

#[cfg(unix)]
#[test]
fn only_husky_hooks_with_a_script_are_listed() {
    let temp = tempfile::tempdir().unwrap();
    let root = init(temp.path());
    let stubs = root.join(".husky/_");
    std::fs::create_dir_all(&stubs).unwrap();
    for name in ["pre-commit", "pre-push", "commit-msg"] {
        executable(&stubs.join(name), "#!/bin/sh\n. \"$(dirname \"$0\")/h\"\n");
    }
    std::fs::write(root.join(".husky/pre-commit"), "npm test\n").unwrap();
    run(&root, &["config", "core.hooksPath", ".husky/_"]);
    let git = Git::locate(None).unwrap();
    let repository = Repository::open(&git, &root).unwrap();
    let names: Vec<String> = repository
        .hooks()
        .unwrap()
        .into_iter()
        .map(|h| h.name)
        .collect();
    assert_eq!(names, ["pre-commit"]);
}

#[test]
fn only_a_missing_program_counts_as_one() {
    let trial = |code, output: &str| bonsai_git::HookTrial {
        success: false,
        code: Some(code),
        output: output.to_owned(),
        took: std::time::Duration::ZERO,
    };
    assert!(trial(127, "").missing_program());
    assert!(trial(1, "hook: line 2: eslint: command not found").missing_program());
    assert!(trial(1, "env: node: No such file or directory").missing_program());
    assert!(trial(1, "/bin/sh: 1: lint: not found").missing_program());
    assert!(!trial(1, "cat: .env: No such file or directory").missing_program());
    assert!(!trial(1, "fatal: could not open x: No such file or directory").missing_program());
}

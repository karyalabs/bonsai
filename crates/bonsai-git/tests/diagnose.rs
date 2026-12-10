use bonsai_git::{ConnectionProblem, Git, Repository, Transport};

fn run(dir: &std::path::Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(status.success(), "{args:?}");
}

#[test]
fn reports_what_stands_in_the_way() {
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("origin");
    let work = dir.path().join("work");
    std::fs::create_dir_all(&origin).unwrap();
    run(&origin, &["init", "-q", "-b", "main"]);
    run(&origin, &["commit", "-q", "--allow-empty", "-m", "Start"]);
    std::fs::create_dir_all(&work).unwrap();
    run(&work, &["init", "-q", "-b", "main"]);
    run(
        &work,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    run(&work, &["remote", "add", "gone", "/nowhere/at/all.git"]);
    // Nothing listens on port 9; a rewrite points the remote there.
    run(&work, &["remote", "add", "web", "corp:team/app.git"]);
    run(
        &work,
        &["config", "url.http://127.0.0.1:9/.insteadOf", "corp:"],
    );
    run(&work, &["config", "http.sslVerify", "false"]);

    let git = Git::locate(None)
        .unwrap()
        .with_env("GIT_CONFIG_GLOBAL", "/dev/null")
        .with_env("GIT_CONFIG_NOSYSTEM", "1")
        .with_env("NO_PROXY", "127.0.0.1")
        .with_env("no_proxy", "127.0.0.1");
    let repository = Repository::open(&git, &work).unwrap();

    let report = repository.check_connection("origin", None).unwrap();
    assert_eq!(report.transport, Transport::Local);
    assert_eq!(report.outcome, Ok(1));

    let report = repository.check_connection("gone", None).unwrap();
    assert_eq!(report.outcome, Err(ConnectionProblem::NotFound));

    let report = repository.check_connection("web", None).unwrap();
    assert_eq!(report.transport, Transport::Http);
    assert_eq!(report.url, "http://127.0.0.1:9/team/app.git");
    assert_eq!(report.configured.as_deref(), Some("corp:team/app.git"));
    assert!(
        report
            .settings
            .iter()
            .any(|setting| setting.name == "http.sslverify" && setting.risky)
    );
    assert_eq!(
        report.outcome,
        Err(ConnectionProblem::Unreachable),
        "{}",
        report.log
    );
    assert!(report.log.contains("== Info"), "{}", report.log);
}

use std::path::Path;

use bonsai_git::{CancelToken, Forecast, ForecastPair, Git, Repository};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str]) -> String {
    git()
        .run(&git().command(args.iter().copied()).cwd(path))
        .unwrap()
        .stdout_lossy()
}

fn write(root: &Path, name: &str, text: &str) {
    std::fs::write(root.join(name), text).unwrap();
}

/// A branch off `from` that writes `text` to `file`.
fn branch(root: &Path, name: &str, from: &str, file: &str, text: &str) {
    run(root, &["switch", "-qc", name, from]);
    write(root, file, text);
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", name]);
}

#[test]
fn forecasts_conflicts_with_the_main_branch_and_between_branches() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    Repository::init(&git(), root, Some("main")).unwrap();
    for (key, value) in [
        ("user.name", "Ada"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(root, &["config", key, value]);
    }
    write(root, "a.txt", "base\n");
    write(root, "b.txt", "base\n");
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "Start"]);
    branch(root, "landed", "main", "c.txt", "c\n");
    branch(root, "clash-main", "main", "a.txt", "clash\n");
    branch(root, "left", "main", "b.txt", "left\n");
    branch(root, "right", "main", "b.txt", "right\n");
    run(root, &["switch", "-q", "main"]);
    run(root, &["merge", "-q", "--ff-only", "landed"]);
    write(root, "a.txt", "main\n");
    run(root, &["commit", "-qam", "main moves on"]);
    let head = run(root, &["rev-parse", "HEAD"]);
    let objects = run(root, &["count-objects", "-v"]);

    let repository = Repository::open(&git(), root).unwrap();
    let forecast = repository
        .conflict_forecast("main", "main", 10, &CancelToken::new())
        .unwrap();
    let mut names: Vec<&str> = forecast.branches.iter().map(|b| b.name.as_str()).collect();
    names.sort_unstable();
    // Merged branches are left out.
    assert_eq!(names, vec!["clash-main", "left", "right"]);
    let find = |name: &str| {
        forecast
            .branches
            .iter()
            .position(|b| b.name == name)
            .unwrap()
    };
    let clash = &forecast.branches[find("clash-main")];
    assert_eq!(clash.onto_trunk, Forecast::Conflicts(vec!["a.txt".into()]));
    assert_eq!((clash.ahead, clash.behind), (1, 2));
    assert_eq!(forecast.branches[find("left")].onto_trunk, Forecast::Clean);
    let (left, right) = (find("left"), find("right"));
    assert_eq!(
        forecast.pairs,
        vec![ForecastPair {
            first: left.min(right),
            second: left.max(right),
            files: vec!["b.txt".into()],
        }]
    );
    // Nothing moved and nothing was written.
    assert_eq!(run(root, &["rev-parse", "HEAD"]), head);
    assert_eq!(run(root, &["count-objects", "-v"]), objects);
    assert_eq!(run(root, &["status", "--porcelain"]), "");

    let limited = repository
        .conflict_forecast("main", "main", 1, &CancelToken::new())
        .unwrap();
    assert_eq!((limited.branches.len(), limited.more), (1, 2));
    assert!(
        repository
            .conflict_forecast("main", "main", 10, &{
                let cancel = CancelToken::new();
                cancel.cancel();
                cancel
            })
            .is_err()
    );
}

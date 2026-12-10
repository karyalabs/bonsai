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

fn init(root: &Path) {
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
}

fn forecast(root: &Path, limit: usize) -> bonsai_git::ConflictForecast {
    Repository::open(&git(), root)
        .unwrap()
        .conflict_forecast("main", "main", limit, &|_| {}, &CancelToken::new())
        .unwrap()
}

fn position(forecast: &bonsai_git::ConflictForecast, name: &str) -> usize {
    forecast
        .branches
        .iter()
        .position(|b| b.name == name)
        .unwrap()
}

#[test]
fn forecasts_conflicts_with_the_main_branch_and_between_branches() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    init(root);
    branch(root, "landed", "main", "c.txt", "c\n");
    branch(root, "clash-main", "main", "a.txt", "clash\n");
    branch(root, "left", "main", "b.txt", "left\n");
    branch(root, "right", "main", "b.txt", "right\n");
    // Stacked on left: landing both conflicts with nothing.
    branch(root, "left-more", "left", "d.txt", "more\n");
    run(root, &["switch", "-q", "main"]);
    run(root, &["merge", "-q", "--ff-only", "landed"]);
    write(root, "a.txt", "main\n");
    run(root, &["commit", "-qam", "main moves on"]);
    let head = run(root, &["rev-parse", "HEAD"]);
    let objects = run(root, &["count-objects", "-v"]);

    let forecast = forecast(root, 10);
    let mut names: Vec<&str> = forecast.branches.iter().map(|b| b.name.as_str()).collect();
    names.sort_unstable();
    // Merged branches are left out.
    assert_eq!(names, vec!["clash-main", "left", "left-more", "right"]);
    let clash = &forecast.branches[position(&forecast, "clash-main")];
    assert_eq!(clash.onto_trunk, Forecast::Conflicts(vec!["a.txt".into()]));
    assert_eq!((clash.ahead, clash.behind), (Some(1), Some(2)));
    let (left, right, more) = (
        position(&forecast, "left"),
        position(&forecast, "right"),
        position(&forecast, "left-more"),
    );
    assert_eq!(forecast.branches[left].onto_trunk, Forecast::Clean);
    let mut pairs: Vec<(usize, usize)> = forecast
        .pairs
        .iter()
        .map(|pair| (pair.first.min(pair.second), pair.first.max(pair.second)))
        .collect();
    pairs.sort_unstable();
    let mut expected = vec![
        (left.min(right), left.max(right)),
        (more.min(right), more.max(right)),
    ];
    expected.sort_unstable();
    assert_eq!(pairs, expected);
    assert!(forecast.pairs.iter().all(|pair| pair.files == ["b.txt"]));
    assert_eq!(forecast.pairs_unknown, 0);
    // Nothing moved and nothing was written.
    assert_eq!(run(root, &["rev-parse", "HEAD"]), head);
    assert_eq!(run(root, &["count-objects", "-v"]), objects);
    assert_eq!(run(root, &["status", "--porcelain"]), "");

    let limited = self::forecast(root, 1);
    assert_eq!((limited.branches.len(), limited.more), (1, 3));
    let cancel = CancelToken::new();
    cancel.cancel();
    assert!(
        Repository::open(&git(), root)
            .unwrap()
            .conflict_forecast("main", "main", 10, &|_| {}, &cancel)
            .is_err()
    );
}

#[test]
fn a_pair_forked_at_different_points_only_shows_its_own_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    init(root);
    branch(root, "old", "main", "b.txt", "old\n");
    // Main changes a.txt, then a newer branch starts from there.
    run(root, &["switch", "-q", "main"]);
    write(root, "a.txt", "main\n");
    run(root, &["commit", "-qam", "main changes a"]);
    branch(root, "new", "main", "b.txt", "new\n");
    run(root, &["switch", "-q", "main"]);
    // Main changes a.txt again: neither branch touched it.
    write(root, "a.txt", "main again\n");
    run(root, &["commit", "-qam", "main changes a again"]);

    let forecast = forecast(root, 10);
    assert!(
        forecast
            .branches
            .iter()
            .all(|branch| branch.onto_trunk == Forecast::Clean)
    );
    let (old, new) = (position(&forecast, "old"), position(&forecast, "new"));
    assert_eq!(forecast.pairs.len(), 1);
    let pair = &forecast.pairs[0];
    assert_eq!(
        (pair.first.min(pair.second), pair.first.max(pair.second)),
        (old.min(new), old.max(new))
    );
    assert_eq!(pair.files, ["b.txt"]);
}

#[test]
fn branches_touching_different_files_are_not_paired() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    init(root);
    branch(root, "one", "main", "a.txt", "one\n");
    branch(root, "two", "main", "b.txt", "two\n");
    run(root, &["switch", "-q", "main"]);
    let last = std::cell::Cell::new(None);
    let forecast = Repository::open(&git(), root)
        .unwrap()
        .conflict_forecast(
            "main",
            "main",
            10,
            &|step| last.set(Some(step)),
            &CancelToken::new(),
        )
        .unwrap();
    assert_eq!(forecast.pairs, Vec::<ForecastPair>::new());
    assert_eq!(forecast.pairs_unknown, 0);
    // Two merges into main, and no pair tried.
    let last = last.get().unwrap();
    assert_eq!((last.done, last.total), (2, 2));
}

#[test]
fn a_file_and_a_folder_of_the_same_name_are_paired() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    init(root);
    branch(root, "file", "main", "notes", "a file\n");
    run(root, &["switch", "-qc", "folder", "main"]);
    std::fs::create_dir(root.join("notes")).unwrap();
    write(root, "notes/today.md", "a folder\n");
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "folder"]);
    run(root, &["switch", "-q", "main"]);
    let forecast = forecast(root, 10);
    assert_eq!(forecast.pairs.len() + forecast.pairs_unknown, 1);
}

#[test]
fn unrelated_history_is_unknown_not_clean() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    init(root);
    run(root, &["switch", "-q", "--orphan", "pages"]);
    write(root, "index.html", "hi\n");
    run(root, &["add", "index.html"]);
    run(root, &["commit", "-qm", "pages"]);
    run(root, &["switch", "-q", "main"]);
    let forecast = forecast(root, 10);
    assert!(matches!(
        forecast.branches[0].onto_trunk,
        Forecast::Unknown(ref why) if !why.is_empty()
    ));
}

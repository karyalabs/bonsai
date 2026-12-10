use std::path::{Path, PathBuf};

use bonsai_git::{Git, GrepQuery, Repository};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str]) {
    git()
        .run(&git().command(args.iter().copied()).cwd(path))
        .unwrap();
}

#[test]
fn lists_tracked_files_but_not_untracked_or_ignored_ones() {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src/ui")).unwrap();
    for (file, text) in [
        ("README.md", "hi\n"),
        ("src/main.rs", "fn main() {}\n"),
        ("src/ui/a b.rs", "\n"),
        (".gitignore", "*.log\n"),
    ] {
        std::fs::write(root.join(file), text).unwrap();
    }
    run(root, &["add", "--all"]);
    std::fs::write(root.join("new.txt"), "untracked\n").unwrap();
    std::fs::write(root.join("debug.log"), "ignored\n").unwrap();
    // Deleted in the work tree only: still tracked.
    std::fs::remove_file(root.join("README.md")).unwrap();

    let files = repository.tracked_files().unwrap();
    assert_eq!(
        files,
        [".gitignore", "README.md", "src/main.rs", "src/ui/a b.rs"]
            .map(PathBuf::from)
            .to_vec()
    );
}

#[test]
fn lists_a_commits_files() {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    let root = dir.path();
    for (key, value) in [
        ("user.name", "Ada"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(root, &["config", key, value]);
    }
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/old.rs"), "old\n").unwrap();
    run(root, &["add", "--all"]);
    run(root, &["commit", "-qm", "first"]);
    run(root, &["tag", "v1"]);
    run(root, &["rm", "-q", "src/old.rs"]);
    std::fs::write(root.join("new.rs"), "new\n").unwrap();
    run(root, &["add", "--all"]);
    run(root, &["commit", "-qm", "second"]);

    assert_eq!(
        repository.files_at(Some("v1")).unwrap(),
        [PathBuf::from("src/old.rs")]
    );
    assert_eq!(
        repository.files_at(Some("main")).unwrap(),
        [PathBuf::from("new.rs")]
    );
    assert!(repository.files_at(Some("nope")).is_err());
}

#[test]
fn stops_tracking_and_ignores_a_file_but_keeps_it_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    let root = dir.path();
    std::fs::write(root.join(".env"), "TOKEN=1\n").unwrap();
    std::fs::write(root.join("main.rs"), "\n").unwrap();
    run(root, &["add", "--all"]);

    repository.stop_tracking(&[PathBuf::from(".env")]).unwrap();
    assert_eq!(
        repository.tracked_files().unwrap(),
        [PathBuf::from("main.rs")]
    );
    assert!(root.join(".env").exists());
    assert_eq!(
        std::fs::read_to_string(root.join(".gitignore")).unwrap(),
        "/.env\n"
    );
}

#[test]
fn searches_file_contents_in_the_work_tree_and_at_a_revision() {
    let git = bonsai_git::Git::locate(None).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let repository = bonsai_git::Repository::init(&git, dir.path(), Some("main")).unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/mill.rs"),
        "fn grind() {}\n// Grind slowly\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("logo.bin"), b"grind\x00\x01").unwrap();
    repository.stage_all().unwrap();
    git.run(
        &git.command([
            "-c",
            "user.name=Ada Lovelace",
            "-c",
            "user.email=ada@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "Add the mill",
        ])
        .cwd(dir.path()),
    )
    .unwrap();
    std::fs::write(dir.path().join("src/mill.rs"), "fn mill() {}\n").unwrap();

    let lower = repository.grep("grind", Some("HEAD"), 100).unwrap();
    let lines: Vec<usize> = lower.hits.iter().map(|hit| hit.line).collect();
    assert_eq!(lines, [1, 2]);
    assert_eq!(lower.hits[0].path, std::path::PathBuf::from("src/mill.rs"));
    let exact = repository.grep("Grind", Some("HEAD"), 100).unwrap();
    assert_eq!(exact.hits.len(), 1);
    assert_eq!(exact.hits[0].text, "// Grind slowly");
    assert_eq!(repository.grep("grind", None, 100).unwrap().hits.len(), 0);
    assert_eq!(repository.grep("mill", None, 100).unwrap().hits.len(), 1);
}

#[test]
fn searches_with_regular_expressions_and_whole_words() {
    let dir = tempfile::tempdir().unwrap();
    let git = git();
    let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
    std::fs::write(
        dir.path().join("notes.txt"),
        "TODO: grind\ntodo later\nmastodon\nFIXME now\ncount = 42\nxtodo todo\n",
    )
    .unwrap();
    git.run(&git.command(["add", "."]).cwd(dir.path())).unwrap();

    // Perl's syntax where Git has PCRE, else POSIX with Perl's classes.
    for perl in [true, false] {
        let lines = |query: GrepQuery| -> Vec<usize> {
            repository
                .grep_with(&query, perl, None, 100)
                .unwrap()
                .hits
                .iter()
                .map(|hit| hit.line)
                .collect()
        };
        let regex = |text: &str| GrepQuery {
            text: text.into(),
            regex: true,
            ..GrepQuery::default()
        };
        assert_eq!(lines(regex("todo|fixme")), [1, 2, 3, 4, 6], "{perl}");
        assert_eq!(lines(regex("TODO|FIXME")), [1, 4], "capitals match case");
        assert_eq!(lines(regex("[0-9]+$")), [5]);
        assert_eq!(lines(regex(r"\d+")), [5], "{perl}");
        // `\W` is no capital letter, so case is still ignored.
        assert_eq!(lines(regex(r"todo\W")), [1, 2, 6], "{perl}");
        assert_eq!(
            lines(GrepQuery {
                whole_word: true,
                ..regex("to+do")
            }),
            [1, 2, 6],
            "not mastodon, and xtodo's line for its second todo"
        );
        let error = repository
            .grep_with(&regex("(grind"), perl, None, 100)
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("This isn't a valid regular expression: "),
            "{error}"
        );
        assert!(!error.contains("-e option"), "{error}");
    }
    assert_eq!(
        repository
            .grep_for(
                &GrepQuery {
                    whole_word: true,
                    ..GrepQuery::text("todo")
                },
                None,
                100
            )
            .unwrap()
            .hits
            .len(),
        3,
        "not mastodon"
    );
    // Plain text keeps regex characters literal.
    let literal = repository
        .grep_for(&GrepQuery::text("todo|fixme"), None, 100)
        .unwrap();
    assert_eq!(literal.hits.len(), 0);
}

#[test]
fn reads_a_file_as_a_revision_has_it() {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    let root = dir.path();
    for (key, value) in [
        ("user.name", "Ada"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        run(root, &["config", key, value]);
    }
    std::fs::create_dir_all(root.join(".github/workflows")).unwrap();
    std::fs::write(root.join(".github/workflows/ci.yml"), "on: push\n").unwrap();
    run(root, &["add", "--all"]);
    run(root, &["commit", "-qm", "first"]);
    std::fs::write(
        root.join(".github/workflows/ci.yml"),
        "on: workflow_dispatch\n",
    )
    .unwrap();

    assert_eq!(
        repository
            .file_at("main", ".github/workflows/ci.yml")
            .unwrap()
            .as_deref(),
        Some("on: push\n")
    );
    assert_eq!(repository.file_at("main", "missing.yml").unwrap(), None);
    assert_eq!(
        repository.file_at("no-such-branch", "ci.yml").unwrap(),
        None
    );
    // A branch can be named like an option, and a path can have spaces.
    std::fs::write(root.join("my file.yml"), "a: 1\n").unwrap();
    run(root, &["add", "--all"]);
    run(root, &["commit", "-qm", "second"]);
    run(root, &["update-ref", "refs/heads/--batch", "HEAD"]);
    assert_eq!(
        repository
            .file_at("--batch", "my file.yml")
            .unwrap()
            .as_deref(),
        Some("a: 1\n")
    );
    assert_eq!(
        repository
            .file_at("refs/heads/--batch", "my file.yml")
            .unwrap()
            .as_deref(),
        Some("a: 1\n")
    );
}

#[test]
fn finds_tracked_files_the_ignore_rules_match() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let git = Git::locate(None).unwrap();
    let repository = Repository::init(&git, root, Some("main")).unwrap();
    let run = |args: &[&str]| {
        git.run(&git.command(args.iter().copied()).cwd(root))
            .unwrap();
    };
    std::fs::write(root.join(".env"), "TOKEN=1\n").unwrap();
    std::fs::create_dir(root.join("build")).unwrap();
    std::fs::write(root.join("build/out.o"), "o").unwrap();
    std::fs::write(root.join("main.rs"), "fn main() {}\n").unwrap();
    run(&["add", "."]);
    // Ignored after the fact, and one forced in.
    std::fs::write(root.join(".gitignore"), ".env\nbuild/\n*.log\n").unwrap();
    std::fs::write(root.join("keep.log"), "kept on purpose\n").unwrap();
    run(&["add", "-f", "keep.log"]);
    std::fs::write(root.join("other.log"), "untracked\n").unwrap();
    assert_eq!(
        repository.tracked_ignored().unwrap(),
        [".env", "build/out.o", "keep.log"]
    );
    // Names, not patterns: untracking "*.log" leaves keep.log alone. And a
    // staged change doesn't stop it.
    std::fs::write(root.join("*.log"), "odd name\n").unwrap();
    run(&["add", "-f", "--", ":(literal)*.log"]);
    std::fs::write(root.join(".env"), "TOKEN=2\n").unwrap();
    run(&["add", "-f", ".env"]);
    std::fs::write(root.join(".env"), "TOKEN=3\n").unwrap();
    repository
        .untrack(&[".env".into(), "build/out.o".into(), "*.log".into()])
        .unwrap();
    assert_eq!(repository.tracked_ignored().unwrap(), ["keep.log"]);
    assert!(root.join(".env").exists(), "keeps the file");
    // Nothing new added to the ignore rules.
    assert_eq!(
        std::fs::read_to_string(root.join(".gitignore")).unwrap(),
        ".env\nbuild/\n*.log\n"
    );
}

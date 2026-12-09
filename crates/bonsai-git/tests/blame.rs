use std::path::Path;

use bonsai_git::{BlameMoves, Git, Repository};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn commit(root: &Path, name: &str, email: &str, message: &str) {
    let g = git();
    g.run(&g.command(["add", "-A"]).cwd(root)).unwrap();
    let user = format!("user.name={name}");
    let mail = format!("user.email={email}");
    g.run(
        &g.command(["-c", &user, "-c", &mail, "commit", "-q", "-m", message])
            .cwd(root),
    )
    .unwrap();
}

#[test]
fn blames_each_line_on_the_commit_that_last_changed_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&git(), &root, Some("main")).unwrap();
    std::fs::write(root.join("notes.txt"), "one\ntwo\nthree\n").unwrap();
    commit(&root, "Ada", "ada@example.com", "Start the notes");
    std::fs::write(root.join("notes.txt"), "one\nTWO\nthree\n").unwrap();
    commit(&root, "Grace", "grace@example.com", "Shout two");
    std::fs::write(root.join("notes.txt"), "one\nTWO\nthree\nfour\n").unwrap();

    let blame = repository.blame(Path::new("notes.txt"), None).unwrap();
    let texts: Vec<&str> = blame.lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(texts, ["one", "TWO", "three", "four"]);
    let authors: Vec<&str> = (0..4)
        .map(|i| blame.commit_of(i).unwrap().author_name.as_str())
        .collect();
    assert_eq!(authors, ["Ada", "Grace", "Ada", "Not Committed Yet"]);
    assert!(blame.commit_of(3).unwrap().is_uncommitted());
    assert_eq!(blame.commit_of(1).unwrap().summary, "Shout two");
    assert_eq!(
        blame.commit_of(1).unwrap().author_email,
        "grace@example.com"
    );
    assert!(blame.starts_run(0) && blame.starts_run(1) && blame.starts_run(2));
    assert_eq!(blame.lines[2].original_line, 3);
    let (oldest, newest) = blame.time_range();
    assert!(oldest > 0 && oldest <= newest);

    // At a commit, the work tree's change is not there.
    let at_head = repository
        .blame(Path::new("notes.txt"), Some("HEAD"))
        .unwrap();
    assert_eq!(at_head.lines.len(), 3);
    assert!(at_head.commits.iter().all(|c| !c.is_uncommitted()));
    assert!(
        repository
            .blame(Path::new("missing.txt"), Some("HEAD"))
            .is_err()
    );

    // A line's commit knows where to look next: its parent, under the
    // path the file had there.
    let shout = at_head.commit_of(1).unwrap();
    assert_eq!(shout.path, Path::new("notes.txt"));
    let (before, path) = shout.previous.clone().expect("Shout two has a parent");
    assert_eq!(path, Path::new("notes.txt"));
    let earlier = repository.blame(&path, Some(before.as_str())).unwrap();
    assert_eq!(earlier.lines[1].text, "two");
    assert_eq!(earlier.commit_of(1).unwrap().summary, "Start the notes");
    assert_eq!(
        earlier.commit_of(1).unwrap().previous,
        None,
        "it added the file"
    );
}

#[test]
fn looks_past_the_commits_in_git_blame_ignore_revs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&git(), &root, Some("main")).unwrap();
    std::fs::write(root.join("app.py"), "x=1\ny=2\n").unwrap();
    commit(&root, "Ada", "ada@example.com", "Start");
    std::fs::write(root.join("app.py"), "x = 1\ny = 2\n").unwrap();
    commit(&root, "Grace", "grace@example.com", "Format everything");
    let g = git();
    let format = g
        .run(&g.command(["rev-parse", "HEAD"]).cwd(&root))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned();

    let blame = repository.blame(Path::new("app.py"), None).unwrap();
    assert_eq!(blame.ignored_revs, 0);
    assert_eq!(blame.commit_of(0).unwrap().summary, "Format everything");

    std::fs::write(
        root.join(bonsai_git::IGNORE_REVS_FILE),
        format!("# Formatting\n{format} # black\n"),
    )
    .unwrap();
    let blame = repository.blame(Path::new("app.py"), None).unwrap();
    assert_eq!(blame.ignored_revs, 1);
    assert_eq!(blame.commit_of(0).unwrap().summary, "Start");
    assert_eq!(blame.commit_of(1).unwrap().author_name, "Ada");
}

#[test]
fn counts_the_commits_an_ignore_file_lists() {
    assert_eq!(
        bonsai_git::count_ignored_revs(
            "# a comment\n\nabc1234\nnot-a-hash\n0123456789abcdef0123456789abcdef01234567 # fmt\n"
        ),
        2
    );
}

const HELPER: &str = "fn checksum_of_every_record(records: &[Record]) -> u64 {\n    records.iter().map(|record| record.checksum_value()).sum()\n}\n";

/// Longer than the helper, so a diff moves the helper past it rather
/// than it past the helper.
const TAIL: &str = "fn open() {}\nfn close() {}\nfn read() {}\nfn write() {}\nfn flush() {}\n";

#[test]
fn follows_lines_moved_within_the_file_and_from_other_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&git(), &root, Some("main")).unwrap();
    std::fs::write(
        root.join("store.rs"),
        format!("// the store\n{HELPER}{TAIL}"),
    )
    .unwrap();
    std::fs::write(root.join("checksum.rs"), "// checksums\n").unwrap();
    commit(&root, "Ada", "ada@example.com", "Add the store");

    // Grace moves the helper to the bottom of the file.
    std::fs::write(
        root.join("store.rs"),
        format!("// the store\n{TAIL}{HELPER}"),
    )
    .unwrap();
    commit(&root, "Grace", "grace@example.com", "Move the helper down");
    let plain = repository.blame(Path::new("store.rs"), None).unwrap();
    assert_eq!(plain.commit_of(6).unwrap().author_name, "Grace");
    let within = repository
        .blame_following(Path::new("store.rs"), None, BlameMoves::WithinFile)
        .unwrap();
    assert_eq!(within.lines[6].text, HELPER.lines().next().unwrap());
    assert_eq!(within.commit_of(6).unwrap().author_name, "Ada");
    assert_eq!(within.lines[6].original_line, 2, "where Ada wrote it");

    // Linus moves the helper into the checksums file.
    std::fs::write(root.join("store.rs"), format!("// the store\n{TAIL}")).unwrap();
    std::fs::write(root.join("checksum.rs"), format!("// checksums\n{HELPER}")).unwrap();
    commit(
        &root,
        "Linus",
        "linus@example.com",
        "Move checksums together",
    );
    let plain = repository.blame(Path::new("checksum.rs"), None).unwrap();
    assert_eq!(plain.commit_of(1).unwrap().author_name, "Linus");
    let across = repository
        .blame_following(Path::new("checksum.rs"), None, BlameMoves::AcrossFiles)
        .unwrap();
    let moved = across.commit_of(1).unwrap();
    assert_eq!(moved.author_name, "Ada");
    assert_eq!(moved.path, Path::new("store.rs"), "the file it came from");
    assert_eq!(moved.oid, within.commit_of(6).unwrap().oid);
    let header = across.commit_of(0).unwrap();
    assert_eq!(header.author_name, "Ada");
    assert_eq!(header.path, Path::new("checksum.rs"));
    assert_ne!(across.lines[0].commit, across.lines[1].commit);
}

#[test]
fn keeps_one_entry_per_file_a_commit_gave_lines_from() {
    let a = "1111111111111111111111111111111111111111";
    let text = format!(
        "{a} 1 1 1\nauthor Ada\nauthor-mail <ada@example.com>\nauthor-time 10\nsummary Start\nprevious 2222222222222222222222222222222222222222 old.rs\nfilename old.rs\n\tfrom old\n\
         {a} 5 2 1\nfilename other.rs\n\tfrom other\n\
         {a} 2 3 1\nprevious 2222222222222222222222222222222222222222 old.rs\nfilename old.rs\n\tfrom old again\n"
    );
    let blame = bonsai_git::parse_porcelain(&text).unwrap();
    assert_eq!(blame.commits.len(), 2);
    assert_eq!(blame.lines[0].commit, blame.lines[2].commit);
    let other = blame.commit_of(1).unwrap();
    assert_eq!(other.path, Path::new("other.rs"));
    assert_eq!(other.author_name, "Ada", "details are shared");
    assert_eq!(other.previous, None);
    assert_eq!(blame.lines[1].original_line, 5);
    assert!(blame.commit_of(0).unwrap().previous.is_some());
}

#[test]
fn starts_a_run_where_a_commits_lines_were_apart() {
    let a = "1111111111111111111111111111111111111111";
    let text = format!(
        "{a} 20 1 2\nauthor Ada\nsummary Start\nfilename f.rs\n\tx\n{a} 21 2\n\ty\n{a} 2 3 1\n\tz\n"
    );
    let blame = bonsai_git::parse_porcelain(&text).unwrap();
    assert_eq!(blame.lines.len(), 3);
    assert!(blame.starts_run(0));
    assert!(!blame.starts_run(1), "20 then 21 sat together");
    assert!(
        blame.starts_run(2),
        "line 2 came from elsewhere in the file"
    );
}

fn head(root: &Path) -> String {
    let g = git();
    g.run(&g.command(["rev-parse", "HEAD"]).cwd(root))
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned()
}

#[test]
fn skipping_a_commit_in_blame_credits_the_one_before_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&git(), &root, Some("main")).unwrap();
    std::fs::write(root.join("notes.txt"), "one\ntwo\n").unwrap();
    commit(&root, "Ada", "ada@example.com", "Start the notes");
    std::fs::write(root.join("notes.txt"), "one \ntwo \n").unwrap();
    commit(&root, "Grace", "grace@example.com", "Reformat");
    let reformat = head(&root);

    assert!(repository.skip_in_blame("HEAD").unwrap());
    let text = std::fs::read_to_string(root.join(".git-blame-ignore-revs")).unwrap();
    assert_eq!(text, format!("# Reformat\n{reformat}\n"));
    // Listing it twice changes nothing.
    assert!(!repository.skip_in_blame(&reformat[..10]).unwrap());

    let blame = repository.blame(Path::new("notes.txt"), None).unwrap();
    assert_eq!(blame.ignored_revs, 1);
    assert_eq!(blame.commit_of(0).unwrap().author_name, "Ada");
}

#[test]
fn skipping_adds_to_the_configured_file_after_what_it_lists() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&git(), &root, Some("main")).unwrap();
    std::fs::create_dir(root.join("tools")).unwrap();
    std::fs::write(
        root.join("tools/ignore"),
        "# Old\n0123456789abcdef0123456789abcdef01234567",
    )
    .unwrap();
    std::fs::write(root.join("notes.txt"), "one\n").unwrap();
    commit(&root, "Ada", "ada@example.com", "Start the notes");
    let g = git();
    g.run(
        &g.command(["config", "blame.ignoreRevsFile", "tools/ignore"])
            .cwd(&root),
    )
    .unwrap();

    assert_eq!(
        repository.ignore_revs_path().unwrap(),
        Path::new("tools/ignore")
    );
    repository.skip_in_blame("HEAD").unwrap();
    let text = std::fs::read_to_string(root.join("tools/ignore")).unwrap();
    assert_eq!(
        text,
        format!(
            "# Old\n0123456789abcdef0123456789abcdef01234567\n\n# Start the notes\n{}\n",
            head(&root)
        )
    );
    assert!(!root.join(".git-blame-ignore-revs").exists());
}

#[test]
fn refuses_to_skip_a_commit_no_remote_has() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&git(), &root, Some("main")).unwrap();
    std::fs::write(root.join("notes.txt"), "one\n").unwrap();
    commit(&root, "Ada", "ada@example.com", "Start the notes");
    let g = git();
    g.run(
        &g.command(["update-ref", "refs/remotes/origin/main", "HEAD"])
            .cwd(&root),
    )
    .unwrap();
    std::fs::write(root.join("notes.txt"), "one\ntwo\n").unwrap();
    commit(&root, "Ada", "ada@example.com", "Add two");

    let error = repository.skip_in_blame("HEAD").unwrap_err();
    assert!(
        error.to_string().starts_with("Push this commit first"),
        "{error}"
    );
    assert!(!root.join(".git-blame-ignore-revs").exists());
}

#[test]
fn explains_a_missing_configured_ignore_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&git(), &root, Some("main")).unwrap();
    std::fs::write(root.join("notes.txt"), "one\n").unwrap();
    commit(&root, "Ada", "ada@example.com", "Start the notes");
    let g = git();
    g.run(
        &g.command(["config", "blame.ignoreRevsFile", "missing-file"])
            .cwd(&root),
    )
    .unwrap();

    let error = repository.blame(Path::new("notes.txt"), None).unwrap_err();
    assert!(error.to_string().contains("names missing-file"), "{error}");
    // Skipping a commit creates it, and blame works again.
    repository.skip_in_blame("HEAD").unwrap();
    assert!(repository.blame(Path::new("notes.txt"), None).is_ok());
}

#[test]
fn skips_when_a_remote_was_added_but_never_fetched() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&git(), &root, Some("main")).unwrap();
    std::fs::write(root.join("notes.txt"), "one\r\n").unwrap();
    commit(&root, "Ada", "ada@example.com", "Start the notes");
    std::fs::write(root.join(".git-blame-ignore-revs"), "# Old\r\nabc\r\n").unwrap();
    let g = git();
    g.run(
        &g.command(["remote", "add", "origin", "https://example.com/x.git"])
            .cwd(&root),
    )
    .unwrap();

    assert!(repository.skip_in_blame("HEAD").unwrap());
    let text = std::fs::read_to_string(root.join(".git-blame-ignore-revs")).unwrap();
    assert_eq!(
        text,
        format!(
            "# Old\r\nabc\r\n\r\n# Start the notes\r\n{}\r\n",
            head(&root)
        )
    );
}

#[test]
fn finds_the_commit_that_removed_a_line() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&git(), &root, Some("main")).unwrap();
    let rev = |what: &str| {
        let g = git();
        g.run(&g.command(["rev-parse", what]).cwd(&root))
            .unwrap()
            .stdout_lossy()
            .trim()
            .to_owned()
    };
    std::fs::write(root.join("notes.txt"), "one\ntwo\nthree\n").unwrap();
    commit(&root, "Ada", "ada@example.com", "Start the notes");
    let start = rev("HEAD");
    std::fs::write(root.join("other.txt"), "x\n").unwrap();
    commit(&root, "Ada", "ada@example.com", "Unrelated");
    std::fs::write(root.join("notes.txt"), "zero\none\nthree\n").unwrap();
    commit(&root, "Grace", "grace@example.com", "Drop two");
    let dropped = rev("HEAD");
    std::fs::write(root.join("other.txt"), "y\n").unwrap();
    commit(&root, "Ada", "ada@example.com", "Later");

    let path = Path::new("notes.txt");
    match repository.line_fate(path, &start, 2).unwrap() {
        bonsai_git::LineFate::RemovedIn {
            commit, summary, ..
        } => {
            assert_eq!(commit.as_str(), dropped);
            assert_eq!(summary, "Drop two");
        }
        other @ bonsai_git::LineFate::StillThere { .. } => {
            panic!("expected a removal, got {other:?}")
        }
    }
    // "three" is still there, one line further down.
    let still = |line| bonsai_git::LineFate::StillThere {
        line,
        path: path.to_path_buf(),
    };
    assert_eq!(repository.line_fate(path, &start, 3).unwrap(), still(3));
    assert_eq!(repository.line_fate(path, &start, 1).unwrap(), still(2));
    // At the current commit, every line is still there.
    let head = rev("HEAD");
    assert_eq!(repository.line_fate(path, &head, 2).unwrap(), still(2));
}

#[test]
fn follows_a_removed_line_through_a_merge_and_a_rename() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&git(), &root, Some("main")).unwrap();
    let run = |args: &[&str]| {
        let g = git();
        g.run(
            &g.command(
                [
                    "-c",
                    "user.name=Ada",
                    "-c",
                    "user.email=ada@example.com",
                    "-c",
                    "commit.gpgsign=false",
                ]
                .iter()
                .chain(args),
            )
            .cwd(&root),
        )
        .unwrap()
        .stdout_lossy()
        .trim()
        .to_owned()
    };
    std::fs::write(root.join("a.txt"), "one\ntwo\nthree\nfour\n").unwrap();
    commit(&root, "Ada", "ada@example.com", "Start");
    let start = run(&["rev-parse", "HEAD"]);
    // Renamed on main, and the line removed on a side branch merged in.
    run(&["switch", "-q", "-c", "side"]);
    std::fs::write(root.join("a.txt"), "one\nthree\nfour\n").unwrap();
    commit(&root, "Grace", "grace@example.com", "Drop two on the side");
    let dropped = run(&["rev-parse", "HEAD"]);
    run(&["switch", "-q", "main"]);
    std::fs::write(root.join("other.txt"), "x\n").unwrap();
    commit(&root, "Ada", "ada@example.com", "Unrelated");
    run(&["merge", "-q", "--no-edit", "side"]);
    run(&["mv", "a.txt", "b.txt"]);
    run(&["commit", "-q", "-m", "Rename"]);

    let path = Path::new("a.txt");
    match repository.line_fate(path, &start, 2).unwrap() {
        bonsai_git::LineFate::RemovedIn { commit, .. } => assert_eq!(commit.as_str(), dropped),
        other @ bonsai_git::LineFate::StillThere { .. } => {
            panic!("expected a removal, got {other:?}")
        }
    }
    assert_eq!(
        repository.line_fate(path, &start, 4).unwrap(),
        bonsai_git::LineFate::StillThere {
            line: 3,
            path: "b.txt".into()
        }
    );
}

#[test]
fn ignoring_whitespace_passes_over_reindenting() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let repository = Repository::init(&git(), &root, Some("main")).unwrap();
    std::fs::write(root.join("a.rs"), "fn a() {\nrun();\n}\n").unwrap();
    commit(&root, "Ada", "ada@example.com", "Write a");
    let start = {
        let g = git();
        g.run(&g.command(["rev-parse", "HEAD"]).cwd(&root))
            .unwrap()
            .stdout_lossy()
            .trim()
            .to_owned()
    };
    std::fs::write(root.join("a.rs"), "fn a() {\n    run();\n}\n").unwrap();
    commit(&root, "Grace", "grace@example.com", "Reindent");

    let path = Path::new("a.rs");
    let author = |ignore| {
        let blame = repository
            .blame_with(path, None, BlameMoves::Off, ignore)
            .unwrap();
        blame.commit_of(1).unwrap().author_name.clone()
    };
    assert_eq!(author(false), "Grace");
    assert_eq!(author(true), "Ada");
    // Where the line went: changed by the reindent, unless spacing is
    // ignored, when it's still there.
    assert!(matches!(
        repository.line_fate_with(path, &start, 2, false).unwrap(),
        bonsai_git::LineFate::RemovedIn { .. }
    ));
    assert_eq!(
        repository.line_fate_with(path, &start, 2, true).unwrap(),
        bonsai_git::LineFate::StillThere {
            line: 2,
            path: path.to_path_buf()
        }
    );
}

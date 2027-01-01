use std::{fmt::Write as _, path::Path, time::Instant};

use bonsai_git::{
    FunctionAt, FunctionLines, Git, LineRange, LogFilter, LogScope, Repository, SignatureStatus,
};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

fn run(path: &Path, args: &[&str]) -> String {
    let mut full = vec![
        "-c",
        "user.name=Ada",
        "-c",
        "user.email=ada@example.com",
        "-c",
        "commit.gpgsign=false",
    ];
    full.extend_from_slice(args);
    git()
        .run(&git().command(full).cwd(path))
        .unwrap()
        .stdout_lossy()
}

#[test]
fn pages_cover_the_history_in_topological_order() {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    assert_eq!(repository.log(&LogScope::All, 0, 10).unwrap(), []);
    assert_eq!(repository.log(&LogScope::Head, 0, 10).unwrap(), []);

    run(dir.path(), &["commit", "--allow-empty", "-qm", "base"]);
    run(dir.path(), &["switch", "-qc", "feature"]);
    run(
        dir.path(),
        &["commit", "--allow-empty", "-qm", "feature work"],
    );
    run(dir.path(), &["switch", "-q", "main"]);
    run(dir.path(), &["commit", "--allow-empty", "-qm", "main work"]);
    run(
        dir.path(),
        &["merge", "--no-ff", "-qm", "Merge feature", "feature"],
    );

    let all = repository.log(&LogScope::All, 0, 100).unwrap();
    let summaries: Vec<&str> = all.iter().map(|c| c.summary.as_str()).collect();
    assert_eq!(summaries.len(), 4);
    assert_eq!(summaries[0], "Merge feature");
    assert_eq!(summaries[3], "base");
    assert_eq!(all[0].parents.len(), 2);
    assert_eq!(all[0].author_name, "Ada");

    let first_parent: Vec<String> = repository
        .log_filtered(
            &LogScope::Head,
            &LogFilter {
                first_parent: true,
                ..LogFilter::default()
            },
            0,
            100,
        )
        .unwrap()
        .into_iter()
        .map(|c| c.summary)
        .collect();
    assert_eq!(first_parent, ["Merge feature", "main work", "base"]);

    let first = repository.log(&LogScope::All, 0, 2).unwrap();
    let second = repository.log(&LogScope::All, 2, 2).unwrap();
    assert_eq!([first, second].concat(), all);

    let feature = repository
        .log(&LogScope::Refs(vec!["feature".into()]), 0, 100)
        .unwrap();
    assert_eq!(feature.len(), 2);
}

/// `cargo test -p bonsai-git --test suite log:: -- --ignored` times a 100k-commit walk.
#[test]
#[ignore = "benchmark: builds a 100,000-commit repository"]
fn walks_one_hundred_thousand_commits() {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    // fast-import builds the history in a second or two.
    let mut input = String::new();
    for i in 0..100_000_u64 {
        let message = format!("commit {i}");
        let _ = write!(
            input,
            "commit refs/heads/main\nmark :{}\ncommitter Ada <ada@example.com> {} +0000\ndata {}\n{message}\n",
            i + 1,
            1_600_000_000 + i,
            message.len()
        );
        if i > 0 {
            let _ = writeln!(input, "from :{i}");
        }
        input.push('\n');
    }
    git()
        .run(
            &git()
                .command(["fast-import", "--quiet"])
                .cwd(dir.path())
                .stdin(input),
        )
        .unwrap();

    let started = Instant::now();
    let page = repository.log(&LogScope::All, 0, 500).unwrap();
    let first_page = started.elapsed();
    let started = Instant::now();
    let all = repository.log(&LogScope::All, 0, 100_000).unwrap();
    let whole = started.elapsed();
    assert_eq!(page.len(), 500);
    assert_eq!(all.len(), 100_000);
    eprintln!("first page of 500: {first_page:?}; all 100,000: {whole:?}");
    assert!(first_page.as_secs() < 5);
}

#[test]
fn filters_by_message_author_and_path() {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    std::fs::create_dir(dir.path().join("docs")).unwrap();
    std::fs::write(dir.path().join("docs/guide.md"), "g").unwrap();
    run(dir.path(), &["add", "."]);
    run(dir.path(), &["commit", "-qm", "Write the guide"]);
    std::fs::write(dir.path().join("app.rs"), "a").unwrap();
    run(dir.path(), &["add", "."]);
    run(
        dir.path(),
        &[
            "-c",
            "user.name=Grace",
            "commit",
            "-qm",
            "Fix the [app] crash",
        ],
    );
    let summaries = |filter: LogFilter| -> Vec<String> {
        repository
            .log_filtered(&LogScope::All, &filter, 0, 100)
            .unwrap()
            .into_iter()
            .map(|c| c.summary)
            .collect()
    };
    // Fixed strings, so brackets are not a pattern; case is ignored.
    assert_eq!(
        summaries(LogFilter {
            message: Some("[APP]".into()),
            ..LogFilter::default()
        }),
        ["Fix the [app] crash"]
    );
    assert_eq!(
        summaries(LogFilter {
            author: Some("grace".into()),
            ..LogFilter::default()
        }),
        ["Fix the [app] crash"]
    );
    assert_eq!(
        summaries(LogFilter {
            path: Some("docs".into()),
            ..LogFilter::default()
        }),
        ["Write the guide"]
    );
    // Both must match.
    assert_eq!(
        summaries(LogFilter {
            message: Some("guide".into()),
            author: Some("grace".into()),
            ..LogFilter::default()
        }),
        Vec::<String>::new()
    );
}

#[test]
fn finds_commits_that_add_or_remove_code() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    for (contents, message) in [
        ("fn main() {}\n", "Start"),
        ("fn main() { retry(3) }\n", "Retry three times"),
        ("fn main() { retry(3) }\n// notes\n", "Add notes"),
        ("fn main() { run() }\n// notes\n", "Stop retrying"),
    ] {
        std::fs::write(root.join("main.rs"), contents).unwrap();
        run(root, &["add", "."]);
        run(root, &["commit", "-qm", message]);
    }
    let summaries: Vec<String> = repository
        .log_filtered(
            &LogScope::All,
            &LogFilter {
                code: Some("retry(3)".into()),
                ..LogFilter::default()
            },
            0,
            100,
        )
        .unwrap()
        .into_iter()
        .map(|c| c.summary)
        .collect();
    // Literal text, not a pattern; the commit that only moved lines around
    // it doesn't count.
    assert_eq!(summaries, ["Stop retrying", "Retry three times"]);
}

#[test]
fn finds_commits_whose_changed_lines_match_a_pattern() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    for (contents, message) in [
        ("retry(1)\n", "Start"),
        ("retry(3)\n", "Retry more"),
        ("retry(3)\nnotes\n", "Add notes"),
    ] {
        std::fs::write(root.join("main.rs"), contents).unwrap();
        run(root, &["add", "."]);
        run(root, &["commit", "-qm", message]);
    }
    let search = |pattern: &str| {
        repository
            .log_filtered(
                &LogScope::All,
                &LogFilter {
                    changed: Some(pattern.into()),
                    ..LogFilter::default()
                },
                0,
                100,
            )
            .map(|commits| commits.into_iter().map(|c| c.summary).collect::<Vec<_>>())
    };
    // An edit that keeps one `retry(` counts, which `code:` would miss.
    assert_eq!(search(r"retry\([0-9]\)").unwrap(), ["Retry more", "Start"]);
    assert_eq!(search("notes|nothing").unwrap(), ["Add notes"]);
    // Checked whatever HEAD is, here a merge, which -G doesn't diff.
    run(root, &["checkout", "-qb", "side", "HEAD~1"]);
    std::fs::write(root.join("side.rs"), "side\n").unwrap();
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "Side"]);
    run(root, &["checkout", "-q", "main"]);
    run(
        root,
        &["merge", "-q", "--no-ff", "-m", "Merge side", "side"],
    );
    let error = search("(").unwrap_err().to_string();
    assert!(error.starts_with("That pattern isn't a valid"), "{error}");
}

#[test]
fn follows_a_range_of_lines_back_through_renames() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    for (file, contents, message) in [
        ("a.txt", "one\ntwo\nthree\n", "Start"),
        ("a.txt", "one\nTWO\nthree\n", "Shout two"),
        ("a.txt", "zero\none\nTWO\nthree\n", "Add zero"),
        ("b.txt", "zero\none\nTWO\nthree\n", "Rename"),
        ("b.txt", "zero\none\nTWO\nTHREE\n", "Shout three"),
    ] {
        if file == "b.txt" && !root.join("b.txt").exists() {
            run(root, &["mv", "a.txt", "b.txt"]);
        }
        std::fs::write(root.join(file), contents).unwrap();
        run(root, &["add", "."]);
        run(root, &["commit", "-qm", message]);
    }
    let history = |start, end, revision: Option<&str>| -> Vec<String> {
        let filter = LogFilter {
            lines: Some(LineRange {
                path: "b.txt".into(),
                start,
                end,
                revision: revision.map(str::to_owned),
            }),
            ..LogFilter::default()
        };
        let mut reader = repository.log_reader(&LogScope::All, &filter).unwrap();
        reader
            .next_page(100)
            .unwrap()
            .into_iter()
            .map(|c| c.summary)
            .collect()
    };
    // Line 3, "TWO": unchanged by the shift down or the rename.
    assert_eq!(history(3, 3, None), ["Shout two", "Start"]);
    assert_eq!(history(3, 4, None), ["Shout three", "Shout two", "Start"]);
    assert_eq!(history(3, 3, Some("HEAD~1")), ["Shout two", "Start"]);
}

#[test]
fn narrows_by_commit_date() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    for (date, message) in [
        ("2026-01-10T12:00:00Z", "January"),
        ("2026-02-10T12:00:00Z", "February"),
        ("2026-03-10T12:00:00Z", "March"),
    ] {
        let g = git();
        g.run(
            &g.command([
                "-c",
                "user.name=Ada",
                "-c",
                "user.email=ada@example.com",
                "commit",
                "--allow-empty",
                "-qm",
                message,
            ])
            .cwd(root)
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date),
        )
        .unwrap();
    }
    let summaries = |since: Option<&str>, until: Option<&str>| -> Vec<String> {
        let filter = LogFilter {
            since: since.map(str::to_owned),
            until: until.map(str::to_owned),
            ..LogFilter::default()
        };
        repository
            .log_filtered(&LogScope::All, &filter, 0, 100)
            .unwrap()
            .into_iter()
            .map(|c| c.summary)
            .collect()
    };
    assert_eq!(summaries(Some("2026-02-01"), None), ["March", "February"]);
    assert_eq!(summaries(None, Some("2026-02-01")), ["January"]);
    assert_eq!(
        summaries(Some("2026-02-01"), Some("2026-03-01")),
        ["February"]
    );
}

#[test]
fn reads_a_commits_details() {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    run(dir.path(), &["commit", "--allow-empty", "-qm", "base"]);
    run(
        dir.path(),
        &[
            "commit",
            "--allow-empty",
            "-qm",
            "Summary line",
            "-m",
            "Body with | bars\nand lines.",
        ],
    );
    let head = repository.log(&LogScope::Head, 0, 1).unwrap().remove(0);
    let details = repository.commit_details(&head.oid).unwrap();
    assert_eq!(details.oid, head.oid);
    assert_eq!(details.parents.len(), 1);
    assert_eq!(details.author_name, "Ada");
    assert_eq!(details.committer_email, "ada@example.com");
    assert!(
        details
            .message
            .starts_with("Summary line\n\nBody with | bars")
    );
    assert_eq!(details.signature, SignatureStatus::Unsigned);
    assert_eq!(details.notes, None);
    let reference = repository.commit_reference(&head.oid).unwrap();
    assert!(
        reference.starts_with(&format!("{} (Summary line, ", &head.oid.as_str()[..7])),
        "{reference}"
    );
    assert!(reference.ends_with(')'), "{reference}");
}

#[test]
fn adds_changes_and_removes_a_note() {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    run(dir.path(), &["commit", "--allow-empty", "-qm", "base"]);
    // Notes are commits of their own, so they need an identity.
    run(dir.path(), &["config", "user.name", "Ada"]);
    run(dir.path(), &["config", "user.email", "ada@example.com"]);
    let head = repository.log(&LogScope::Head, 0, 1).unwrap().remove(0);
    let notes = || repository.commit_details(&head.oid).unwrap().notes;
    repository
        .set_note(&head.oid, "Deployed to staging.\nReverted later.")
        .unwrap();
    assert_eq!(
        notes().as_deref(),
        Some("Deployed to staging.\nReverted later.")
    );
    repository.set_note(&head.oid, "Shipped").unwrap();
    assert_eq!(notes().as_deref(), Some("Shipped"));
    repository.set_note(&head.oid, "  ").unwrap();
    assert_eq!(notes(), None);
    // Removing a note that isn't there is fine.
    repository.set_note(&head.oid, "").unwrap();
}

#[test]
fn a_reader_pages_through_the_same_history_as_log() {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    for n in 0..7 {
        std::fs::write(dir.path().join("file.txt"), n.to_string()).unwrap();
        run(dir.path(), &["add", "."]);
        run(dir.path(), &["commit", "-qm", &format!("commit {n}")]);
    }
    let all = repository.log(&LogScope::All, 0, 100).unwrap();
    let mut reader = repository
        .log_reader(&LogScope::All, &LogFilter::default())
        .unwrap();
    let mut paged = Vec::new();
    let mut sizes = Vec::new();
    while !reader.is_done() {
        let page = reader.next_page(3).unwrap();
        sizes.push(page.len());
        paged.extend(page);
    }
    assert_eq!(sizes, [3, 3, 1]);
    assert_eq!(paged, all);
    assert_eq!(reader.next_page(3).unwrap(), Vec::new());

    // Dropping a reader part way stops its `git log`.
    let mut partial = repository
        .log_reader(&LogScope::All, &LogFilter::default())
        .unwrap();
    assert_eq!(partial.next_page(2).unwrap().len(), 2);
    drop(partial);
}

#[test]
fn a_reader_of_an_unborn_branch_is_empty() {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    let mut reader = repository
        .log_reader(&LogScope::Head, &LogFilter::default())
        .unwrap();
    assert_eq!(reader.next_page(10).unwrap(), Vec::new());
    assert!(reader.is_done());
}

#[test]
fn a_file_history_follows_renames() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    std::fs::write(
        root.join("old.rs"),
        "fn main() {}\n// a long enough file to be seen as renamed\n",
    )
    .unwrap();
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "Start"]);
    run(root, &["mv", "old.rs", "new.rs"]);
    run(root, &["commit", "-qm", "Rename"]);
    std::fs::write(
        root.join("new.rs"),
        "fn main() {}\n// a long enough file to be seen as renamed\n// more\n",
    )
    .unwrap();
    run(root, &["commit", "-qam", "Edit"]);
    let summaries = |path: &str| -> Vec<String> {
        repository
            .log_filtered(
                &LogScope::All,
                &LogFilter {
                    path: Some(path.into()),
                    ..LogFilter::default()
                },
                0,
                100,
            )
            .unwrap()
            .into_iter()
            .map(|c| c.summary)
            .collect()
    };
    assert_eq!(summaries("new.rs"), ["Edit", "Rename", "Start"]);
    // A deleted file's history still reads.
    assert_eq!(summaries("old.rs"), ["Rename", "Start"]);
}

#[test]
fn shows_the_names_in_the_mailmap() {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    run(
        dir.path(),
        &[
            "-c",
            "user.name=ada",
            "-c",
            "user.email=ada@old.example",
            "commit",
            "--allow-empty",
            "-qm",
            "early",
        ],
    );
    std::fs::write(
        dir.path().join(".mailmap"),
        "Ada Lovelace <ada@example.com> ada <ada@old.example>\n",
    )
    .unwrap();
    run(dir.path(), &["add", ".mailmap"]);
    run(dir.path(), &["commit", "-qm", "Add a mailmap"]);
    let log = repository.log(&LogScope::Head, 0, 10).unwrap();
    let early = log.iter().find(|c| c.summary == "early").unwrap();
    assert_eq!(early.author_name, "Ada Lovelace");
    assert_eq!(early.author_email, "ada@example.com");
    let details = repository.commit_details(&early.oid).unwrap();
    assert_eq!(details.author_name, "Ada Lovelace");
    assert_eq!(details.committer_email, "ada@example.com");
    let filter = LogFilter {
        author: Some("Lovelace".to_owned()),
        ..LogFilter::default()
    };
    let found = repository
        .log_filtered(&LogScope::Head, &filter, 0, 10)
        .unwrap();
    let found: Vec<&str> = found.iter().map(|c| c.summary.as_str()).collect();
    assert_eq!(found, ["early"], "the old identity matches its mapped name");
}

#[test]
fn hidden_branches_and_tags_leave_the_graph_of_every_branch() {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    run(dir.path(), &["commit", "--allow-empty", "-qm", "base"]);
    run(dir.path(), &["switch", "-qc", "spike"]);
    run(
        dir.path(),
        &["commit", "--allow-empty", "-qm", "spike work"],
    );
    run(dir.path(), &["tag", "experiment"]);
    run(dir.path(), &["switch", "-qc", "wip", "main"]);
    run(dir.path(), &["commit", "--allow-empty", "-qm", "wip work"]);
    run(dir.path(), &["switch", "-q", "main"]);
    let summaries = |scope: &LogScope| -> Vec<String> {
        repository
            .log(scope, 0, 100)
            .unwrap()
            .into_iter()
            .map(|c| c.summary)
            .collect()
    };

    repository.set_hidden("refs/heads/spike", true).unwrap();
    repository.set_hidden("refs/heads/spike", true).unwrap();
    repository.set_hidden("refs/heads/wip", true).unwrap();
    let snapshot = repository.snapshot().unwrap();
    assert_eq!(snapshot.hidden, ["refs/heads/spike", "refs/heads/wip"]);
    // The tag still reaches the spike's commit.
    assert_eq!(
        summaries(&LogScope::AllExcept(snapshot.hidden.clone())),
        ["spike work", "base"]
    );
    let mut hidden = snapshot.hidden;
    hidden.push("refs/tags/experiment".into());
    assert_eq!(summaries(&LogScope::AllExcept(hidden)), ["base"]);

    repository.set_hidden("refs/heads/wip", false).unwrap();
    assert_eq!(repository.snapshot().unwrap().hidden, ["refs/heads/spike"]);
    repository.show_all_hidden().unwrap();
    repository.show_all_hidden().unwrap();
    assert_eq!(repository.snapshot().unwrap().hidden, Vec::<String>::new());
}

#[test]
fn filters_by_committer_and_leaves_out_merges() {
    let dir = tempfile::tempdir().unwrap();
    let repository = Repository::init(&git(), dir.path(), Some("main")).unwrap();
    std::fs::write(dir.path().join("a.txt"), "a").unwrap();
    run(dir.path(), &["add", "."]);
    run(dir.path(), &["commit", "-qm", "Start"]);
    run(dir.path(), &["switch", "-qc", "topic"]);
    std::fs::write(dir.path().join("b.txt"), "b").unwrap();
    run(dir.path(), &["add", "."]);
    // Written by Ada, committed by Lin, as after Lin rebased it.
    let g = git();
    g.run(
        &g.command([
            "-c",
            "user.name=Ada",
            "-c",
            "user.email=ada@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "Topic work",
        ])
        .env("GIT_COMMITTER_NAME", "Lin")
        .env("GIT_COMMITTER_EMAIL", "lin@example.com")
        .cwd(dir.path()),
    )
    .unwrap();
    run(dir.path(), &["switch", "-q", "main"]);
    std::fs::write(dir.path().join("c.txt"), "c").unwrap();
    run(dir.path(), &["add", "."]);
    run(dir.path(), &["commit", "-qm", "Main work"]);
    run(
        dir.path(),
        &[
            "merge",
            "-q",
            "--no-edit",
            "--no-ff",
            "topic",
            "-m",
            "Merge topic",
        ],
    );
    let summaries = |filter: LogFilter| -> Vec<String> {
        repository
            .log_filtered(&LogScope::All, &filter, 0, 100)
            .unwrap()
            .into_iter()
            .map(|c| c.summary)
            .collect()
    };
    assert_eq!(
        summaries(LogFilter {
            committer: Some("LIN".into()),
            ..LogFilter::default()
        }),
        ["Topic work"]
    );
    let no_merges = summaries(LogFilter {
        no_merges: true,
        ..LogFilter::default()
    });
    assert_eq!(no_merges.len(), 3, "{no_merges:?}");
    assert!(!no_merges.iter().any(|s| s == "Merge topic"));

    // Only what a ref points at, with parents joined past the rest.
    run(
        dir.path(),
        &["commit", "-q", "--allow-empty", "-m", "Polish"],
    );
    run(
        dir.path(),
        &["commit", "-q", "--allow-empty", "-m", "Release"],
    );
    run(dir.path(), &["tag", "v1"]);
    let outline = repository
        .log_filtered(
            &LogScope::All,
            &LogFilter {
                decorated_only: true,
                ..LogFilter::default()
            },
            0,
            100,
        )
        .unwrap();
    let names: Vec<&str> = outline.iter().map(|c| c.summary.as_str()).collect();
    assert_eq!(names[0], "Release", "{names:?}");
    assert!(!names.contains(&"Polish"), "{names:?}");
    assert!(names.contains(&"Topic work"), "{names:?}");
    // Actions get the real parent; the graph skips to a listed one.
    let polish = run(dir.path(), &["rev-parse", "HEAD^"]);
    assert_eq!(outline[0].parents, [bonsai_git::Oid::new(polish.trim())]);
    let drawn = outline[0].graph_parents.clone().unwrap();
    assert!(
        drawn.iter().all(|p| outline.iter().any(|c| c.oid == *p)),
        "{drawn:?}"
    );
    // The same, read a page at a time.
    let mut reader = repository
        .log_reader(
            &LogScope::All,
            &LogFilter {
                decorated_only: true,
                ..LogFilter::default()
            },
        )
        .unwrap();
    let page = reader.next_page(1).unwrap();
    assert_eq!(page[0].parents, outline[0].parents);
}

#[test]
fn finds_the_commits_that_added_or_removed_a_file_version() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    std::fs::write(root.join("config.txt"), "v1\n").unwrap();
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "Add config"]);
    std::fs::write(root.join("config.txt"), "v2\n").unwrap();
    run(root, &["commit", "-qam", "Change config"]);
    run(root, &["mv", "config.txt", "settings.txt"]);
    run(root, &["commit", "-qm", "Rename config"]);
    std::fs::write(root.join("settings.txt"), "v3\n").unwrap();
    run(root, &["commit", "-qam", "Change settings"]);
    // The work tree goes back to the second version.
    std::fs::write(root.join("settings.txt"), "v2\n").unwrap();

    let summaries = |object: String| -> Vec<String> {
        repository
            .log_filtered(
                &LogScope::All,
                &LogFilter {
                    object: Some(object),
                    ..LogFilter::default()
                },
                0,
                100,
            )
            .unwrap()
            .into_iter()
            .map(|c| c.summary)
            .collect()
    };
    let now = repository
        .file_version_id(None, Path::new("settings.txt"))
        .unwrap();
    assert_eq!(
        summaries(now),
        ["Change settings", "Rename config", "Change config"]
    );
    let first = repository
        .file_version_id(Some("main~3"), Path::new("config.txt"))
        .unwrap();
    assert_eq!(summaries(first), ["Change config", "Add config"]);
    assert!(
        repository
            .file_version_id(Some("main"), Path::new("config.txt"))
            .is_err()
    );
    assert!(
        repository
            .log_filtered(
                &LogScope::All,
                &LogFilter {
                    object: Some("--all".into()),
                    ..LogFilter::default()
                },
                0,
                10,
            )
            .is_err()
    );
}

#[cfg(unix)]
#[test]
fn names_a_symlink_and_a_deleted_file_as_git_stores_them() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    std::fs::write(root.join("target.txt"), "hello\n").unwrap();
    std::os::unix::fs::symlink("target.txt", root.join("link")).unwrap();
    std::fs::write(root.join("gone.txt"), "bye\n").unwrap();
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "Add files"]);
    std::fs::remove_file(root.join("gone.txt")).unwrap();

    let stored = |path: &str| run(root, &["rev-parse", &format!("HEAD:{path}")]);
    let id = |path: &str| repository.file_version_id(None, Path::new(path)).unwrap();
    assert_eq!(id("link"), stored("link").trim());
    assert_eq!(id("gone.txt"), stored("gone.txt").trim());
    // A changed symlink is its new target's text, not the file it points at.
    std::fs::remove_file(root.join("link")).unwrap();
    std::os::unix::fs::symlink("elsewhere.txt", root.join("link")).unwrap();
    let expected = git()
        .run(
            &git()
                .command(["hash-object", "--stdin"])
                .cwd(root)
                .stdin(b"elsewhere.txt".to_vec()),
        )
        .unwrap()
        .stdout_lossy();
    assert_eq!(id("link"), expected.trim());
    assert!(
        repository
            .file_version_id(None, Path::new("missing"))
            .is_err()
    );
}

#[test]
fn follows_one_function_by_a_line_in_it_or_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    let file = |a: &str, b: &str| {
        format!(
            "impl A {{\n    fn new() -> Self {{\n        {a}\n    }}\n}}\n\nimpl B {{\n    fn new() -> Self {{\n        {b}\n    }}\n}}\n"
        )
    };
    std::fs::write(root.join(".gitattributes"), "*.rs diff=rust\n").unwrap();
    for (a, b, message) in [
        ("A", "B", "Start"),
        ("A {}", "B", "Change A"),
        ("A {}", "B {}", "Change B"),
    ] {
        std::fs::write(root.join("lib.rs"), file(a, b)).unwrap();
        run(root, &["add", "."]);
        run(root, &["commit", "-qm", message]);
    }
    let history = |at: FunctionAt| -> Result<Vec<String>, String> {
        let filter = LogFilter {
            function: Some(FunctionLines {
                path: "lib.rs".into(),
                at,
                revision: None,
            }),
            ..LogFilter::default()
        };
        let mut reader = repository
            .log_reader(&LogScope::All, &filter)
            .map_err(|error| error.to_string())?;
        Ok(reader
            .next_page(100)
            .unwrap()
            .into_iter()
            .map(|c| c.summary)
            .collect())
    };
    // `fn new` twice, and `    }` in both: the line picks the right one.
    assert_eq!(history(FunctionAt::Line(9)).unwrap(), ["Change B", "Start"]);
    assert_eq!(
        history(FunctionAt::Line(10)).unwrap(),
        ["Change B", "Start"]
    );
    // A blank line looks back to the line with text before it.
    assert_eq!(history(FunctionAt::Line(6)).unwrap(), ["Change A", "Start"]);
    // A function's first line, twice in the file: each one its own.
    assert_eq!(history(FunctionAt::Line(2)).unwrap(), ["Change A", "Start"]);
    assert_eq!(history(FunctionAt::Line(8)).unwrap(), ["Change B", "Start"]);
    assert_eq!(history(FunctionAt::Line(3)).unwrap(), ["Change A", "Start"]);
    // By name: the first function whose first line has it.
    assert_eq!(
        history(FunctionAt::Name("fn new".into())).unwrap(),
        ["Change A", "Start"]
    );
    assert!(
        history(FunctionAt::Name("fn gone".into()))
            .unwrap_err()
            .contains("no function named fn gone")
    );
}

#[test]
fn lists_each_sides_commits_that_changed_a_conflicted_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repository = Repository::init(&git(), root, Some("main")).unwrap();
    let commit = |file: &str, text: &str, message: &str| {
        std::fs::write(root.join(file), text).unwrap();
        run(root, &["add", "."]);
        run(root, &["commit", "-qm", message]);
    };
    commit("a.txt", "one\n", "Start");
    run(root, &["switch", "-qc", "side"]);
    commit("a.txt", "side\n", "Side edits a");
    commit("b.txt", "b\n", "Side adds b");
    commit("a.txt", "side again\n", "Side edits a again");
    run(root, &["switch", "-q", "main"]);
    commit("a.txt", "main\n", "Main edits a");
    let conflict = || -> Result<Vec<(String, Option<bonsai_git::Side>)>, String> {
        let filter = LogFilter {
            conflict: Some("a.txt".into()),
            ..LogFilter::default()
        };
        let mut reader = repository
            .log_reader(&LogScope::All, &filter)
            .map_err(|error| error.to_string())?;
        Ok(reader
            .next_page(100)
            .unwrap()
            .into_iter()
            .map(|c| (c.summary, c.side))
            .collect())
    };
    assert!(
        conflict()
            .unwrap_err()
            .starts_with("Nothing is being merged")
    );
    let failing = |args: &[&str]| {
        let mut full = vec!["-c", "user.name=Ada", "-c", "user.email=ada@example.com"];
        full.extend_from_slice(args);
        let _ = git().run(&git().command(full).cwd(root));
    };
    failing(&["merge", "-q", "side"]);
    let mut sides = conflict().unwrap();
    sides.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        sides,
        [
            ("Main edits a".to_owned(), Some(bonsai_git::Side::Ours)),
            ("Side edits a".to_owned(), Some(bonsai_git::Side::Theirs)),
            (
                "Side edits a again".to_owned(),
                Some(bonsai_git::Side::Theirs)
            ),
        ]
    );
    // A cherry-pick: only the picked commit comes in.
    run(root, &["merge", "--abort"]);
    failing(&["cherry-pick", "side"]);
    let mut sides = conflict().unwrap();
    sides.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        sides,
        [
            ("Main edits a".to_owned(), Some(bonsai_git::Side::Ours)),
            (
                "Side edits a again".to_owned(),
                Some(bonsai_git::Side::Theirs)
            ),
        ]
    );
    run(root, &["cherry-pick", "--abort"]);
    // A rebase: the commit being replayed is the other side.
    run(root, &["switch", "-q", "side"]);
    failing(&["rebase", "-q", "main"]);
    let mut sides = conflict().unwrap();
    sides.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        sides,
        [
            ("Main edits a".to_owned(), Some(bonsai_git::Side::Ours)),
            ("Side edits a".to_owned(), Some(bonsai_git::Side::Theirs)),
        ]
    );
}

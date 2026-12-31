use bonsai_git::{Git, InProgress, Integration, OperationAction, RebaseAction, Repository};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    repository: Repository,
}

impl Fixture {
    /// `base`, then commits one to five, each adding its own file.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        let repository = Repository::init(&git(), &root, Some("main")).unwrap();
        let fixture = Self {
            _dir: dir,
            root,
            repository,
        };
        for (key, value) in [
            ("user.name", "Ada Lovelace"),
            ("user.email", "ada@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            fixture.run(&["config", key, value]);
        }
        fixture.commit("base", "base.txt");
        for n in ["one", "two", "three", "four", "five"] {
            fixture.commit(n, &format!("{n}.txt"));
        }
        fixture
    }

    fn run(&self, args: &[&str]) -> String {
        let g = git();
        g.run(&g.command(args.iter().copied()).cwd(&self.root))
            .unwrap()
            .stdout_lossy()
    }

    fn commit(&self, message: &str, file: &str) {
        std::fs::write(self.root.join(file), message).unwrap();
        self.run(&["add", "."]);
        self.run(&["commit", "-qm", message]);
    }

    fn subjects(&self) -> Vec<String> {
        self.run(&["log", "--format=%s", "--reverse"])
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

#[test]
fn reorders_rewords_squashes_and_drops() {
    let f = Fixture::new();
    let base = f.run(&["rev-parse", "HEAD~5"]).trim().to_owned();
    let mut steps = f.repository.rebase_steps(Some(&base)).unwrap();
    let summaries: Vec<&str> = steps.iter().map(bonsai_git::RebaseStep::summary).collect();
    assert_eq!(summaries, ["one", "two", "three", "four", "five"]);

    // five moves first; one is reworded and two folds into it; three is
    // dropped; four squashes into five with a new message.
    let five = steps.remove(4);
    steps.insert(0, five);
    steps[1].action = RebaseAction::Reword;
    steps[1].new_message = Some("First, reworded\n\nWith a body.".into());
    steps[2].action = RebaseAction::Fixup;
    steps[3].action = RebaseAction::Drop;
    steps[4].action = RebaseAction::Squash;
    // Moving four right after five makes it squash into five.
    let four = steps.remove(4);
    steps.insert(1, four);
    steps[1].new_message = Some("Five and four".into());
    std::fs::write(f.root.join("base.txt"), "uncommitted").unwrap();

    let result = f
        .repository
        .rebase_interactive(Some(&base), &steps)
        .unwrap();
    assert_eq!(result, Integration::Completed);
    assert_eq!(f.subjects(), ["base", "Five and four", "First, reworded"]);
    let body = f.run(&["log", "-1", "--format=%B"]);
    assert_eq!(body.trim_end(), "First, reworded\n\nWith a body.");
    let files = f.run(&["show", "--name-only", "--format=", "HEAD"]);
    assert_eq!(files.lines().collect::<Vec<_>>(), ["one.txt", "two.txt"]);
    assert!(!f.root.join("three.txt").exists());
    // Uncommitted changes come back.
    assert_eq!(
        std::fs::read_to_string(f.root.join("base.txt")).unwrap(),
        "uncommitted"
    );
    assert!(f.repository.in_progress().is_none());
}

#[test]
fn stops_on_conflicts_and_refuses_merges() {
    let f = Fixture::new();
    // two and three both change one.txt; swapping them conflicts.
    std::fs::write(f.root.join("one.txt"), "changed").unwrap();
    f.run(&["commit", "-qam", "six"]);
    std::fs::write(f.root.join("one.txt"), "changed again").unwrap();
    f.run(&["commit", "-qam", "seven"]);
    let base = f.run(&["rev-parse", "HEAD~2"]).trim().to_owned();
    let mut steps = f.repository.rebase_steps(Some(&base)).unwrap();
    steps.swap(0, 1);
    let result = f
        .repository
        .rebase_interactive(Some(&base), &steps)
        .unwrap();
    assert_eq!(result, Integration::Conflicts);
    assert_eq!(f.repository.in_progress(), Some(InProgress::Rebase));
    f.run(&["rebase", "--abort"]);

    f.run(&["switch", "-qc", "side", "HEAD~3"]);
    f.commit("side", "side.txt");
    f.run(&["switch", "-q", "main"]);
    f.run(&["merge", "-q", "--no-edit", "side"]);
    let base = f.run(&["rev-parse", "HEAD~4"]).trim().to_owned();
    assert!(f.repository.rebase_steps(Some(&base)).is_err());
}

#[test]
fn edits_from_the_first_commit() {
    let f = Fixture::new();
    let mut steps = f.repository.rebase_steps(None).unwrap();
    assert_eq!(steps.len(), 6);
    for step in &mut steps[1..] {
        step.action = RebaseAction::Fixup;
    }
    f.repository.rebase_interactive(None, &steps).unwrap();
    assert_eq!(f.subjects(), ["base"]);
}

#[test]
fn amends_an_earlier_commit_with_the_staged_changes() {
    let f = Fixture::new();
    let two = f.run(&["rev-parse", "HEAD~3"]).trim().to_owned();
    std::fs::write(f.root.join("two.txt"), "two, amended").unwrap();
    std::fs::write(f.root.join("five.txt"), "five, not staged").unwrap();
    f.run(&["add", "two.txt"]);

    let result = f.repository.amend_commit(&two).unwrap();

    assert_eq!(result, Integration::Completed);
    assert_eq!(
        f.subjects(),
        ["base", "one", "two", "three", "four", "five"]
    );
    assert_eq!(f.run(&["show", "HEAD~3:two.txt"]), "two, amended");
    // Unstaged work is put back as it was.
    assert_eq!(
        std::fs::read_to_string(f.root.join("five.txt")).unwrap(),
        "five, not staged"
    );
    assert_eq!(f.run(&["diff", "--cached", "--name-only"]), "");
}

#[test]
fn commits_staged_changes_as_a_fixup_that_autosquash_lines_up() {
    let f = Fixture::new();
    let two = f.run(&["rev-parse", "HEAD~3"]).trim().to_owned();
    assert!(f.repository.fixup_commit(&two).is_err());
    std::fs::write(f.root.join("two.txt"), "two, fixed").unwrap();
    f.run(&["add", "two.txt"]);

    f.repository.fixup_commit(&two).unwrap();

    assert_eq!(
        f.subjects(),
        ["base", "one", "two", "three", "four", "five", "fixup! two"]
    );
    let base = f.run(&["rev-parse", "HEAD~6"]).trim().to_owned();
    let mut steps = f.repository.rebase_steps(Some(&base)).unwrap();
    assert_eq!(bonsai_git::autosquash(&mut steps), 1);
    f.repository
        .rebase_interactive(Some(&base), &steps)
        .unwrap();
    assert_eq!(
        f.subjects(),
        ["base", "one", "two", "three", "four", "five"]
    );
    assert_eq!(f.run(&["show", "HEAD~3:two.txt"]), "two, fixed");
}

#[test]
fn rewords_later_with_an_amend_commit_that_edit_commits_folds_in() {
    let f = Fixture::new();
    let two = f.run(&["rev-parse", "HEAD~3"]).trim().to_owned();
    assert!(f.repository.reword_later(&two, "  \n").is_err());
    f.run(&["branch", "-q", "elsewhere", "HEAD~1"]);
    f.run(&["checkout", "-q", "elsewhere"]);
    f.run(&["commit", "-q", "--allow-empty", "-m", "off the branch"]);
    let off = f.run(&["rev-parse", "HEAD"]).trim().to_owned();
    f.run(&["checkout", "-q", "-"]);
    assert!(
        f.repository.reword_later(&off, "New").is_err(),
        "not on the current branch"
    );
    // Something staged stays out of the commit, and staged.
    std::fs::write(f.root.join("five.txt"), "five, staged").unwrap();
    f.run(&["add", "five.txt"]);

    f.repository
        .reword_later(&two, "Two, said better\n\nWith a body.")
        .unwrap();

    assert_eq!(
        f.run(&["diff", "--cached", "--name-only"]).trim(),
        "five.txt"
    );
    assert_eq!(f.run(&["diff", "HEAD~1", "HEAD", "--stat"]), "");
    assert_eq!(
        f.run(&["log", "-1", "--format=%B"]).trim(),
        "amend! two\n\nTwo, said better\n\nWith a body."
    );
    f.run(&["reset", "-q"]);
    f.run(&["checkout", "-q", "--", "five.txt"]);
    let base = f.run(&["rev-parse", "HEAD~6"]).trim().to_owned();
    let mut steps = f.repository.rebase_steps(Some(&base)).unwrap();
    assert_eq!(bonsai_git::autosquash(&mut steps), 1);
    f.repository
        .rebase_interactive(Some(&base), &steps)
        .unwrap();
    assert_eq!(
        f.subjects(),
        ["base", "one", "Two, said better", "three", "four", "five"]
    );
    assert_eq!(
        f.run(&["log", "-1", "--format=%B", "HEAD~3"]).trim(),
        "Two, said better\n\nWith a body."
    );
}

#[test]
fn folds_in_an_amend_commit_made_by_git_with_its_changes_and_message() {
    let f = Fixture::new();
    std::fs::write(f.root.join("two.txt"), "two, fixed").unwrap();
    f.run(&["add", "two.txt"]);
    f.run(&["commit", "-q", "-m", "amend! two", "-m", "Two, fixed"]);
    let base = f.run(&["rev-parse", "HEAD~6"]).trim().to_owned();
    let mut steps = f.repository.rebase_steps(Some(&base)).unwrap();
    bonsai_git::autosquash(&mut steps);
    f.repository
        .rebase_interactive(Some(&base), &steps)
        .unwrap();
    assert_eq!(
        f.subjects(),
        ["base", "one", "Two, fixed", "three", "four", "five"]
    );
    assert_eq!(f.run(&["show", "HEAD~3:two.txt"]), "two, fixed");
}

#[test]
fn amends_the_last_commit_and_the_first() {
    let f = Fixture::new();
    std::fs::write(f.root.join("five.txt"), "five, amended").unwrap();
    f.run(&["add", "."]);
    f.repository.amend_commit("HEAD").unwrap();
    assert_eq!(f.run(&["show", "HEAD:five.txt"]), "five, amended");
    assert_eq!(f.subjects().len(), 6);

    let root = f
        .run(&["rev-list", "--max-parents=0", "HEAD"])
        .trim()
        .to_owned();
    std::fs::write(f.root.join("base.txt"), "base, amended").unwrap();
    f.run(&["add", "."]);
    f.repository.amend_commit(&root).unwrap();
    assert_eq!(f.run(&["show", "HEAD~5:base.txt"]), "base, amended");
    assert_eq!(
        f.subjects(),
        ["base", "one", "two", "three", "four", "five"]
    );
}

#[test]
fn refuses_to_amend_with_nothing_staged() {
    let f = Fixture::new();
    let error = f.repository.amend_commit("HEAD~2").unwrap_err();
    assert!(error.to_string().contains("Nothing is staged"), "{error}");
    assert_eq!(f.subjects().len(), 6);
}

#[test]
fn splits_a_commit_into_parts_and_continues() {
    let f = Fixture::new();
    let two = f.run(&["rev-parse", "HEAD~3"]).trim().to_owned();
    let root_commit = f
        .run(&["rev-list", "--max-parents=0", "HEAD"])
        .trim()
        .to_owned();
    assert!(f.repository.split_commit(&root_commit).is_err());

    assert_eq!(
        f.repository.split_commit(&two).unwrap(),
        Integration::Completed
    );
    assert_eq!(f.repository.in_progress(), Some(InProgress::Rebase));
    assert!(f.repository.rebase_stopped_to_edit());
    assert_eq!(f.run(&["log", "-1", "--format=%s"]).trim(), "one");
    // The commit's changes wait in the work tree.
    assert_eq!(f.run(&["status", "--porcelain"]), "?? two.txt\n");

    f.run(&["add", "two.txt"]);
    f.run(&["commit", "-qm", "two, part one"]);
    assert_eq!(
        f.repository
            .resolve_operation(OperationAction::Continue)
            .unwrap(),
        Integration::Completed
    );
    assert_eq!(f.repository.in_progress(), None);
    assert_eq!(
        f.subjects(),
        ["base", "one", "two, part one", "three", "four", "five"]
    );
}

#[test]
fn changes_a_commits_author_and_keeps_the_rest() {
    let f = Fixture::new();
    let base = f.run(&["rev-parse", "HEAD~3"]).trim().to_owned();
    let mut steps = f.repository.rebase_steps(Some(&base)).unwrap();
    assert_eq!(steps[0].author, "Ada Lovelace <ada@example.com>");
    // three gets a new author and keeps its message, even with four folded
    // into it.
    steps[0].action = RebaseAction::Reword;
    steps[0].new_author = Some("Grace Hopper <grace@example.com>".into());
    steps[1].action = RebaseAction::Fixup;

    let result = f
        .repository
        .rebase_interactive(Some(&base), &steps)
        .unwrap();

    assert_eq!(result, Integration::Completed);
    let authors = f.run(&["log", "--format=%s|%an <%ae>|%cn", "-3"]);
    assert_eq!(
        authors.lines().collect::<Vec<_>>(),
        [
            "five|Ada Lovelace <ada@example.com>|Ada Lovelace",
            "three|Grace Hopper <grace@example.com>|Ada Lovelace",
            "two|Ada Lovelace <ada@example.com>|Ada Lovelace",
        ]
    );
}

#[test]
fn a_skipped_commit_leaves_the_one_before_it_alone() {
    let f = Fixture::new();
    std::fs::write(f.root.join("one.txt"), "changed").unwrap();
    f.run(&["commit", "-qam", "six"]);
    std::fs::write(f.root.join("one.txt"), "changed again").unwrap();
    f.run(&["commit", "-qam", "seven"]);
    let base = f.run(&["rev-parse", "HEAD~2"]).trim().to_owned();
    let mut steps = f.repository.rebase_steps(Some(&base)).unwrap();
    // seven goes first, conflicts, and is skipped; its author and message
    // must not land on five.
    steps.swap(0, 1);
    steps[0].action = RebaseAction::Reword;
    steps[0].new_author = Some("Grace Hopper <grace@example.com>".into());
    steps[0].new_message = Some("seven, reworded".into());
    let result = f
        .repository
        .rebase_interactive(Some(&base), &steps)
        .unwrap();
    assert_eq!(result, Integration::Conflicts);
    f.run(&["rebase", "--skip"]);

    assert_eq!(f.repository.in_progress(), None);
    let log = f.run(&["log", "--format=%s|%an", "-2"]);
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        ["six|Ada Lovelace", "five|Ada Lovelace"]
    );
}

#[test]
fn tests_each_commit_and_stops_where_the_command_fails() {
    let f = Fixture::new();
    let head = f.run(&["rev-parse", "HEAD"]);
    let base = f.run(&["rev-parse", "HEAD~3"]).trim().to_owned();
    let steps = f.repository.rebase_steps(Some(&base)).unwrap();

    let result = f
        .repository
        .rebase_interactive_running(Some(&base), &steps, Some("test -f three.txt"))
        .unwrap();
    assert_eq!(result, Integration::Completed);
    assert_eq!(f.run(&["rev-parse", "HEAD"]), head, "nothing was rewritten");

    let error = f
        .repository
        .rebase_interactive_running(Some(&base), &steps, Some("test ! -f four.txt"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("four"), "{error}");
    assert!(error.contains("failed on"), "{error}");
    assert_eq!(f.repository.in_progress(), Some(InProgress::Rebase));
    assert!(f.repository.rebase_stopped_on_command());
    f.run(&["rebase", "--abort"]);
    assert_eq!(f.run(&["rev-parse", "HEAD"]), head);

    // The command's own output comes along, and Git's variables don't leak.
    let error = f
        .repository
        .rebase_interactive_running(
            Some(&base),
            &steps,
            Some("echo dir=${GIT_DIR:-none}; echo boom >&2; false"),
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("boom"), "{error}");
    assert!(error.contains("dir=none"), "{error}");
    f.run(&["rebase", "--abort"]);

    // A command that changes files stops with its own explanation.
    let error = f
        .repository
        .rebase_interactive_running(Some(&base), &steps, Some("echo x >> one.txt"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("changed files"), "{error}");
    f.run(&["reset", "--hard"]);
    f.run(&["rebase", "--abort"]);
    assert_eq!(f.run(&["rev-parse", "HEAD"]), head);
}

#[test]
fn changes_a_commits_date_after_folding_and_rewording() {
    let f = Fixture::new();
    let base = f.run(&["rev-parse", "HEAD~3"]).trim().to_owned();
    let mut steps = f.repository.rebase_steps(Some(&base)).unwrap();
    assert!(
        bonsai_git::is_commit_date(&steps[0].date),
        "{}",
        steps[0].date
    );
    // three gets a new message and date, with four folded into it: the
    // date is set last, so the fold and the message don't stamp it anew.
    steps[0].action = RebaseAction::Reword;
    steps[0].new_message = Some("three, earlier".into());
    steps[0].new_date = Some("2024-02-29 09:15 +0530".into());
    steps[1].action = RebaseAction::Fixup;
    // A date on a folded commit means nothing and is left alone.
    steps[1].new_date = Some("not a date".into());

    let result = f
        .repository
        .rebase_interactive(Some(&base), &steps)
        .unwrap();

    assert_eq!(result, Integration::Completed);
    let dates = f.run(&["log", "--format=%s|%ai|%ci", "-2"]);
    let lines: Vec<_> = dates.lines().collect();
    assert_eq!(
        lines[1],
        "three, earlier|2024-02-29 09:15:00 +0530|2024-02-29 09:15:00 +0530"
    );
    assert!(!lines[0].contains("2024-02-29"), "five keeps its own date");
    assert_eq!(
        f.run(&["show", "-s", "--format=%an", "HEAD~1"]),
        "Ada Lovelace\n"
    );
}

#[test]
fn refuses_a_date_git_could_read_differently() {
    let f = Fixture::new();
    let base = f.run(&["rev-parse", "HEAD~1"]).trim().to_owned();
    let mut steps = f.repository.rebase_steps(Some(&base)).unwrap();
    steps[0].action = RebaseAction::Reword;
    steps[0].new_date = Some("12/09/2026".into());
    let error = f
        .repository
        .rebase_interactive(Some(&base), &steps)
        .unwrap_err();
    assert!(error.to_string().contains("isn't a date"), "{error}");
}

#[test]
fn reads_dates_and_the_current_identity() {
    use bonsai_git::is_commit_date;
    for good in [
        "2026-12-09 14:30",
        "2026-12-09 14:30:05",
        "2026-12-09 14:30 +0100",
        "2026-12-09T14:30:05-05:00",
        "2026-12-09 14:30:05 Z",
        " 2026-12-09 14:30:05 +0100 ",
        "2024-02-29 00:00",
        "2099-12-31 23:59 +0100",
    ] {
        assert!(is_commit_date(good), "{good}");
    }
    for bad in [
        "",
        "yesterday",
        "12/09/2026 14:30",
        "2026-13-09 14:30",
        "2026-12-00 14:30",
        "2026-12-09",
        "2026-12-09 24:00",
        "2026-12-09 14:30 +01",
        "2026-12-09 14:30 CET",
        "1969-12-31 23:59",
        "1970-01-01 00:00 +0100",
        "2100-01-01 00:00",
        "2026-02-30 14:30",
        "2026-04-31 14:30",
        "2025-02-29 14:30",
        "2026-12-09 14:30 +01:0:0",
        "2026-12-09 14:30 +0:100",
        "2026-12-09 14:30 +:0100",
        "2026-12-09 14:30\nexec rm -rf /",
    ] {
        assert!(!is_commit_date(bad), "{bad}");
    }
    let f = Fixture::new();
    assert_eq!(
        f.repository.author_identity().unwrap(),
        "Ada Lovelace <ada@example.com>"
    );
}

#[test]
fn removes_lines_from_an_earlier_commit_leaving_the_files_alone() {
    let f = Fixture::new();
    let lines = |changed: &[usize]| -> String {
        (1..=12)
            .map(|n| {
                if changed.contains(&n) {
                    format!("L{n}\n")
                } else {
                    format!("l{n}\n")
                }
            })
            .collect()
    };
    f.run(&["reset", "-q", "--hard", "HEAD~4"]);
    std::fs::write(f.root.join("long.txt"), lines(&[])).unwrap();
    f.run(&["add", "."]);
    f.run(&["commit", "-q", "--amend", "--no-edit"]);
    let one = f.run(&["rev-parse", "HEAD"]).trim().to_owned();
    std::fs::write(f.root.join("long.txt"), lines(&[2, 11])).unwrap();
    std::fs::write(f.root.join("base.txt"), "base, changed in two").unwrap();
    std::fs::write(f.root.join("two.txt"), "two").unwrap();
    f.run(&["add", "."]);
    f.run(&["commit", "-qm", "two"]);
    let two = f.run(&["rev-parse", "HEAD"]).trim().to_owned();
    f.commit("three", "three.txt");
    std::fs::write(f.root.join("three.txt"), "three, not committed").unwrap();
    // Only the base.txt change and line 2 come out.
    let whole = f.run(&["diff", &one, &two, "--", "base.txt"]);
    let long = f.run(&["diff", &one, &two, "--", "long.txt"]);
    let second = long.find("\n@@ -8").expect("two hunks") + 1;
    let patch = format!("{whole}{}", &long[..second]);

    let result = f.repository.remove_from_commit(&two, &patch).unwrap();

    assert_eq!(result, Integration::Completed);
    assert_eq!(f.subjects(), ["base", "one", "two", "three"]);
    assert_eq!(f.run(&["show", "HEAD~1:base.txt"]), "base");
    assert_eq!(f.run(&["show", "HEAD~1:long.txt"]), lines(&[11]));
    assert_eq!(f.run(&["show", "HEAD~1:two.txt"]), "two");
    // The files aren't touched: the lines wait there, staged.
    assert_eq!(
        std::fs::read_to_string(f.root.join("base.txt")).unwrap(),
        "base, changed in two"
    );
    assert_eq!(
        std::fs::read_to_string(f.root.join("long.txt")).unwrap(),
        lines(&[2, 11])
    );
    assert_eq!(
        std::fs::read_to_string(f.root.join("three.txt")).unwrap(),
        "three, not committed"
    );
    assert_eq!(
        f.run(&["diff", "--cached", "--name-only"]),
        "base.txt\nlong.txt\n"
    );
    assert!(
        f.run(&["reflog", "-1", "--format=%gs"])
            .starts_with("amend earlier commit"),
        "undoes like an amend"
    );
    assert_eq!(
        f.run(&["worktree", "list", "--porcelain"])
            .matches("worktree ")
            .count(),
        1
    );
}

#[test]
fn refuses_to_remove_from_the_first_commit_or_lines_it_lacks() {
    let f = Fixture::new();
    let base = f
        .run(&["rev-list", "--max-parents=0", "HEAD"])
        .trim()
        .to_owned();
    let patch = f.run(&["show", "--format=", &base]);
    assert!(f.repository.remove_from_commit(&base, &patch).is_err());
    let two = f.run(&["rev-parse", "HEAD~3"]).trim().to_owned();
    let other = f.run(&["show", "--format=", "HEAD"]);
    assert!(f.repository.remove_from_commit(&two, &other).is_err());
    assert_eq!(
        f.subjects(),
        ["base", "one", "two", "three", "four", "five"]
    );
}

#[test]
fn puts_removed_lines_back_beside_uncommitted_edits_to_the_same_lines() {
    let f = Fixture::new();
    std::fs::write(f.root.join("five.txt"), "a\n}\nend\n").unwrap();
    f.run(&["commit", "-qam", "shape five"]);
    std::fs::write(f.root.join("five.txt"), "a\n}\nend\nadded\n").unwrap();
    f.run(&["commit", "-qam", "add a line"]);
    let added = f.run(&["rev-parse", "HEAD"]).trim().to_owned();
    // An uncommitted line right next to the one coming out.
    std::fs::write(f.root.join("five.txt"), "a\n}\ndebug\nend\nadded\n").unwrap();
    let patch = f.run(&["show", "--format=", &added]);

    let result = f.repository.remove_from_commit(&added, &patch).unwrap();

    assert_eq!(result, Integration::Completed);
    assert_eq!(f.run(&["show", "HEAD:five.txt"]), "a\n}\nend\n");
    assert_eq!(
        std::fs::read_to_string(f.root.join("five.txt")).unwrap(),
        "a\n}\ndebug\nend\nadded\n"
    );
}

#[test]
fn removing_everything_drops_the_commit_and_leaves_its_file_untracked() {
    let f = Fixture::new();
    let five = f.run(&["rev-parse", "HEAD"]).trim().to_owned();
    let patch = f.run(&["show", "--format=", &five]);

    let result = f.repository.remove_from_commit(&five, &patch).unwrap();

    assert_eq!(result, Integration::Completed);
    assert_eq!(f.subjects(), ["base", "one", "two", "three", "four"]);
    assert_eq!(
        std::fs::read_to_string(f.root.join("five.txt")).unwrap(),
        "five"
    );
    assert_eq!(f.run(&["status", "--short"]), "A  five.txt\n");
}

#[test]
fn refuses_lines_later_commits_build_on_and_changes_nothing() {
    let f = Fixture::new();
    std::fs::write(f.root.join("five.txt"), "a\nb\n").unwrap();
    f.run(&["commit", "-qam", "b"]);
    let b = f.run(&["rev-parse", "HEAD"]).trim().to_owned();
    std::fs::write(f.root.join("five.txt"), "a\nB\n").unwrap();
    f.run(&["commit", "-qam", "B"]);
    let head = f.run(&["rev-parse", "HEAD"]);
    let patch = f.run(&["show", "--format=", &b]);

    let error = f.repository.remove_from_commit(&b, &patch).unwrap_err();

    assert!(error.to_string().contains("build on"), "{error}");
    assert_eq!(f.run(&["rev-parse", "HEAD"]), head);
    assert_eq!(f.run(&["status", "--short"]), "");
}

#[test]
fn keeps_a_rename_when_removing_lines_of_the_renamed_file() {
    let f = Fixture::new();
    std::fs::write(f.root.join("five.txt"), "1\n2\n3\n4\n5\n6\n7\n8\n").unwrap();
    f.run(&["commit", "-qam", "longer"]);
    f.run(&["mv", "five.txt", "renamed.txt"]);
    std::fs::write(
        f.root.join("renamed.txt"),
        "1\n2\n3\n4\n5\n6\n7\n8\nextra\n",
    )
    .unwrap();
    f.run(&["add", "."]);
    f.run(&["commit", "-qm", "rename"]);
    let rename = f.run(&["rev-parse", "HEAD"]).trim().to_owned();
    let patch = f.run(&["show", "-M", "--format=", &rename]);
    assert!(patch.contains("rename from"), "{patch}");

    f.repository.remove_from_commit(&rename, &patch).unwrap();

    assert_eq!(
        f.run(&["show", "-M", "--name-status", "--format=", "HEAD"])
            .split_whitespace()
            .next(),
        Some("R100")
    );
}

#[test]
fn removing_lines_runs_no_hooks_and_leaves_no_worktree_behind() {
    use std::os::unix::fs::PermissionsExt as _;
    let f = Fixture::new();
    let hook = f.root.join(".git/hooks/post-checkout");
    std::fs::write(&hook, "#!/bin/sh\ntouch \"$0.ran\"\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let four = f.run(&["rev-parse", "HEAD~1"]).trim().to_owned();
    let patch = f.run(&["show", "--format=", &four]);

    f.repository.remove_from_commit(&four, &patch).unwrap();

    assert_eq!(f.subjects(), ["base", "one", "two", "three", "five"]);
    assert!(!f.root.join(".git/hooks/post-checkout.ran").exists());
    assert_eq!(
        f.run(&["worktree", "list", "--porcelain"])
            .matches("worktree ")
            .count(),
        1
    );
}

#[test]
fn rearranges_the_rest_of_a_paused_rebase() {
    let f = Fixture::new();
    let two = f.run(&["rev-parse", "HEAD~3"]).trim().to_owned();
    assert!(f.repository.rebase_plan().is_err(), "nothing paused");
    f.repository.split_commit(&two).unwrap();

    let plan = f.repository.rebase_plan().unwrap();
    let subjects: Vec<&str> = plan
        .steps
        .iter()
        .map(bonsai_git::RebaseStep::summary)
        .collect();
    assert_eq!(subjects, ["three", "four", "five"]);
    let mut steps = plan.steps.clone();
    steps.swap(0, 2); // five, four, three
    steps[1].action = RebaseAction::Drop;
    f.repository.set_rebase_plan(&plan, &steps).unwrap();
    // A plan read before the change is stale now.
    let stale = plan.clone();
    let mut fold = f.repository.rebase_plan().unwrap().steps;
    fold[2].action = RebaseAction::Fixup;
    f.repository
        .set_rebase_plan(&f.repository.rebase_plan().unwrap(), &fold)
        .unwrap();
    assert!(f.repository.set_rebase_plan(&stale, &steps).is_err());

    f.run(&["add", "two.txt"]);
    f.run(&["commit", "-qm", "two"]);
    f.repository
        .resolve_operation(OperationAction::Continue)
        .unwrap();
    assert_eq!(f.repository.in_progress(), None);
    assert_eq!(f.subjects(), ["base", "one", "two", "five"]);
    assert_eq!(f.run(&["show", "HEAD:three.txt"]), "three");
    assert_eq!(f.run(&["ls-files", "four.txt"]), "");
}

#[test]
fn stacked_branches_move_along_with_update_refs() {
    if git().version() < bonsai_git::UPDATE_REFS_SINCE {
        eprintln!("Git is older than 2.38; skipping");
        return;
    }
    let f = Fixture::new();
    f.run(&["config", "rebase.updateRefs", "true"]);
    // part-1 ends at two, part-2 at three (which gets dropped), and a
    // branch checked out in another worktree stays where it is.
    f.run(&["branch", "part-1", "HEAD~3"]);
    f.run(&["branch", "part-2", "HEAD~2"]);
    f.run(&["branch", "elsewhere", "HEAD~3"]);
    let other = f.root.with_file_name("other");
    f.run(&[
        "worktree",
        "add",
        "-q",
        other.to_str().unwrap(),
        "elsewhere",
    ]);
    let elsewhere = f.run(&["rev-parse", "elsewhere"]);
    let base = f.run(&["rev-parse", "HEAD~5"]).trim().to_owned();
    let mut steps = f.repository.rebase_steps(Some(&base)).unwrap();
    steps[0].action = RebaseAction::Reword;
    steps[0].new_message = Some("One, reworded".into());
    steps[2].action = RebaseAction::Drop;

    let result = f
        .repository
        .rebase_interactive(Some(&base), &steps)
        .unwrap();

    assert_eq!(result, Integration::Completed);
    let subject = |rev: &str| f.run(&["log", "-1", "--format=%s", rev]).trim().to_owned();
    assert_eq!(subject("part-1"), "two");
    assert_eq!(subject("part-2"), "two");
    assert_eq!(
        f.run(&["rev-parse", "part-1~1"]),
        f.run(&["rev-parse", "main~3"])
    );
    assert_eq!(subject("part-1~1"), "One, reworded");
    assert_eq!(f.run(&["rev-parse", "elsewhere"]), elsewhere);
}

#[test]
fn edits_commits_across_a_merge_and_keeps_it() {
    let f = Fixture::new();
    let base = f.run(&["rev-parse", "HEAD~3"]).trim().to_owned();
    f.run(&["switch", "-qc", "side", "HEAD~1"]);
    f.commit("side work", "side.txt");
    f.run(&["switch", "-q", "main"]);
    f.run(&["merge", "-q", "--no-ff", "side", "-m", "Merge side"]);
    f.commit("six", "six.txt");

    // The plain list refuses; the one across merges leaves the merge out.
    assert!(f.repository.rebase_steps(Some(&base)).is_err());
    let (mut steps, merges) = f
        .repository
        .rebase_steps_across_merges(Some(&base))
        .unwrap();
    assert_eq!(merges, 1);
    let names: Vec<&str> = steps.iter().map(bonsai_git::RebaseStep::summary).collect();
    assert_eq!(names, ["three", "four", "five", "side work", "six"]);

    // Moving or folding is refused, and nothing changes.
    let head = f.run(&["rev-parse", "HEAD"]);
    let mut moved = steps.clone();
    moved.swap(0, 1);
    assert!(
        f.repository
            .rebase_interactive(Some(&base), &moved)
            .is_err()
    );
    let mut folded = steps.clone();
    folded[1].action = RebaseAction::Fixup;
    assert!(
        f.repository
            .rebase_interactive(Some(&base), &folded)
            .is_err()
    );
    assert_eq!(f.run(&["rev-parse", "HEAD"]), head);

    // Reword before the merge, re-author the merged commit, drop one after
    // it, and test each commit on the way.
    steps[0].action = RebaseAction::Reword;
    steps[0].new_message = Some("three, reworded".to_owned());
    steps[3].action = RebaseAction::Reword;
    steps[3].new_author = Some("Grace Hopper <grace@example.com>".to_owned());
    steps[4].action = RebaseAction::Drop;
    let result = f
        .repository
        .rebase_interactive_running(Some(&base), &steps, Some("test -f base.txt"))
        .unwrap();
    assert_eq!(result, Integration::Completed);
    let graph = f.run(&["log", "--format=%s|%an|%p", "--topo-order"]);
    let lines: Vec<&str> = graph.lines().collect();
    assert!(lines[0].starts_with("Merge side|"), "{graph}");
    assert_eq!(lines[0].split('|').nth(2).unwrap().split(' ').count(), 2);
    assert!(graph.contains("side work|Grace Hopper|"), "{graph}");
    assert!(graph.contains("three, reworded|Ada Lovelace|"), "{graph}");
    assert!(!graph.contains("six|"), "{graph}");
    assert!(f.root.join("five.txt").exists());
}

#[test]
fn keeps_a_merge_resolved_by_hand_out_of_reach() {
    let f = Fixture::new();
    let base = f.run(&["rev-parse", "HEAD~2"]).trim().to_owned();
    f.run(&["config", "rebase.autoSquash", "true"]);
    f.run(&["switch", "-qc", "side", "HEAD~1"]);
    f.commit("side says hi", "five.txt");
    f.run(&["switch", "-q", "main"]);
    // Both changed five.txt: resolved by hand.
    let _ = git().run_unchecked(
        &git()
            .command(["merge", "-q", "side", "-m", "Merge side"])
            .cwd(&f.root),
    );
    std::fs::write(f.root.join("five.txt"), "both").unwrap();
    f.run(&["add", "."]);
    f.run(&["commit", "-qm", "Merge side"]);
    f.commit("fixup! six", "six.txt");

    let (mut steps, _) = f
        .repository
        .rebase_steps_across_merges(Some(&base))
        .unwrap();
    let names: Vec<&str> = steps.iter().map(bonsai_git::RebaseStep::summary).collect();
    assert_eq!(names, ["four", "five", "side says hi", "fixup! six"]);
    // Rewording a commit the merge brings in would lose the resolution.
    steps[1].action = RebaseAction::Reword;
    steps[1].new_message = Some("five again".to_owned());
    let error = f
        .repository
        .rebase_interactive(Some(&base), &steps)
        .unwrap_err();
    assert!(error.to_string().contains("by hand"), "{error}");
    // After the merge is fine, and autoSquash in the config doesn't fold
    // the fixup! commit; the test command runs after the merge too.
    steps[1].action = RebaseAction::Pick;
    steps[1].new_message = None;
    steps[3].action = RebaseAction::Reword;
    steps[3].new_message = Some("six".to_owned());
    let result = f
        .repository
        .rebase_interactive_running(Some(&base), &steps, Some("echo x >> ../ran"))
        .unwrap();
    assert_eq!(result, Integration::Completed);
    let subjects = f.run(&["log", "--format=%s", "-2"]);
    assert_eq!(subjects, "six\nMerge side\n");
    let ran = std::fs::read_to_string(f.root.join("../ran")).unwrap();
    assert_eq!(ran.lines().count(), 5, "four picks and one merge");
    assert_eq!(
        std::fs::read_to_string(f.root.join("five.txt")).unwrap(),
        "both"
    );
}

#[test]
fn squashing_keeps_message_lines_that_start_with_a_hash() {
    let fixture = Fixture::new();
    std::fs::write(fixture.root.join("login.txt"), "login").unwrap();
    fixture.run(&["add", "."]);
    fixture.run(&[
        "commit",
        "-q",
        "--cleanup=whitespace",
        "-m",
        "#123 Fix login",
        "-m",
        "Why it broke:\n# Background\nThe session cookie expired early.",
    ]);
    fixture.commit("six", "six.txt");
    let before = fixture.run(&["log", "-1", "--format=%B", "HEAD~1"]);
    assert!(before.starts_with("#123 Fix login"), "{before}");

    let mut steps = fixture.repository.rebase_steps(Some("HEAD~2")).unwrap();
    assert_eq!(steps.len(), 2);
    steps[1].action = RebaseAction::Squash;
    // No new message typed: Squash keeps both messages.
    let result = fixture
        .repository
        .rebase_interactive(Some("HEAD~2"), &steps);
    assert!(
        matches!(result, Ok(Integration::Completed)),
        "the squash didn't complete: {result:?}; in progress: {:?}",
        fixture.repository.in_progress()
    );
    let after = fixture.run(&["log", "-1", "--format=%B"]);
    assert!(
        after.contains("#123 Fix login") && after.contains("# Background"),
        "the squashed commit lost its lines that start with #:\n{after}"
    );
    // Both messages whole, and none of Git's own comment lines.
    assert_eq!(
        after.trim_end(),
        "#123 Fix login\n\nWhy it broke:\n# Background\nThe session cookie expired early.\n\nsix"
    );
}

#[test]
fn continuing_after_a_conflict_keeps_message_lines_that_start_with_a_hash() {
    let f = Fixture::new();
    // The branch's own commit, with an issue number first and a heading
    // in its body, as Bonsai's composer commits it.
    f.run(&["switch", "-qc", "topic"]);
    std::fs::write(f.root.join("one.txt"), "topic's line").unwrap();
    f.run(&["add", "."]);
    let message = "#123 Fix login\n\nWhy it broke:\n# Background\nThe cookie expired early.";
    f.repository.commit(message, false).unwrap();
    assert_eq!(f.run(&["log", "-1", "--format=%B"]).trim_end(), message);
    // main changes the same line, so rebasing topic onto it conflicts.
    f.run(&["switch", "-q", "main"]);
    std::fs::write(f.root.join("one.txt"), "main's line").unwrap();
    f.run(&["commit", "-qam", "six"]);
    f.run(&["switch", "-q", "topic"]);

    assert_eq!(f.repository.rebase("main").unwrap(), Integration::Conflicts);
    std::fs::write(f.root.join("one.txt"), "both lines").unwrap();
    f.run(&["add", "one.txt"]);
    let result = f.repository.resolve_operation(OperationAction::Continue);
    assert!(
        matches!(result, Ok(Integration::Completed)) && f.repository.in_progress().is_none(),
        "continuing didn't finish the rebase: {result:?}; in progress: {:?}",
        f.repository.in_progress()
    );
    assert_eq!(
        f.run(&["log", "-1", "--format=%B"]).trim_end(),
        message,
        "the rebased commit's message lost its lines that start with #"
    );
}

#[test]
fn continuing_after_a_conflict_works_for_a_message_that_is_all_hash_lines() {
    let f = Fixture::new();
    f.run(&["switch", "-qc", "topic"]);
    std::fs::write(f.root.join("one.txt"), "topic's line").unwrap();
    f.run(&["add", "."]);
    f.repository.commit("#123 Fix login", false).unwrap();
    f.run(&["switch", "-q", "main"]);
    std::fs::write(f.root.join("one.txt"), "main's line").unwrap();
    f.run(&["commit", "-qam", "six"]);
    f.run(&["switch", "-q", "topic"]);
    assert_eq!(f.repository.rebase("main").unwrap(), Integration::Conflicts);
    std::fs::write(f.root.join("one.txt"), "both lines").unwrap();
    f.run(&["add", "one.txt"]);
    let result = f.repository.resolve_operation(OperationAction::Continue);
    assert!(
        matches!(result, Ok(Integration::Completed)) && f.repository.in_progress().is_none(),
        "continuing didn't finish the rebase; in progress: {:?}; {}",
        f.repository.in_progress(),
        match &result {
            Err(error) => error.to_string(),
            Ok(other) => format!("{other:?}"),
        }
    );
    assert_eq!(
        f.run(&["log", "-1", "--format=%s"]).trim_end(),
        "#123 Fix login"
    );
}

#[test]
fn continuing_a_cherry_pick_after_a_conflict_keeps_message_lines_that_start_with_a_hash() {
    let f = Fixture::new();
    f.run(&["switch", "-qc", "topic"]);
    std::fs::write(f.root.join("one.txt"), "topic's line").unwrap();
    f.run(&["add", "."]);
    let message = "#123 Fix login\n\nWhy it broke:\n# Background\nThe cookie expired early.";
    f.repository.commit(message, false).unwrap();
    f.run(&["switch", "-q", "main"]);
    std::fs::write(f.root.join("one.txt"), "main's line").unwrap();
    f.run(&["commit", "-qam", "six"]);
    assert_eq!(
        f.repository.cherry_pick(&["topic"]).unwrap(),
        Integration::Conflicts
    );
    std::fs::write(f.root.join("one.txt"), "both lines").unwrap();
    f.run(&["add", "one.txt"]);
    let result = f.repository.resolve_operation(OperationAction::Continue);
    assert!(
        matches!(result, Ok(Integration::Completed)) && f.repository.in_progress().is_none(),
        "continuing didn't finish the cherry-pick: {result:?}"
    );
    assert_eq!(
        f.run(&["log", "-1", "--format=%B"]).trim_end(),
        message,
        "the cherry-picked commit's message lost its lines that start with #"
    );
}

/// `topic` with one commit, `message`, that conflicts with main in one.txt.
fn topic_that_conflicts_with_main(f: &Fixture, message: &str) {
    f.run(&["switch", "-qc", "topic"]);
    std::fs::write(f.root.join("one.txt"), "topic's line").unwrap();
    f.run(&["add", "."]);
    f.repository.commit(message, false).unwrap();
    f.run(&["switch", "-q", "main"]);
    std::fs::write(f.root.join("one.txt"), "main's line").unwrap();
    f.run(&["commit", "-qam", "six"]);
}

fn resolve_and_continue(f: &Fixture) -> Integration {
    std::fs::write(f.root.join("one.txt"), "both lines").unwrap();
    f.run(&["add", "one.txt"]);
    f.repository
        .resolve_operation(OperationAction::Continue)
        .unwrap()
}

#[test]
fn continuing_a_rebase_started_outside_bonsai_keeps_message_lines_that_start_with_a_hash() {
    let f = Fixture::new();
    let message = "#123 Fix login\n\n# Background\n; and a note";
    topic_that_conflicts_with_main(&f, message);
    f.run(&["switch", "-q", "topic"]);
    f.commit("#124 After", "after.txt");
    let g = git();
    let started = g
        .run_unchecked(&g.command(["rebase", "main"]).cwd(&f.root))
        .unwrap();
    assert!(!started.status.success());
    assert_eq!(resolve_and_continue(&f), Integration::Completed);
    assert_eq!(f.repository.in_progress(), None);
    assert_eq!(
        f.run(&["log", "-1", "--format=%B", "HEAD~1"]).trim_end(),
        message
    );
    assert_eq!(
        f.run(&["log", "-1", "--format=%B"]).trim_end(),
        "#124 After"
    );
}

#[test]
fn a_squash_after_a_conflict_keeps_hash_lines_and_drops_gits_comments() {
    let f = Fixture::new();
    // Six and seven both change one.txt, so swapping them conflicts twice.
    std::fs::write(f.root.join("one.txt"), "changed").unwrap();
    f.run(&["commit", "-qam", "#6 six"]);
    std::fs::write(f.root.join("one.txt"), "changed again").unwrap();
    f.run(&["commit", "-qam", "#7 seven"]);
    f.commit("#8 eight", "eight.txt");
    let base = f.run(&["rev-parse", "HEAD~3"]).trim().to_owned();
    let mut steps = f.repository.rebase_steps(Some(&base)).unwrap();
    steps.swap(0, 1);
    steps[2].action = RebaseAction::Squash;
    let mut result = f
        .repository
        .rebase_interactive(Some(&base), &steps)
        .unwrap();
    let mut pauses = 0;
    while result == Integration::Conflicts {
        pauses += 1;
        assert!(pauses < 4, "the rebase keeps stopping");
        // A different text each time, so neither commit ends up empty.
        std::fs::write(f.root.join("one.txt"), format!("resolved {pauses}")).unwrap();
        f.run(&["add", "one.txt"]);
        result = f
            .repository
            .resolve_operation(OperationAction::Continue)
            .unwrap();
    }
    assert!(pauses > 0);
    assert_eq!(f.repository.in_progress(), None);
    assert_eq!(
        f.run(&["log", "-1", "--format=%B", "HEAD~1"]).trim_end(),
        "#7 seven"
    );
    assert_eq!(
        f.run(&["log", "-1", "--format=%B"]).trim_end(),
        "#6 six\n\n#8 eight"
    );
}

#[test]
fn continuing_a_revert_after_a_conflict_keeps_its_message_without_gits_comments() {
    let f = Fixture::new();
    std::fs::write(f.root.join("one.txt"), "changed").unwrap();
    f.run(&["commit", "-qam", "#6 six"]);
    let six = f.run(&["rev-parse", "HEAD"]).trim().to_owned();
    std::fs::write(f.root.join("one.txt"), "changed again").unwrap();
    f.run(&["commit", "-qam", "seven"]);
    assert_eq!(f.repository.revert(&six).unwrap(), Integration::Conflicts);
    assert_eq!(resolve_and_continue(&f), Integration::Completed);
    assert_eq!(
        f.run(&["log", "-1", "--format=%B"]).trim_end(),
        format!("Revert \"#6 six\"\n\nThis reverts commit {six}.")
    );
}

#[test]
fn continuing_patches_after_a_conflict_keeps_message_lines_that_start_with_a_hash() {
    let f = Fixture::new();
    let message = "#123 Fix login\n\nWhy it broke:\n# Background\nThe cookie expired early.";
    topic_that_conflicts_with_main(&f, message);
    let patch = f.root.join("../topic.patch");
    f.repository.save_patch("topic", &patch).unwrap();
    assert_eq!(
        f.repository.apply_patch_file(&patch).unwrap(),
        Integration::Conflicts
    );
    assert_eq!(f.repository.in_progress(), Some(InProgress::ApplyMailbox));
    assert_eq!(resolve_and_continue(&f), Integration::Completed);
    assert_eq!(f.run(&["log", "-1", "--format=%B"]).trim_end(), message);
}

/// What the composer shows and commits from the prepared message.
fn composer_text(f: &Fixture) -> String {
    let comment = f.repository.comment_prefix();
    f.repository
        .prepared_message()
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.starts_with(&comment))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

fn terminal(f: &Fixture, args: &[&str]) {
    let g = git();
    let out = g
        .run_unchecked(
            &g.command(args.iter().copied())
                .cwd(&f.root)
                .env("GIT_EDITOR", "true"),
        )
        .unwrap();
    assert!(out.status.success(), "{args:?} failed");
}

#[test]
fn the_test_command_runs_with_the_users_own_comment_character() {
    let f = Fixture::new();
    f.commit("#6 six", "six.txt");
    let steps = f.repository.rebase_steps(Some("HEAD~1")).unwrap();
    // A test suite that makes commits or cleans text with Git.
    let result = f.repository.rebase_interactive_running(
        Some("HEAD~1"),
        &steps,
        Some("test -z \"$(printf '# a comment' | git stripspace -s)\""),
    );
    assert!(matches!(result, Ok(Integration::Completed)), "{result:?}");
}

#[test]
fn the_composer_shows_no_conflict_list_of_a_paused_rebase() {
    let f = Fixture::new();
    topic_that_conflicts_with_main(&f, "Fix login");
    f.run(&["switch", "-q", "topic"]);
    f.commit("#124 After", "after.txt");
    assert_eq!(f.repository.rebase("main").unwrap(), Integration::Conflicts);
    assert_eq!(composer_text(&f), "Fix login");
}

/// Two commits on topic that both conflict on main, the first `first`.
fn two_picks_stopped_at_the_second(f: &Fixture, first: &str, second: &str) {
    topic_that_conflicts_with_main(f, first);
    f.run(&["switch", "-q", "topic"]);
    std::fs::write(f.root.join("one.txt"), "topic's second line").unwrap();
    f.run(&["add", "."]);
    f.repository.commit(second, false).unwrap();
    f.run(&["switch", "-q", "main"]);
    assert_eq!(
        f.repository.cherry_pick(&["topic~1", "topic"]).unwrap(),
        Integration::Conflicts
    );
    assert_eq!(resolve_and_continue(f), Integration::Conflicts);
}

#[test]
fn the_composer_shows_no_conflict_list_of_a_second_cherry_pick() {
    let f = Fixture::new();
    two_picks_stopped_at_the_second(&f, "#123 Fix login\n\nBody", "second");
    assert_eq!(composer_text(&f), "second");
}

#[test]
fn a_second_cherry_pick_finished_in_a_terminal_has_no_conflict_list() {
    let f = Fixture::new();
    two_picks_stopped_at_the_second(&f, "#123 Fix login\n\nBody", "second");
    std::fs::write(f.root.join("one.txt"), "third").unwrap();
    f.run(&["add", "one.txt"]);
    terminal(&f, &["cherry-pick", "--continue"]);
    assert_eq!(f.run(&["log", "-1", "--format=%B"]).trim_end(), "second");
}

#[test]
fn two_cherry_picks_in_bonsai_keep_both_messages() {
    let f = Fixture::new();
    two_picks_stopped_at_the_second(&f, "#123 Fix login", "#124 second\n\n; note");
    std::fs::write(f.root.join("one.txt"), "third").unwrap();
    f.run(&["add", "one.txt"]);
    f.repository
        .resolve_operation(OperationAction::Continue)
        .unwrap();
    assert_eq!(
        f.run(&["log", "-1", "--format=%B"]).trim_end(),
        "#124 second\n\n; note"
    );
    assert_eq!(
        f.run(&["log", "-1", "--format=%B", "HEAD~1"]).trim_end(),
        "#123 Fix login"
    );
}

#[test]
fn a_cherry_pick_with_scissors_keeps_hash_lines() {
    let f = Fixture::new();
    f.run(&["config", "commit.cleanup", "scissors"]);
    topic_that_conflicts_with_main(&f, "#123 Fix login\n\nBody");
    assert_eq!(
        f.repository.cherry_pick(&["topic"]).unwrap(),
        Integration::Conflicts
    );
    assert_eq!(resolve_and_continue(&f), Integration::Completed);
    assert_eq!(
        f.run(&["log", "-1", "--format=%B"]).trim_end(),
        "#123 Fix login\n\nBody"
    );
}

#[test]
fn a_merge_in_a_rebase_started_outside_keeps_hash_lines() {
    let f = Fixture::new();
    f.run(&["switch", "-qc", "side"]);
    std::fs::write(f.root.join("one.txt"), "side").unwrap();
    f.run(&["commit", "-qam", "side"]);
    f.run(&["switch", "-qc", "topic", "main"]);
    std::fs::write(f.root.join("one.txt"), "topic").unwrap();
    f.run(&["commit", "-qam", "topic"]);
    let g = git();
    let _ = g
        .run_unchecked(&g.command(["merge", "side"]).cwd(&f.root))
        .unwrap();
    std::fs::write(f.root.join("one.txt"), "both").unwrap();
    f.run(&["add", "."]);
    f.run(&[
        "commit",
        "-q",
        "--cleanup=whitespace",
        "-m",
        "#45 Join side\n\nBody",
    ]);
    f.run(&["switch", "-q", "main"]);
    f.commit("six", "six.txt");
    f.run(&["switch", "-q", "topic"]);
    let _ = g
        .run_unchecked(&g.command(["rebase", "-r", "main"]).cwd(&f.root))
        .unwrap();
    assert_eq!(resolve_and_continue(&f), Integration::Completed);
    assert_eq!(
        f.run(&["log", "-1", "--format=%B"]).trim_end(),
        "#45 Join side\n\nBody"
    );
}

#[test]
fn merges_kept_in_a_rebase_bonsai_starts() {
    let f = Fixture::new();
    f.run(&["switch", "-qc", "side"]);
    f.commit("#7 side", "side.txt");
    f.run(&["switch", "-qc", "topic", "main"]);
    f.commit("#8 topic", "topic.txt");
    f.run(&["merge", "-q", "--no-ff", "-m", "Join", "side"]);
    let (mut steps, merges) = f
        .repository
        .rebase_steps_across_merges(Some("main"))
        .unwrap();
    assert_eq!(merges, 1);
    let at = steps.iter().position(|s| s.message == "#8 topic").unwrap();
    steps[at].action = RebaseAction::Reword;
    steps[at].new_message = Some("#9 topic".into());
    assert_eq!(
        f.repository
            .rebase_interactive(Some("main"), &steps)
            .unwrap(),
        Integration::Completed
    );
    let mut subjects = f.subjects();
    subjects.sort();
    assert!(subjects.contains(&"#9 topic".to_owned()) && subjects.contains(&"#7 side".to_owned()));
}

#[test]
fn signing_off_keeps_hash_lines() {
    let f = Fixture::new();
    std::fs::write(f.root.join("x"), "x").unwrap();
    f.run(&["add", "."]);
    f.repository
        .commit("#1 x\n\n# Heading\ntext", false)
        .unwrap();
    f.repository.sign_off_commits_from("HEAD").unwrap();
    let message = f.run(&["log", "-1", "--format=%B"]);
    assert!(message.starts_with("#1 x\n\n# Heading\ntext"), "{message}");
}

#[test]
fn a_linked_worktree_keeps_hash_lines() {
    let f = Fixture::new();
    topic_that_conflicts_with_main(&f, "#123 Fix login");
    let linked = f.root.join("../linked");
    f.run(&["worktree", "add", "-q", linked.to_str().unwrap(), "topic"]);
    let repository = Repository::open(&git(), &linked).unwrap();
    assert_eq!(repository.rebase("main").unwrap(), Integration::Conflicts);
    std::fs::write(linked.join("one.txt"), "both").unwrap();
    repository.stage(&["one.txt".into()]).unwrap();
    assert_eq!(
        repository
            .resolve_operation(OperationAction::Continue)
            .unwrap(),
        Integration::Completed
    );
    assert_eq!(
        f.run(&["log", "-1", "--format=%B", "topic"]).trim_end(),
        "#123 Fix login"
    );
}

#[test]
fn every_candidate_character_used() {
    let f = Fixture::new();
    let message = "Fix\n\n#a\n;a\n!a\n@a\n$a\n%a\n&a\n|a\n:a\n~a\n^a\n*a\n=a\n+a";
    topic_that_conflicts_with_main(&f, message);
    f.run(&["switch", "-q", "topic"]);
    assert_eq!(f.repository.rebase("main").unwrap(), Integration::Conflicts);
    assert_eq!(resolve_and_continue(&f), Integration::Completed);
    assert_eq!(f.run(&["log", "-1", "--format=%B"]).trim_end(), message);
}

#[test]
fn auto_comment_character() {
    let f = Fixture::new();
    f.run(&["config", "core.commentChar", "auto"]);
    topic_that_conflicts_with_main(&f, "#123 Fix login\n\nBody");
    assert_eq!(
        f.repository.cherry_pick(&["topic"]).unwrap(),
        Integration::Conflicts
    );
    assert_eq!(resolve_and_continue(&f), Integration::Completed);
    assert_eq!(
        f.run(&["log", "-1", "--format=%B"]).trim_end(),
        "#123 Fix login\n\nBody"
    );
}

#[test]
fn a_second_cherry_pick_with_scissors_leaves_no_git_lines() {
    let f = Fixture::new();
    f.run(&["config", "commit.cleanup", "scissors"]);
    two_picks_stopped_at_the_second(&f, "#123 Fix login\n\nBody", "second\n\nbody");
    std::fs::write(f.root.join("one.txt"), "third").unwrap();
    f.run(&["add", "one.txt"]);
    f.repository
        .resolve_operation(OperationAction::Continue)
        .unwrap();
    assert_eq!(
        f.run(&["log", "-1", "--format=%B"]).trim_end(),
        "second\n\nbody"
    );
}

/// Newer versions of Git commit from `rebase-merge/message` and list the
/// conflicts there too.
#[test]
fn a_conflict_list_in_the_rebases_own_message_goes_as_well() {
    let f = Fixture::new();
    let message = "#123 Fix login\n\n# Background";
    topic_that_conflicts_with_main(&f, message);
    f.run(&["switch", "-q", "topic"]);
    let g = git();
    g.run_unchecked(&g.command(["rebase", "main"]).cwd(&f.root))
        .unwrap();
    std::fs::write(
        f.root.join(".git/rebase-merge/message"),
        format!("{message}\n\n# Conflicts:\n#\tone.txt\n"),
    )
    .unwrap();
    assert_eq!(resolve_and_continue(&f), Integration::Completed);
    assert_eq!(f.run(&["log", "-1", "--format=%B"]).trim_end(), message);
}

/// Newer versions of Git write the line that cuts the message there too.
#[test]
fn a_scissors_line_in_the_rebases_own_message_goes_as_well() {
    let f = Fixture::new();
    f.run(&["config", "commit.cleanup", "scissors"]);
    let message = "#123 Fix login\n\nText";
    topic_that_conflicts_with_main(&f, message);
    f.run(&["switch", "-q", "topic"]);
    let g = git();
    g.run_unchecked(&g.command(["rebase", "main"]).cwd(&f.root))
        .unwrap();
    std::fs::write(
        f.root.join(".git/rebase-merge/message"),
        format!(
            "{message}\n\n# ------------------------ >8 ------------------------\n\
             # Do not modify or remove the line above.\n\
             # Everything below it will be ignored.\n#\n# Conflicts:\n#\tone.txt\n"
        ),
    )
    .unwrap();
    assert_eq!(resolve_and_continue(&f), Integration::Completed);
    assert_eq!(f.run(&["log", "-1", "--format=%B"]).trim_end(), message);
}

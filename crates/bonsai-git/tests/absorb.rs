//! Absorb folds staged changes into the unpushed commits that own their
//! lines.

use bonsai_git::{Git, Integration, Repository};

fn git() -> Git {
    Git::locate(None).expect("git is installed")
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    repository: Repository,
}

impl Fixture {
    /// `base` writes a.txt and b.txt; `edit a` and `edit b` each change one
    /// of them.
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
        fixture.write("a.txt", "a1\na2\na3\na4\n");
        fixture.write("b.txt", "b1\nb2\nb3\n");
        fixture.commit("base");
        fixture.write("a.txt", "a1\nA2\na3\na4\n");
        fixture.commit("edit a");
        fixture.write("b.txt", "b1\nb2\nB3\n");
        fixture.commit("edit b");
        fixture
    }

    fn run(&self, args: &[&str]) -> String {
        let g = git();
        g.run(&g.command(args.iter().copied()).cwd(&self.root))
            .unwrap()
            .stdout_lossy()
    }

    fn write(&self, file: &str, text: &str) {
        std::fs::write(self.root.join(file), text).unwrap();
    }

    fn commit(&self, message: &str) {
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
fn plans_and_absorbs_changes_into_the_commits_that_own_them() {
    let f = Fixture::new();
    // Fixes to lines from each commit, a change to a base line and an
    // unstaged edit.
    f.write("a.txt", "a1\nA2 fixed\na3\na4 base\n");
    f.write("b.txt", "b1\nb2\nB3 fixed\n");
    f.write("c.txt", "new\n");
    f.run(&["add", "a.txt", "b.txt", "c.txt"]);
    f.write("notes.txt", "not staged\n");
    let plan = f.repository.absorb_plan().unwrap();
    let summaries: Vec<_> = plan
        .targets
        .iter()
        .map(|t| (t.summary.as_str(), t.changes))
        .collect();
    // No remote, so every commit is unpushed, and base owns a4.
    assert_eq!(summaries, [("base", 1), ("edit a", 1), ("edit b", 1)]);
    assert_eq!(plan.left, 0);

    let (_, result) = f.repository.absorb(true).unwrap();
    assert_eq!(result, Integration::Completed);
    assert_eq!(f.subjects(), ["base", "edit a", "edit b"]);
    assert_eq!(f.run(&["show", "HEAD~2:a.txt"]), "a1\na2\na3\na4 base\n");
    assert_eq!(
        f.run(&["show", "HEAD~1:a.txt"]),
        "a1\nA2 fixed\na3\na4 base\n"
    );
    assert_eq!(f.run(&["show", "HEAD:b.txt"]), "b1\nb2\nB3 fixed\n");
    // The new file, which no commit owns, is still staged, and the
    // unstaged file is still there.
    assert_eq!(f.run(&["diff", "--cached", "--name-only"]), "c.txt\n");
    assert_eq!(
        std::fs::read_to_string(f.root.join("notes.txt")).unwrap(),
        "not staged\n"
    );
}

#[test]
fn leaves_pushed_lines_and_additions_staged() {
    let f = Fixture::new();
    // Pretend base and edit a are pushed.
    f.run(&["update-ref", "refs/remotes/origin/main", "HEAD~1"]);
    f.write("a.txt", "a1\nA2 again\na3\na4\nnew line\n");
    f.write("b.txt", "b1\nb2\nB3 fixed\n");
    // A new file has no owner either.
    f.write("c.txt", "new\n");
    f.run(&["add", "."]);
    let plan = f.repository.absorb_plan().unwrap();
    assert_eq!(plan.targets.len(), 1);
    assert_eq!(plan.targets[0].summary, "edit b");
    assert_eq!(plan.left, 2);

    // Without squashing, the fixup is a new commit and the rest stay staged.
    f.repository.absorb(false).unwrap();
    assert_eq!(f.subjects(), ["base", "edit a", "edit b", "fixup! edit b"]);
    assert_eq!(
        f.run(&["diff", "--cached", "--name-only"]),
        "a.txt\nc.txt\n"
    );
    assert_eq!(f.run(&["show", "HEAD:b.txt"]), "b1\nb2\nB3 fixed\n");
}

#[test]
fn leaves_a_change_with_two_owners_staged() {
    let f = Fixture::new();
    // b2 is base's and B3 edit b's, and the change touches both.
    f.write("b.txt", "b1\nb2 x\nB3 x\n");
    f.run(&["add", "."]);
    let plan = f.repository.absorb_plan().unwrap();
    assert_eq!(plan.targets, Vec::<bonsai_git::AbsorbTarget>::new());
    assert_eq!(plan.left, 1);
}

#[test]
fn refuses_when_nothing_is_staged_or_owned() {
    let f = Fixture::new();
    assert!(f.repository.absorb(true).is_err());
    f.run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    f.write("a.txt", "a1\nA2 fixed\na3\na4\n");
    f.run(&["add", "."]);
    let error = f.repository.absorb(true).unwrap_err().to_string();
    assert!(error.contains("stay staged"), "{error}");
    assert_eq!(f.run(&["diff", "--cached", "--name-only"]), "a.txt\n");
}
